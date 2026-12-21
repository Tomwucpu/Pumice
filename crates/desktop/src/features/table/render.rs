//! 表格网格渲染、自适应列宽、横向溢出渐隐与单元格投影绘制。

use std::ops::Range;

use gpui::{prelude::*, *};
use pumice_core::{Alignment, Selection, Table, allocate_column_widths};

use super::{
    ProjectedCell, TableHost, actions, drag,
    state::{DragAxis, GridSelection, SETTLE_DURATION, TableLayoutFallback},
    toolbar,
};
use crate::ui::{
    DeferredPopoverPin, PopoverAlign, PopoverPlacement, anim,
    actions::{
        BackTab, Backspace, Copy, Delete, Down, Enter, ExitCodeBlock, Left, Paste, Right, Tab,
        TableDeleteRow, Up,
    },
    inline_code::{self, CodeText, CodeTextStyle},
    theme::{ActiveTheme, Theme, UI_FONT, fade, metrics, mix},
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

#[allow(clippy::too_many_arguments)]
pub fn grid_for_row<H: TableHost>(
    host: &H,
    row: usize,
    line: Range<usize>,
    width: Pixels,
    entity: &Entity<H>,
    measure_only: bool,
    window: &mut Window,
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
    Some(grid_view(
        host, range, table, selected, width, top_pad, entity, measure_only, window, cx,
    ))
}

#[allow(clippy::too_many_arguments)]
fn measure_col_widths<H: TableHost>(
    host: &H,
    table: &Table,
    projected: &[Vec<Option<ProjectedCell>>],
    selected: Option<GridSelection>,
    available_width: Pixels,
    theme: Theme,
    window: &mut Window,
    cx: &App,
) -> Vec<Pixels> {
    let columns = table.alignment.len();
    if columns == 0 {
        return Vec::new();
    }
    let scale = host.editor_scale();
    let font_size = scale.grid_font_size();
    let padding = scale.cell_pad_x() * 2.0;
    let mut min_w = vec![padding; columns];
    let mut max_w = vec![padding; columns];
    let grid = host.table_state();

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
            let is_editing_here = selected.is_some()
                && grid.edit.is_some()
                && grid.edit_cell == Some((row_index, col));

            let (line_w, atom_w) = if is_editing_here && let Some(field) = &grid.edit {
                let raw = field.read(cx).text();
                if raw.is_empty() {
                    (0.0, 0.0)
                } else {
                    let mut font_desc = font(UI_FONT);
                    if is_header {
                        font_desc.weight = FontWeight::BOLD;
                    }
                    let run = TextRun {
                        len: raw.len(),
                        font: font_desc,
                        color: text_color.into(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let lw = f32::from(
                        window
                            .text_system()
                            .shape_line(SharedString::from(raw.clone()), px(font_size), &[run], None)
                            .width,
                    );
                    let aw = max_unbreakable_atom_width(&raw, font_size, is_header, text_color, window);
                    (lw, aw)
                }
            } else if let Some(Some(proj)) = projected.get(row_index).and_then(|r| r.get(col)) {
                if proj.display.is_empty() {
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
            min_w[col] = min_w[col].max(floor + padding);
            max_w[col] = max_w[col].max(line_w + padding);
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
    table: Table,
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
    let min_table_w = (width - px(2.)).max(px(0.));

    let syntax = host.view_syntax();
    let doc_sel = (!host.editor_source())
        .then(|| host.doc_selection_range())
        .filter(|sel| !sel.is_empty() && sel.start < range.end && range.start < sel.end);
    let cell_spans = Table::cell_spans(&host.doc_slice(range.clone()));
    let projected: Vec<Vec<Option<ProjectedCell>>> = table
        .rows
        .iter()
        .enumerate()
        .map(|(row_index, cells)| {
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
                    let span = cell_spans
                        .get(row_index)
                        .and_then(|row| row.get(column))
                        .map(|s| (range.start + s.start)..(range.start + s.end))?;
                    Some(host.project_cell_text(
                        span,
                        syntax,
                        text_color,
                        is_header,
                        doc_sel.as_ref(),
                        &theme,
                    ))
                })
                .collect()
        })
        .collect();

    let col_widths = measure_col_widths(
        host,
        &table,
        &projected,
        selected,
        min_table_w,
        theme,
        window,
        cx,
    );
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
                        entry.table_bounds = Some(bounds);
                        entry.rows.resize(row_count, Bounds::default());
                        entry.cols.resize(columns, Bounds::default());
                    },
                    |_, (), _, _| (),
                )
                .absolute()
                .inset_0(),
            )
        });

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
        let can_type_into_cell = grid.edit.is_none();
        scroll_box = scroll_box
            .on_action({
                let o = owner.clone();
                move |_: &Enter, window, cx| o.update(cx, |this, cx| actions::grid_enter_down(this, window, cx))
            })
            .on_action({
                let o = owner.clone();
                move |_: &ExitCodeBlock, window, cx| {
                    o.update(cx, |this, cx| actions::grid_insert_row_below(this, window, cx))
                }
            })
            .on_action({
                let o = owner.clone();
                move |_: &TableDeleteRow, window, cx| {
                    o.update(cx, |this, cx| actions::grid_remove_row_shortcut(this, window, cx))
                }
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
                move |_: &Left, window, cx| o.update(cx, |this, cx| actions::grid_step_horizontal(this, false, window, cx))
            })
            .on_action({
                let o = owner.clone();
                move |_: &Right, window, cx| o.update(cx, |this, cx| actions::grid_step_horizontal(this, true, window, cx))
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
                    o.update(cx, |this, cx| actions::grid_clear_selected(this, window, cx))
                }
            })
            .on_action({
                let o = owner.clone();
                move |_: &Backspace, window, cx| {
                    o.update(cx, |this, cx| actions::grid_clear_selected(this, window, cx))
                }
            });
        if can_type_into_cell {
            let o = owner.clone();
            scroll_box = scroll_box.on_key_down(move |event: &KeyDownEvent, window, cx| {
                let mods = event.keystroke.modifiers;
                if mods.control || mods.alt || mods.platform {
                    return;
                }
                if let Some(ch) = event.keystroke.key_char.as_deref()
                    && !ch.is_empty()
                    && !ch.chars().any(char::is_control)
                {
                    cx.stop_propagation();
                    o.update(cx, |this, cx| actions::grid_enter_with_text(this, ch, window, cx));
                }
            });
        }
    }

    for (row_index, cells) in table.rows.iter().enumerate() {
        let is_dragged_row =
            active_reorder.is_some_and(|d| d.axis == DragAxis::Row && d.from == row_index);
        let is_last_row = row_index + 1 == row_count;
        let row_metrics_ref = grid.metrics.clone();

        let row_key: SharedString = format!("grid-row:{start}:{row_index}").into();
        let mut row_el = div()
            .id(row_key)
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
            .when(!measure_only, |el| {
                el.child(
                    canvas(
                        move |bounds, _, _| {
                            let mut map = row_metrics_ref.borrow_mut();
                            let entry = map.entry(start).or_default();
                            if entry.rows.len() <= row_index {
                                entry.rows.resize(row_index + 1, Bounds::default());
                            }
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

            let proj_cell = projected
                .get(row_index)
                .and_then(|row| row.get(column))
                .and_then(|item| item.as_ref());
            let mut cell_el = render_cell(
                host,
                &range,
                cell_id,
                cell,
                proj_cell,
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

            if row_index == 0 && !measure_only {
                cell_el = cell_el.child(
                    canvas(
                        move |bounds, _, _| {
                            let mut map = cell_metrics_ref.borrow_mut();
                            let entry = map.entry(start).or_default();
                            if entry.cols.len() <= column {
                                entry.cols.resize(column + 1, Bounds::default());
                            }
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
        let first_slot_top = drag_st.slots.first().map_or(0.0, |s| s.0);
        let first_slot_left = drag_st.slots.first().map_or(0.0, |s| s.0);
        let (target_slot_start, target_slot_size) = drag_st.slots[drag_st.target];
        let dragged_size = drag_st.slots[drag_st.from].1;
        match drag_st.axis {
            DragAxis::Row => {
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
    let mut table_shell = div().relative().w(width).child(scroll_box);

    if total_inner_w > min_table_w + px(0.5) {
        let scrolled = f32::from(-scroll_x).max(0.0);
        let max_scroll = f32::from(total_inner_w - min_table_w).max(0.0);
        let left_alpha = (scrolled / OVERFLOW_FADE_W).clamp(0.0, 1.0);
        let right_alpha = ((max_scroll - scrolled) / OVERFLOW_FADE_W).clamp(0.0, 1.0);
        let edge_bg = theme.surfaces.window_bg;
        if left_alpha > 0.01 {
            table_shell = table_shell.child(
                div()
                    .absolute()
                    .top(px(1.))
                    .bottom(px(1.))
                    .left(px(1.))
                    .w(px(OVERFLOW_FADE_W))
                    .rounded_l(px(7.))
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
                    .top(px(1.))
                    .bottom(px(1.))
                    .right(px(1.))
                    .w(px(OVERFLOW_FADE_W))
                    .rounded_r(px(7.))
                    .bg(linear_gradient(
                        270.,
                        linear_color_stop(fade(edge_bg, right_alpha), 0.),
                        linear_color_stop(fade(edge_bg, 0.), 1.),
                    )),
            );
        }
    }

    let metrics_snapshot = grid.metrics.borrow().get(&start).cloned();
    if active_reorder.is_none() {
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
        {
            let measured = metrics_snapshot.as_ref().and_then(|m| {
                let tb = m.table_bounds?;
                let rb = m.rows.get(r).copied().filter(|b| b.size.height > px(0.))?;
                Some((rb.top() - tb.top() + px(1.), rb.size.height))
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
                    (px(default_row_h * r as f32 + 1.), px(default_row_h))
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
        if columns > 1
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

    if let Some(drag_st) = active_reorder {
        table_shell = table_shell.child(drag::render_drag_preview(
            &table,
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

    if selected.is_some()
        && active_reorder.is_none()
        && !host.overlay_blocked()
        && let Some(selection) = selected
        && let Some(bar) = toolbar::render_floating_toolbar(host, &range, &table, selection, entity, cx)
    {
        let too_close_to_top = metrics_snapshot
            .as_ref()
            .and_then(|m| m.table_bounds)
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
    cell: &str,
    projected: Option<&ProjectedCell>,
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
                    if let Some(focus) = &this.table_state().focus {
                        focus.focus(window);
                    }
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
        let aligned = if let Some(proj) = projected {
            let mut box_el = div()
                .w_full()
                .min_h(px(row_line_h))
                .line_height(px(row_line_h))
                .text_size(px(grid_font_size))
                .when(alignment == Alignment::Center, |el| el.text_center())
                .when(alignment == Alignment::Right, |el| el.text_right());
            if !proj.code_spans.is_empty() {
                box_el = box_el.child(CodeText {
                    text: proj.display.clone(),
                    runs: proj.runs.clone(),
                    code_spans: proj.code_spans.clone(),
                    selection: proj.selection.clone(),
                    style: CodeTextStyle {
                        font_size: px(grid_font_size),
                        line_height: px(row_line_h),
                        padding: inline_code::padding_y(scale.text_scale),
                        align: match alignment {
                            Alignment::Center => TextAlign::Center,
                            Alignment::Right => TextAlign::Right,
                            _ => TextAlign::Left,
                        },
                        background: theme.markdown.inline_code_bg.into(),
                        selected_background: mix(
                            theme.markdown.inline_code_bg,
                            theme.states.sel,
                            0.55,
                        )
                        .into(),
                    },
                    layout_sink: None,
                });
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
