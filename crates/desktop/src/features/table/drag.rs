//! 表格拖拽排序抓手与浮动预览渲染。

use gpui::{prelude::*, *};
use pumice_core::Table;

use super::{
    TableHost, actions,
    state::{DragAxis, ReorderDrag},
};
use crate::ui::{
    DragGrip, GripOrientation, TableStyle,
    theme::{ActiveTheme, EditorScale, fade},
};

pub fn row_drag_handle<H: TableHost>(
    table: usize,
    row_index: usize,
    top: Pixels,
    row_height: Pixels,
    entity: &Entity<H>,
    cx: &App,
) -> AnyElement {
    let hovered = entity.read(cx).table_state().hover_row_handle == Some((table, row_index));
    let owner_hover = entity.clone();
    let owner_down = entity.clone();
    let grip_id: SharedString = format!("row-grip:{table}:{row_index}").into();
    let bridge_id: SharedString = format!("row-grip-bridge:{table}:{row_index}").into();

    div()
        .absolute()
        .top(top)
        .left(px(-20.))
        .child(
            DragGrip::new(
                grip_id,
                bridge_id,
                GripOrientation::Vertical,
                hovered,
                move |&is_hovered, _, cx| {
                    owner_hover.update(cx, |this, cx| {
                        let key = (table, row_index);
                        if is_hovered {
                            if this.table_state().hover_row_handle != Some(key) {
                                this.table_state_mut().hover_row_handle = Some(key);
                                cx.notify();
                            }
                        } else if this.table_state().hover_row_handle == Some(key) {
                            this.table_state_mut().hover_row_handle = None;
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
            )
            .bridge_span(f32::from(row_height)),
        )
        .into_any_element()
}

pub fn col_drag_handle<H: TableHost>(
    table: usize,
    column: usize,
    left: Pixels,
    col_width: Pixels,
    entity: &Entity<H>,
    cx: &App,
) -> AnyElement {
    let hovered = entity.read(cx).table_state().hover_col_handle == Some((table, column));
    let owner_hover = entity.clone();
    let owner_down = entity.clone();
    let grip_id: SharedString = format!("col-grip:{table}:{column}").into();
    let bridge_id: SharedString = format!("col-grip-bridge:{table}:{column}").into();

    div()
        .absolute()
        .top(px(-18.))
        .left(left)
        .child(
            DragGrip::new(
                grip_id,
                bridge_id,
                GripOrientation::Horizontal,
                hovered,
                move |&is_hovered, _, cx| {
                    owner_hover.update(cx, |this, cx| {
                        let key = (table, column);
                        if is_hovered {
                            if this.table_state().hover_col_handle != Some(key) {
                                this.table_state_mut().hover_col_handle = Some(key);
                                cx.notify();
                            }
                        } else if this.table_state().hover_col_handle == Some(key) {
                            this.table_state_mut().hover_col_handle = None;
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
            )
            .bridge_span(f32::from(col_width)),
        )
        .into_any_element()
}

pub fn render_drag_preview(
    table: &Table,
    col_widths: &[Pixels],
    scroll_x: Pixels,
    drag: &ReorderDrag,
    scale: EditorScale,
    cx: &App,
) -> AnyElement {
    let theme = *cx.theme();
    let style = TableStyle::from_theme(theme, scale);
    let delta = drag.delta_along_axis();
    let default_row_h = style.min_row_height();

    match drag.axis {
        DragAxis::Row => {
            let row_idx = drag.from;
            let cells = &table.rows[row_idx];
            let (orig_top, slot_h) = drag.slots[row_idx];
            let first_slot_top = drag.slots[0].0;
            let rel_top = (orig_top - first_slot_top) + delta;

            let mut preview = div()
                .absolute()
                .top(px(rel_top))
                .left(scroll_x)
                .w(px(drag.table_width.max(200.)))
                .min_h(px(slot_h))
                .flex()
                .rounded(px(6.))
                .border_1()
                .border_color(theme.accent.primary)
                .bg(if row_idx == 0 {
                    style.header_bg
                } else {
                    style.surface_bg
                })
                .text_size(px(style.font_size))
                .line_height(px(style.line_height))
                .shadow(theme.shadow_popover())
                .cursor(CursorStyle::ClosedHand);

            for (column, cell) in cells.iter().enumerate() {
                let w = col_widths.get(column).copied().unwrap_or(px(120.));
                preview = preview.child(
                    div()
                        .w(w)
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .px(px(style.pad_x))
                        .py(px(style.pad_y))
                        .when(column > 0, |el| el.border_l_1().border_color(style.border_color))
                        .text_color(style.text_color)
                        .when(row_idx == 0, |el| el.font_weight(FontWeight::BOLD))
                        .child(cell.replace("\\|", "|")),
                );
            }
            preview.into_any_element()
        }
        DragAxis::Column => {
            let col_idx = drag.from;
            let col_w = col_widths.get(col_idx).copied().unwrap_or(px(120.));
            let mut x_acc = px(0.);
            for w in &col_widths[..col_idx] {
                x_acc += *w;
            }
            let rel_left = x_acc + scroll_x + px(delta);
            let total_h: f32 = if drag.row_heights.len() == table.rows.len() {
                drag.row_heights.iter().sum()
            } else {
                table.rows.len() as f32 * default_row_h
            };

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
                .bg(style.surface_bg)
                .text_size(px(style.font_size))
                .line_height(px(style.line_height))
                .shadow(theme.shadow_popover())
                .cursor(CursorStyle::ClosedHand);

            for (r, row) in table.rows.iter().enumerate() {
                let row_h = drag.row_heights.get(r).copied().unwrap_or(default_row_h);
                let text = row
                    .get(col_idx)
                    .map(|s| s.replace("\\|", "|"))
                    .unwrap_or_default();
                let is_last = r + 1 == table.rows.len();
                preview = preview.child(
                    div()
                        .w_full()
                        .h(px(row_h))
                        .flex()
                        .flex_col()
                        .justify_center()
                        .px(px(style.pad_x))
                        .py(px(style.pad_y))
                        .when(!is_last, |el| {
                            el.border_b_1().border_color(style.border_color)
                        })
                        .when(r == 0, |el| {
                            el.bg(fade(style.header_bg, 0.96))
                                .font_weight(FontWeight::BOLD)
                        })
                        .when(r > 0 && r % 2 == 0, |el| el.bg(style.stripe_bg))
                        .text_color(style.text_color)
                        .child(text),
                );
            }
            preview.into_any_element()
        }
    }
}
