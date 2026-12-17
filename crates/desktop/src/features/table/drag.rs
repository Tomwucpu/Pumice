//! 表格拖拽排序抓手与浮动预览渲染。

use gpui::{prelude::*, *};
use pumice_core::Table;

use super::{
    TableHost, actions,
    state::{DragAxis, ReorderDrag},
};
use crate::ui::{
    DragGrip, GripOrientation,
    theme::{ActiveTheme, EditorScale, fade},
};

pub fn row_drag_handle<H: TableHost>(
    table: usize,
    row_index: usize,
    top: Pixels,
    entity: &Entity<H>,
    cx: &App,
) -> AnyElement {
    let theme = *cx.theme();
    let hovered = entity.read(cx).table_state().hover_row_handle == Some((table, row_index));
    let owner_hover = entity.clone();
    let owner_down = entity.clone();

    div()
        .absolute()
        .top(top - px(4.))
        .left(px(-20.))
        .child(DragGrip::new(
            ("row-grip", row_index),
            ("row-grip-bridge", row_index),
            ("row-grip-fade", row_index),
            GripOrientation::Vertical,
            hovered,
            move |&is_hovered, _, cx| {
                owner_hover.update(cx, |this, cx| {
                    let next = is_hovered.then_some((table, row_index));
                    if this.table_state().hover_row_handle != next {
                        this.table_state_mut().hover_row_handle = next;
                        cx.notify();
                    }
                });
            },
            move |event, window, cx| {
                let pos = event.position;
                owner_down.update(cx, |this, cx| {
                    actions::start_reorder(this, table, DragAxis::Row, row_index, pos, window, cx);
                });
            },
        ))
        .when(false, move |el| el.bg(theme.accent.soft))
        .into_any_element()
}

pub fn col_drag_handle<H: TableHost>(
    table: usize,
    column: usize,
    left: Pixels,
    entity: &Entity<H>,
    cx: &App,
) -> AnyElement {
    let hovered = entity.read(cx).table_state().hover_col_handle == Some((table, column));
    let owner_hover = entity.clone();
    let owner_down = entity.clone();

    div()
        .absolute()
        .top(px(-16.))
        .left(left)
        .child(DragGrip::new(
            ("col-grip", column),
            ("col-grip-bridge", column),
            ("col-grip-fade", column),
            GripOrientation::Horizontal,
            hovered,
            move |&is_hovered, _, cx| {
                owner_hover.update(cx, |this, cx| {
                    let next = is_hovered.then_some((table, column));
                    if this.table_state().hover_col_handle != next {
                        this.table_state_mut().hover_col_handle = next;
                        cx.notify();
                    }
                });
            },
            move |event, window, cx| {
                let pos = event.position;
                owner_down.update(cx, |this, cx| {
                    actions::start_reorder(this, table, DragAxis::Column, column, pos, window, cx);
                });
            },
        ))
        .into_any_element()
}

pub fn render_drag_preview(
    table: &Table,
    col_widths: &[Pixels],
    extra_last_w: Pixels,
    scroll_x: Pixels,
    drag: &ReorderDrag,
    scale: EditorScale,
    cx: &App,
) -> AnyElement {
    let theme = *cx.theme();
    let delta = drag.delta_along_axis();
    let row_line_h = scale.grid_row_line_h();
    let cell_pad_x = scale.cell_pad_x();
    let cell_pad_y = scale.cell_pad_y();

    match drag.axis {
        DragAxis::Row => {
            let row_idx = drag.from;
            let cells = &table.rows[row_idx];
            let (orig_top, slot_h) = drag.slots[row_idx];
            let first_slot_top = drag.slots[0].0;
            let rel_top = (orig_top - first_slot_top) + delta;
            let columns = table.alignment.len();

            let mut preview = div()
                .absolute()
                .top(px(rel_top))
                .left(px(0.))
                .w(px(drag.table_width.max(200.)))
                .min_h(px(slot_h))
                .flex()
                .rounded(px(6.))
                .border_1()
                .border_color(theme.accent.primary)
                .bg(theme.surfaces.window_bg)
                .shadow(theme.shadow_popover())
                .cursor(CursorStyle::ClosedHand);

            for (column, cell) in cells.iter().enumerate() {
                let is_last = column + 1 == columns;
                let w = col_widths[column] + if is_last { extra_last_w } else { px(0.) };
                preview = preview.child(
                    div()
                        .w(w)
                        .flex_shrink_0()
                        .px(px(cell_pad_x))
                        .py(px(cell_pad_y))
                        .when(column > 0, |el| el.border_l_1().border_color(theme.borders.subtle))
                        .text_color(if row_idx == 0 || column == 0 {
                            theme.text.primary
                        } else {
                            theme.text.secondary
                        })
                        .when(row_idx == 0, |el| el.font_weight(FontWeight::BOLD))
                        .child(cell.replace("\\|", "|")),
                );
            }
            preview.into_any_element()
        }
        DragAxis::Column => {
            let col_idx = drag.from;
            let columns = table.alignment.len();
            let col_w = col_widths[col_idx] + if col_idx + 1 == columns { extra_last_w } else { px(0.) };
            let mut x_acc = px(0.);
            for w in &col_widths[..col_idx] {
                x_acc += *w;
            }
            let rel_left = x_acc + scroll_x + px(delta);
            let total_h: f32 = table.rows.len() as f32 * (row_line_h + cell_pad_y * 2.);

            let mut preview = div()
                .absolute()
                .top(px(0.))
                .left(rel_left)
                .w(col_w)
                .min_h(px(total_h))
                .flex()
                .flex_col()
                .rounded(px(6.))
                .border_1()
                .border_color(theme.accent.primary)
                .bg(theme.surfaces.window_bg)
                .shadow(theme.shadow_popover())
                .cursor(CursorStyle::ClosedHand);

            for (r, row) in table.rows.iter().enumerate() {
                let text = row
                    .get(col_idx)
                    .map(|s| s.replace("\\|", "|"))
                    .unwrap_or_default();
                preview = preview.child(
                    div()
                        .w_full()
                        .min_h(px(row_line_h + cell_pad_y * 2.))
                        .px(px(cell_pad_x))
                        .py(px(cell_pad_y))
                        .when(r > 0, |el| el.border_t_1().border_color(theme.borders.subtle))
                        .when(r == 0, |el| {
                            el.bg(fade(theme.surfaces.head_bg, 0.95))
                                .font_weight(FontWeight::BOLD)
                        })
                        .text_color(if r == 0 || col_idx == 0 {
                            theme.text.primary
                        } else {
                            theme.text.secondary
                        })
                        .child(text),
                );
            }
            preview.into_any_element()
        }
    }
}
