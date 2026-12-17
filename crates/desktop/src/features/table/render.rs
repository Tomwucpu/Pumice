//! 表格网格渲染、自适应列宽、列宽拖拽调节竖线与单元格投影绘制。

use std::ops::Range;

use gpui::{prelude::*, *};
use pumice_core::{Alignment, Markdown, Selection, Table};

use super::{
    TableHost, actions, drag,
    state::{DragAxis, GridSelection, SETTLE_DURATION},
    toolbar,
};
use crate::ui::{
    DeferredPopoverPin, PopoverAlign, PopoverPlacement, anim,
    actions::{BackTab, Copy, Delete, Down, Enter, Left, Paste, Right, Tab, Up},
    theme::{ActiveTheme, Theme, fade},
};

pub fn hit_table_offset<H: TableHost>(
    host: &H,
    pos: Point<Pixels>,
    anchor: usize,
) -> Option<usize> {
    if host.editor_source() {
        return None;
    }
    let syntax = host.view_syntax()?;
    let metrics = host.table_state().metrics.borrow();
    for (&table_start, entry) in metrics.iter() {
        let Some(tb) = entry.table_bounds else {
            continue;
        };
        if pos.y < tb.top() || pos.y > tb.bottom() || entry.rows.is_empty() {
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
        let row_ix = entry
            .rows
            .iter()
            .position(|bounds| pos.y <= bounds.bottom())
            .unwrap_or_else(|| entry.rows.len() - 1);
        let col_ix = entry
            .cols
            .iter()
            .position(|bounds| pos.x <= bounds.right())
            .unwrap_or_else(|| entry.cols.len().saturating_sub(1));
        let spans = Table::cell_spans(&host.doc_slice(table_range.clone()));
        let cell_span = spans.get(row_ix).and_then(|row| row.get(col_ix))?;
        let offset = if anchor <= table_range.start {
            table_range.start + cell_span.end
        } else {
            table_range.start + cell_span.start
        };
        return Some(offset.min(table_range.end));
    }
    None
}

pub fn grid_for_row<H: TableHost>(
    host: &H,
    row: usize,
    line: Range<usize>,
    width: Pixels,
    entity: &Entity<H>,
    cx: &App,
) -> Option<AnyElement> {
    if host.editor_source() {
        return None;
    }
    let range = host
        .view_syntax()?
        .tables
        .iter()
        .find(|table| table.start == line.start && line.start < line.end && table.end <= host.doc_len())?
        .clone();
    if host.table_state().source_tables.contains(&range.start) {
        return None;
    }
    let table = Table::parse(&host.doc_slice(range.clone()))?;
    let selected = host
        .table_state()
        .selected
        .filter(|selection| selection.start == range.start)
        .map(|mut selection| {
            selection.end = range.end;
            selection
        });
    let top_pad = host.collapsed_gap_before(row);
    Some(grid_view(host, range, table, selected, width, top_pad, entity, cx))
}

fn grid_col_widths<H: TableHost>(host: &H, start: usize, columns: usize, width: Pixels) -> Vec<Pixels> {
    let default_w = ((width - px(2.)) / columns.max(1) as f32).clamp(px(110.), px(230.));
    let key = host.table_key(start);
    let saved = host.saved_table_widths(&key);
    let session = &host.table_state().widths;
    (0..columns)
        .map(|col| {
            session
                .get(&start)
                .and_then(|widths| widths.get(col))
                .copied()
                .or_else(|| saved.and_then(|widths| widths.get(col)).map(|w| px(*w)))
                .unwrap_or(default_w)
        })
        .collect()
}

fn grid_view<H: TableHost>(
    host: &H,
    range: Range<usize>,
    table: Table,
    selected: Option<GridSelection>,
    width: Pixels,
    top_pad: f32,
    entity: &Entity<H>,
    cx: &App,
) -> AnyElement {
    let start = range.start;
    let theme = *cx.theme();
    let grid = host.table_state();
    let columns = table.alignment.len();
    let row_count = table.rows.len();
    let col_widths = grid_col_widths(host, start, columns, width);
    let total_inner_w = col_widths.iter().copied().fold(px(0.), |acc, w| acc + w);

    let scroll_handle = grid
        .scrolls
        .borrow_mut()
        .entry(start)
        .or_default()
        .clone();
    let scroll_x = scroll_handle.offset().x;

    let active_reorder = grid.reorder.as_ref().filter(|drag| drag.table == start);
    let active_settle = grid.settle.as_ref().filter(|settle| settle.table == start);

    let metrics_ref = grid.metrics.clone();
    let mut table_rows_el = div()
        .relative()
        .w(total_inner_w.max(width - px(2.)))
        .flex()
        .flex_col()
        .child(
            canvas(
                move |bounds, _, _| bounds,
                move |bounds, _, _, _| {
                    let mut map = metrics_ref.borrow_mut();
                    let entry = map.entry(start).or_default();
                    entry.table_bounds = Some(bounds);
                    entry.rows.resize(row_count, Bounds::default());
                    entry.cols.resize(columns, Bounds::default());
                },
            )
            .absolute()
            .inset_0(),
        );

    let scale = host.editor_scale();
    let grid_font_size = scale.grid_font_size();
    let row_line_h = scale.grid_row_line_h();
    let cell_pad_y = scale.cell_pad_y();
    let owner_for_hover_clear = entity.clone();
    let mut scroll_box = div()
        .id(("table", start))
        .w_full()
        .rounded(px(8.))
        .border_1()
        .border_color(theme.borders.subtle)
        .bg(theme.surfaces.window_bg)
        .overflow_x_scroll()
        .track_scroll(&scroll_handle)
        .text_size(px(grid_font_size))
        .line_height(px(row_line_h))
        .cursor(CursorStyle::Arrow)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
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

    if selected.is_some()
        && let Some(focus) = &grid.focus
    {
        scroll_box = scroll_box.track_focus(focus).key_context("Editor");
    }
    if selected.is_some() {
        let owner = entity.clone();
        scroll_box = scroll_box
            .on_action({
                let o = owner.clone();
                move |_: &Enter, window, cx| o.update(cx, |this, cx| actions::grid_enter(this, window, cx))
            })
            .on_action({
                let o = owner.clone();
                move |_: &Tab, window, cx| o.update(cx, |this, cx| actions::grid_tab(this, false, window, cx))
            })
            .on_action({
                let o = owner.clone();
                move |_: &BackTab, window, cx| o.update(cx, |this, cx| actions::grid_tab(this, true, window, cx))
            })
            .on_action({
                let o = owner.clone();
                move |_: &Up, window, cx| o.update(cx, |this, cx| actions::grid_arrow(this, -1, 0, window, cx))
            })
            .on_action({
                let o = owner.clone();
                move |_: &Down, window, cx| o.update(cx, |this, cx| actions::grid_arrow(this, 1, 0, window, cx))
            })
            .on_action({
                let o = owner.clone();
                move |_: &Left, window, cx| o.update(cx, |this, cx| actions::grid_arrow(this, 0, -1, window, cx))
            })
            .on_action({
                let o = owner.clone();
                move |_: &Right, window, cx| o.update(cx, |this, cx| actions::grid_arrow(this, 0, 1, window, cx))
            })
            .on_action({
                let o = owner.clone();
                move |_: &Paste, window, cx| o.update(cx, |this, cx| actions::grid_paste(this, window, cx))
            })
            .on_action({
                let o = owner.clone();
                move |_: &Copy, _, cx| o.update(cx, |this, cx| actions::grid_copy(this, cx))
            })
            .on_action({
                let o = owner.clone();
                move |_: &Delete, window, cx| {
                    o.update(cx, |this, cx| {
                        actions::grid_change(this, window, cx, |t, sel| {
                            for row in sel.anchor.0.min(sel.head.0)..=sel.anchor.0.max(sel.head.0) {
                                for col in sel.anchor.1.min(sel.head.1)..=sel.anchor.1.max(sel.head.1) {
                                    if let Some(cell) = t.rows.get_mut(row).and_then(|r| r.get_mut(col)) {
                                        cell.clear();
                                    }
                                }
                            }
                        });
                    });
                }
            });
    }

    let min_table_w = width - px(2.);
    let extra_last_w = (min_table_w - total_inner_w).max(px(0.));
    let syntax = host.view_syntax();
    let doc_sel = (!host.editor_source())
        .then(|| host.doc_selection_range())
        .filter(|sel| !sel.is_empty() && sel.start < range.end && range.start < sel.end);
    let cell_spans = Table::cell_spans(&host.doc_slice(range.clone()));

    for (row_index, cells) in table.rows.iter().enumerate() {
        let is_dragged_row =
            active_reorder.is_some_and(|d| d.axis == DragAxis::Row && d.from == row_index);
        let is_last_row = row_index + 1 == row_count;
        let row_metrics_ref = grid.metrics.clone();

        let mut row_el = div()
            .id(("grid-row", row_index))
            .relative()
            .flex()
            .w_full()
            .when(!is_last_row, |el| el.border_b_1().border_color(theme.borders.subtle))
            .when(row_index == 0, |el| {
                el.bg(theme.surfaces.head_bg)
                    .rounded_t(px(7.))
                    .text_color(theme.text.primary)
                    .font_weight(FontWeight::BOLD)
            })
            .when(row_index > 0, |el| {
                el.bg(if row_index % 2 == 0 {
                    theme.surfaces.table_stripe
                } else {
                    theme.surfaces.window_bg
                })
                .when(is_last_row, |el| el.rounded_b(px(7.)))
            })
            .child(
                canvas(
                    move |bounds, _, _| bounds,
                    move |bounds, _, _, _| {
                        let mut map = row_metrics_ref.borrow_mut();
                        let entry = map.entry(start).or_default();
                        if entry.rows.len() <= row_index {
                            entry.rows.resize(row_index + 1, Bounds::default());
                        }
                        entry.rows[row_index] = bounds;
                    },
                )
                .absolute()
                .inset_0(),
            );

        for (column, cell) in cells.iter().enumerate() {
            let cell_id = (row_index, column);
            let is_last_col = column + 1 == columns;
            let base_w = col_widths[column];
            let cell_width = if is_last_col { base_w + extra_last_w } else { base_w };
            let alignment = table.alignment.get(column).copied().unwrap_or(Alignment::None);
            let is_dragged_col =
                active_reorder.is_some_and(|d| d.axis == DragAxis::Column && d.from == column);
            let cell_metrics_ref = grid.metrics.clone();

            let cell_span = cell_spans
                .get(row_index)
                .and_then(|row| row.get(column))
                .map(|span| (range.start + span.start)..(range.start + span.end));
            let mut cell_el = render_cell(
                host,
                &range,
                cell_id,
                cell,
                cell_span.as_ref(),
                syntax,
                doc_sel.as_ref(),
                cell_width,
                columns,
                alignment,
                selected,
                is_dragged_col,
                row_index == 0,
                is_last_row,
                is_last_col,
                theme,
                entity,
            );

            if row_index == 0 {
                cell_el = cell_el.child(
                    canvas(
                        move |bounds, _, _| bounds,
                        move |bounds, _, _, _| {
                            let mut map = cell_metrics_ref.borrow_mut();
                            let entry = map.entry(start).or_default();
                            if entry.cols.len() <= column {
                                entry.cols.resize(column + 1, Bounds::default());
                            }
                            entry.cols[column] = bounds;
                        },
                    )
                    .absolute()
                    .inset_0(),
                );
            }

            let rendered_cell: AnyElement = if let Some(drag_st) = active_reorder
                && drag_st.axis == DragAxis::Column
            {
                if is_dragged_col {
                    div()
                        .w(cell_width)
                        .flex_shrink_0()
                        .min_h(px(row_line_h + cell_pad_y * 2.))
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
                && settle.index == column
            {
                let from_x = settle.from_offset;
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
            && settle.index == row_index
        {
            let from_y = settle.from_offset;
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

    if active_reorder.is_none() {
        let mut x_acc = px(0.);
        for (column, &col_w) in col_widths.iter().enumerate() {
            let is_last_col = column + 1 == columns;
            x_acc += if is_last_col { col_w + extra_last_w } else { col_w };
            let hovered_line = grid.hover_resize == Some((start, column))
                || grid.resize.is_some_and(|(t, c, _, _)| t == start && c == column);
            let owner_down = entity.clone();
            let owner_hover = entity.clone();
            let resize_id: SharedString = format!("col-resize:{start}:{column}").into();
            table_rows_el = table_rows_el.child(
                div()
                    .id(resize_id)
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(x_acc - px(4.))
                    .w(px(8.))
                    .flex()
                    .justify_center()
                    .cursor(CursorStyle::ResizeLeftRight)
                    .on_hover(move |hovered, _, cx| {
                        owner_hover.update(cx, |this, cx| {
                            let next = hovered.then_some((start, column));
                            if this.table_state().hover_resize != next {
                                this.table_state_mut().hover_resize = next;
                                cx.notify();
                            }
                        });
                    })
                    .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                        cx.stop_propagation();
                        owner_down.update(cx, |this, cx| {
                            this.table_state_mut().resize = Some((start, column, event.position.x, col_w));
                            cx.notify();
                        });
                    })
                    .child(
                        div()
                            .w(px(2.))
                            .h_full()
                            .when(hovered_line, |el| el.bg(theme.accent.primary)),
                    ),
            );
        }
    }

    scroll_box = scroll_box.child(table_rows_el);
    let mut table_shell = div().relative().w(width).child(scroll_box);

    if active_reorder.is_none() && grid.resize.is_none() {
        let metrics_snapshot = grid.metrics.borrow().get(&start).cloned();
        if let Some(m) = metrics_snapshot
            && let Some(table_bounds) = m.table_bounds
        {
            let active_row = grid
                .hover_cell
                .filter(|(t, _, _)| *t == start)
                .map(|(_, r, _)| r)
                .or_else(|| grid.hover_row_handle.filter(|(t, _)| *t == start).map(|(_, r)| r));
            if let Some(r) = active_row
                && let Some(row_bounds) = m.rows.get(r)
                && row_bounds.size.height > px(0.)
            {
                let top_rel = row_bounds.top() - table_bounds.top()
                    + (row_bounds.size.height - px(22.)) * 0.5;
                table_shell = table_shell.child(drag::row_drag_handle(start, r, top_rel, entity, cx));
            }

            let active_col = grid
                .hover_cell
                .filter(|(t, _, _)| *t == start)
                .map(|(_, _, c)| c)
                .or_else(|| grid.hover_col_handle.filter(|(t, _)| *t == start).map(|(_, c)| c));
            if let Some(c) = active_col
                && let Some(&col_w) = col_widths.get(c)
            {
                let mut col_x = px(0.);
                for w in &col_widths[..c] {
                    col_x += *w;
                }
                let actual_w = if c + 1 == columns { col_w + extra_last_w } else { col_w };
                let center_x = col_x + scroll_x + actual_w * 0.5;
                if center_x >= px(8.) && center_x <= width - px(8.) {
                    table_shell = table_shell.child(drag::col_drag_handle(
                        start,
                        c,
                        center_x - px(13.),
                        entity,
                        cx,
                    ));
                }
            }
        }
    }

    if let Some(drag_st) = active_reorder {
        table_shell = table_shell.child(drag::render_drag_preview(
            &table,
            &col_widths,
            extra_last_w,
            scroll_x,
            drag_st,
            scale,
            cx,
        ));
    }

    if selected.is_some()
        && active_reorder.is_none()
        && !host.overlay_blocked()
        && let Some(selection) = selected
        && let Some(bar) = toolbar::render_floating_toolbar(host, &range, &table, selection, entity, cx)
    {
        table_shell = table_shell.child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_0()
                .child(
                    DeferredPopoverPin::new(bar)
                        .placement(PopoverPlacement::Above)
                        .align(PopoverAlign::Start)
                        .gap(6.)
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
    cell: &str,
    cell_span: Option<&Range<usize>>,
    syntax: Option<&Markdown>,
    doc_sel: Option<&Range<usize>>,
    cell_width: Pixels,
    columns: usize,
    alignment: Alignment,
    selected: Option<GridSelection>,
    is_dragged_col: bool,
    is_header: bool,
    is_last_row: bool,
    is_last_col: bool,
    theme: Theme,
    entity: &Entity<H>,
) -> Stateful<Div> {
    let start = range.start;
    let (row_index, column) = cell_id;
    let grid = host.table_state();
    let min_r = selected.map_or(usize::MAX, |s| s.anchor.0.min(s.head.0));
    let max_r = selected.map_or(0, |s| s.anchor.0.max(s.head.0));
    let min_c = selected.map_or(usize::MAX, |s| s.anchor.1.min(s.head.1));
    let max_c = selected.map_or(0, |s| s.anchor.1.max(s.head.1));

    let in_selection = selected.is_some()
        && (min_r..=max_r).contains(&row_index)
        && (min_c..=max_c).contains(&column);
    let is_multi_selection = selected.is_some_and(|s| s.anchor != s.head) && in_selection;
    let is_active_cell = selected.is_some_and(|s| s.head == cell_id);
    let is_editing_here =
        is_active_cell && grid.edit.is_some() && grid.edit_cell == Some(cell_id);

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
        .min_h(px(row_line_h + cell_pad_y * 2.))
        .when(column > 0, |el| el.border_l_1().border_color(theme.borders.subtle))
        .px(px(cell_pad_x))
        .py(px(cell_pad_y))
        .text_color(text_color)
        .cursor(CursorStyle::IBeam)
        .when(is_multi_selection, |el| el.bg(theme.states.selected))
        .when(is_active_cell && !is_multi_selection, |el| {
            el.bg(fade(theme.accent.primary, if theme.dark { 0.11 } else { 0.06 }))
        })
        .when(is_header && column == 0, |el| el.rounded_tl(px(7.)))
        .when(is_header && is_last_col, |el| el.rounded_tr(px(7.)))
        .when(is_last_row && column == 0, |el| el.rounded_bl(px(7.)))
        .when(is_last_row && is_last_col, |el| el.rounded_br(px(7.)));

    let owner_hover = entity.clone();
    element = element.on_hover(move |hovered, _, cx| {
        let hovered = *hovered;
        owner_hover.update(cx, |this, cx| {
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

    let range_clone = range.clone();
    let owner_down = entity.clone();
    let owner_move = entity.clone();
    element = element
        .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            let extend = event.modifiers.shift;
            let click_pos = event.position;
            let click_count = event.click_count;
            owner_down.update(cx, |this, cx| {
                actions::grid_select(this, range_clone.clone(), cell_id, extend, window, cx);
                this.table_state_mut().dragging = true;
                if !extend {
                    actions::grid_enter_at(
                        this,
                        cell_id,
                        if is_header { FontWeight::BOLD } else { FontWeight::NORMAL },
                        text_color,
                        alignment,
                        Some(click_pos),
                        click_count >= 2,
                        window,
                        cx,
                    );
                }
            });
        })
        .on_mouse_move(move |event: &MouseMoveEvent, window, cx| {
            if event.pressed_button != Some(MouseButton::Left) {
                return;
            }
            owner_move.update(cx, |this, cx| {
                let field_dragging = this
                    .table_state()
                    .edit
                    .as_ref()
                    .is_some_and(|edit| edit.read(cx).is_dragging());
                if !(this.table_state().dragging || field_dragging) {
                    return;
                }
                let Some(selected) = &mut this.table_state_mut().selected else {
                    return;
                };
                if selected.start != start {
                    return;
                }
                if cell_id == selected.anchor && selected.head == selected.anchor {
                    if let Some(edit) = &this.table_state().edit {
                        edit.update(cx, |field, cx| field.drag_to(event.position, cx));
                    }
                    return;
                }
                if this.table_state().edit.is_some() {
                    actions::grid_commit(this, window, cx);
                }
                this.table_state_mut().dragging = true;
                if let Some(selected) = &mut this.table_state_mut().selected
                    && selected.start == start
                    && selected.head != cell_id
                {
                    selected.head = cell_id;
                    cx.notify();
                }
            });
        });

    if is_editing_here && let Some(field) = &grid.edit {
        element = element.child(field.clone());
    } else if !is_dragged_col {
        let aligned = if let Some(span) = cell_span {
            let (display, runs) =
                host.project_cell_text(span.clone(), syntax, text_color, is_header, doc_sel, &theme);
            let mut box_el = div()
                .w_full()
                .min_h(px(row_line_h))
                .line_height(px(row_line_h))
                .text_size(px(grid_font_size))
                .when(alignment == Alignment::Center, |el| el.text_center())
                .when(alignment == Alignment::Right, |el| el.text_right());
            if !display.is_empty() {
                box_el = box_el.child(StyledText::new(display).with_runs(runs));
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

    if is_active_cell && !is_multi_selection {
        element = element.child(
            div()
                .absolute()
                .inset_0()
                .border_1()
                .border_color(theme.accent.primary)
                .when(is_header && column == 0, |el| el.rounded_tl(px(7.)))
                .when(is_header && is_last_col, |el| el.rounded_tr(px(7.)))
                .when(is_last_row && column == 0, |el| el.rounded_bl(px(7.)))
                .when(is_last_row && is_last_col, |el| el.rounded_br(px(7.))),
        );
    } else if is_multi_selection {
        let top_edge = row_index == min_r;
        let bottom_edge = row_index == max_r;
        let left_edge = column == min_c;
        let right_edge = column == max_c;
        element = element.child(
            div()
                .absolute()
                .inset_0()
                .when(top_edge, |el| el.border_t_1())
                .when(bottom_edge, |el| el.border_b_1())
                .when(left_edge, |el| el.border_l_1())
                .when(right_edge, |el| el.border_r_1())
                .border_color(theme.accent.primary)
                .when(is_header && column == 0, |el| el.rounded_tl(px(7.)))
                .when(is_header && is_last_col, |el| el.rounded_tr(px(7.)))
                .when(is_last_row && column == 0, |el| el.rounded_bl(px(7.)))
                .when(is_last_row && is_last_col, |el| el.rounded_br(px(7.))),
        );
    }

    element
}

#[allow(dead_code)]
fn _use_selection(_: Selection) {}
