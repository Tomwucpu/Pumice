//! 插入表格居中行列设置模态框（8×6 交互式网格点选 + 行列步进微调）。

use gpui::{prelude::*, *};

use super::Workspace;
use crate::ui::{
    Field, Modal, icons,
    theme::{ActiveTheme, Theme, fade},
};

const GRID_COLS: usize = 8;
const GRID_ROWS: usize = 6;
const MIN_COLS: usize = 1;
const MAX_COLS: usize = 50;
const MIN_ROWS: usize = 2;
const MAX_ROWS: usize = 100;

pub struct InsertTableModalState {
    pub open: bool,
    pub cols_field: Entity<Field>,
    pub rows_field: Entity<Field>,
    pub hover_cell: Option<(usize, usize)>,
    pub error: Option<String>,
}

impl InsertTableModalState {
    pub fn new(cx: &mut Context<Workspace>) -> Self {
        let cols_field = cx.new(|cx| {
            Field::new_mono("3", cx)
                .placeholder("1–50")
                .plain()
                .centered()
        });
        let rows_field = cx.new(|cx| {
            Field::new_mono("4", cx)
                .placeholder("2–100")
                .plain()
                .centered()
        });
        Self {
            open: false,
            cols_field,
            rows_field,
            hover_cell: None,
            error: None,
        }
    }

    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Workspace>) {
        self.error = None;
        self.hover_cell = None;
        self.open = true;
        self.cols_field.update(cx, |f, cx| {
            f.set("3", cx);
            f.select_all(cx);
        });
        self.rows_field.update(cx, |f, cx| {
            f.set("4", cx);
        });
        self.cols_field.read(cx).focus().focus(window);
    }

    pub fn close(&mut self, _cx: &mut Context<Workspace>) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        self.hover_cell = None;
        self.error = None;
        true
    }

    pub fn parse_dimensions(&self, cx: &App) -> Result<(usize, usize), String> {
        let cols_raw = self.cols_field.read(cx).text();
        let rows_raw = self.rows_field.read(cx).text();
        let cols = cols_raw
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("请输入有效的列数（{MIN_COLS} ~ {MAX_COLS}）"))?;
        let rows = rows_raw
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("请输入有效的行数（{MIN_ROWS} ~ {MAX_ROWS}）"))?;
        if !(MIN_COLS..=MAX_COLS).contains(&cols) {
            return Err(format!("列数需在 {MIN_COLS} ~ {MAX_COLS} 之间"));
        }
        if !(MIN_ROWS..=MAX_ROWS).contains(&rows) {
            return Err(format!("行数需在 {MIN_ROWS} ~ {MAX_ROWS} 之间（含表头行）"));
        }
        Ok((rows, cols))
    }

    fn parsed_or_clamped_col(&self, cx: &App) -> usize {
        self.cols_field
            .read(cx)
            .text()
            .trim()
            .parse::<usize>()
            .unwrap_or(3)
            .clamp(MIN_COLS, MAX_COLS)
    }

    fn parsed_or_clamped_row(&self, cx: &App) -> usize {
        self.rows_field
            .read(cx)
            .text()
            .trim()
            .parse::<usize>()
            .unwrap_or(4)
            .clamp(MIN_ROWS, MAX_ROWS)
    }

    pub fn set_dimensions(&mut self, cols: usize, rows: usize, cx: &mut Context<Workspace>) {
        let cols = cols.clamp(MIN_COLS, MAX_COLS);
        let rows = rows.clamp(MIN_ROWS, MAX_ROWS);
        self.error = None;
        self.cols_field.update(cx, |f, cx| {
            f.set(&cols.to_string(), cx);
        });
        self.rows_field.update(cx, |f, cx| {
            f.set(&rows.to_string(), cx);
        });
        cx.notify();
    }

    pub fn step_cols(&mut self, delta: isize, cx: &mut Context<Workspace>) {
        let cur = self.parsed_or_clamped_col(cx) as isize;
        let next = (cur + delta).clamp(MIN_COLS as isize, MAX_COLS as isize) as usize;
        self.error = None;
        self.cols_field.update(cx, |f, cx| {
            f.set(&next.to_string(), cx);
            f.select_all(cx);
        });
        cx.notify();
    }

    pub fn step_rows(&mut self, delta: isize, cx: &mut Context<Workspace>) {
        let cur = self.parsed_or_clamped_row(cx) as isize;
        let next = (cur + delta).clamp(MIN_ROWS as isize, MAX_ROWS as isize) as usize;
        self.error = None;
        self.rows_field.update(cx, |f, cx| {
            f.set(&next.to_string(), cx);
            f.select_all(cx);
        });
        cx.notify();
    }

    fn render_stepper_field(
        id: &'static str,
        label: &'static str,
        range_hint: &'static str,
        value: usize,
        min: usize,
        max: usize,
        field: &Entity<Field>,
        theme: Theme,
        window: &Window,
        cx: &App,
        on_dec: impl Fn(&mut Window, &mut App) + 'static,
        on_inc: impl Fn(&mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let focused = field.read(cx).focus().is_focused(window);
        let at_min = value <= min;
        let at_max = value >= max;
        let border_color = if focused {
            theme.accent.primary
        } else {
            theme.borders.strong
        };

        let dec_btn = div()
            .id((id, 0usize))
            .w(px(30.))
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(theme.borders.subtle)
            .flex()
            .items_center()
            .justify_center()
            .when(at_min, |el| {
                el.opacity(0.32).cursor_default()
            })
            .when(!at_min, |el| {
                el.cursor(CursorStyle::PointingHand)
                    .hover(move |s| s.bg(theme.states.hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| on_dec(window, cx))
            })
            .child(
                div()
                    .w(px(9.))
                    .h(px(1.5))
                    .rounded_full()
                    .bg(theme.text.secondary),
            );

        let inc_btn = div()
            .id((id, 1usize))
            .w(px(30.))
            .h_full()
            .flex_shrink_0()
            .border_l_1()
            .border_color(theme.borders.subtle)
            .flex()
            .items_center()
            .justify_center()
            .when(at_max, |el| {
                el.opacity(0.32)
                    .cursor_default()
                    .text_color(theme.text.secondary)
            })
            .when(!at_max, |el| {
                el.cursor(CursorStyle::PointingHand)
                    .text_color(theme.text.secondary)
                    .hover(move |s| s.bg(theme.states.hover).text_color(theme.text.primary))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| on_inc(window, cx))
            })
            .child(icons::inherit(icons::PLUS, 11.));

        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text.primary)
                            .child(label),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.text.muted)
                            .child(range_hint),
                    ),
            )
            .child(
                div()
                    .h(px(32.))
                    .w_full()
                    .rounded(px(8.))
                    .bg(theme.surfaces.panel_bg)
                    .when(focused, |el| el.border(px(1.5)))
                    .when(!focused, |el| el.border_1())
                    .border_color(border_color)
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .child(dec_btn)
                    .child(div().flex_1().min_w_0().child(field.clone()))
                    .child(inc_btn),
            )
            .into_any_element()
    }

    pub fn render(&self, entity: &Entity<Workspace>, window: &Window, cx: &App) -> Option<AnyElement> {
        if !self.open {
            return None;
        }
        let theme = *cx.theme();
        let owner_cancel = entity.clone();
        let owner_confirm = entity.clone();
        let cols_focus = self.cols_field.read(cx).focus().clone();
        let rows_focus = self.rows_field.read(cx).focus().clone();

        let parsed = self.parse_dimensions(cx).ok();
        let cur_cols = parsed.map(|(_, c)| c).unwrap_or_else(|| self.parsed_or_clamped_col(cx));
        let cur_rows = parsed.map(|(r, _)| r).unwrap_or_else(|| self.parsed_or_clamped_row(cx));

        let is_hovering = self.hover_cell.is_some();
        let (active_cols, active_rows, badge_text) = if let Some((hc, hr)) = self.hover_cell {
            (hc, hr, format!("{hc} × {hr}"))
        } else if let Some((pr, pc)) = parsed {
            let suffix = if pc > GRID_COLS || pr > GRID_ROWS {
                " · 自定义"
            } else {
                ""
            };
            (
                pc.min(GRID_COLS),
                pr.min(GRID_ROWS),
                format!("{pc} × {pr}{suffix}"),
            )
        } else {
            (0, 0, "请输入有效尺寸".to_owned())
        };

        let grid_leave_owner = entity.clone();
        let mut grid_rows_el = div()
            .id("table-grid-matrix")
            .flex()
            .flex_col()
            .items_center()
            .gap(px(4.))
            .on_hover(move |&hovered, _, cx| {
                if !hovered {
                    grid_leave_owner.update(cx, |this, cx| {
                        if this.table_modal.hover_cell.take().is_some() {
                            cx.notify();
                        }
                    });
                }
            });

        for r in 0..GRID_ROWS {
            let mut row_el = div().flex().items_center().gap(px(4.));
            for c in 0..GRID_COLS {
                let target_cols = c + 1;
                let target_rows = (r + 1).max(MIN_ROWS);
                let selected = c < active_cols && r < active_rows;
                let is_header = r == 0;

                let cell_bg: Hsla = if selected {
                    if is_header {
                        fade(theme.accent.primary, if is_hovering { 0.48 } else { 0.36 })
                    } else {
                        fade(theme.accent.primary, if is_hovering { 0.2 } else { 0.14 })
                    }
                } else if is_header {
                    theme.surfaces.table_head_bg.into()
                } else {
                    theme.surfaces.window_bg.into()
                };

                let cell_border: Hsla = if selected {
                    fade(theme.accent.primary, if is_header { 0.72 } else { 0.45 })
                } else if is_header {
                    theme.borders.strong.into()
                } else {
                    theme.borders.subtle.into()
                };

                let hover_owner = entity.clone();
                let click_owner = entity.clone();
                let cell_ix = r * GRID_COLS + c;
                row_el = row_el.child(
                    div()
                        .id(("table-grid-cell", cell_ix))
                        .w(px(36.))
                        .h(px(19.))
                        .rounded(px(4.))
                        .bg(cell_bg)
                        .border_1()
                        .border_color(cell_border)
                        .cursor(CursorStyle::PointingHand)
                        .on_hover(move |&hovered, _, cx| {
                            hover_owner.update(cx, |this, cx| {
                                let next = hovered.then_some((target_cols, target_rows));
                                if hovered && this.table_modal.hover_cell != next {
                                    this.table_modal.hover_cell = next;
                                    cx.notify();
                                } else if !hovered
                                    && this.table_modal.hover_cell
                                        == Some((target_cols, target_rows))
                                {
                                    this.table_modal.hover_cell = None;
                                    cx.notify();
                                }
                            });
                        })
                        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                            cx.stop_propagation();
                            click_owner.update(cx, |this, cx| {
                                this.table_modal
                                    .set_dimensions(target_cols, target_rows, cx);
                                if event.click_count >= 2 {
                                    this.confirm_table_modal(window, cx);
                                }
                            });
                        }),
                );
            }
            grid_rows_el = grid_rows_el.child(row_el);
        }

        let grid_panel = div()
            .p(px(12.))
            .rounded(px(8.))
            .bg(theme.surfaces.panel_bg)
            .border_1()
            .border_color(theme.borders.subtle)
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text.secondary)
                                    .child("快速点选维度"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(theme.text.muted)
                                    .child("· 首行为表头"),
                            ),
                    )
                    .child(
                        div()
                            .px(px(8.))
                            .py(px(2.))
                            .rounded(px(999.))
                            .bg(if parsed.is_some() || is_hovering {
                                Hsla::from(theme.accent.soft)
                            } else {
                                fade(theme.accent.danger, 0.12)
                            })
                            .text_size(px(11.5))
                            .font_family(theme.mono())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if parsed.is_some() || is_hovering {
                                theme.accent.primary
                            } else {
                                theme.accent.danger
                            })
                            .child(badge_text),
                    ),
            )
            .child(grid_rows_el);

        let dec_cols_owner = entity.clone();
        let inc_cols_owner = entity.clone();
        let dec_rows_owner = entity.clone();
        let inc_rows_owner = entity.clone();

        let steppers = div()
            .flex()
            .items_start()
            .gap(px(12.))
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "tab" {
                    if cols_focus.is_focused(window) {
                        rows_focus.focus(window);
                    } else {
                        cols_focus.focus(window);
                    }
                    cx.stop_propagation();
                }
            })
            .child(Self::render_stepper_field(
                "table-cols-step",
                "列数",
                "1–50",
                cur_cols,
                MIN_COLS,
                MAX_COLS,
                &self.cols_field,
                theme,
                window,
                cx,
                move |_, cx| {
                    dec_cols_owner.update(cx, |this, cx| this.table_modal.step_cols(-1, cx));
                },
                move |_, cx| {
                    inc_cols_owner.update(cx, |this, cx| this.table_modal.step_cols(1, cx));
                },
            ))
            .child(Self::render_stepper_field(
                "table-rows-step",
                "行数",
                "2–100 · 含表头",
                cur_rows,
                MIN_ROWS,
                MAX_ROWS,
                &self.rows_field,
                theme,
                window,
                cx,
                move |_, cx| {
                    dec_rows_owner.update(cx, |this, cx| this.table_modal.step_rows(-1, cx));
                },
                move |_, cx| {
                    inc_rows_owner.update(cx, |this, cx| this.table_modal.step_rows(1, cx));
                },
            ));

        Some(
            Modal::new(
                "insert-table-modal",
                "插入表格",
                move |window, cx| {
                    owner_cancel.update(cx, |this, cx| this.close_table_modal(window, cx));
                },
                move |window, cx| {
                    owner_confirm.update(cx, |this, cx| this.confirm_table_modal(window, cx));
                },
            )
            .width(412.)
            .description("悬停并单击网格快速选取行列，或在下方精确微调表格尺寸。")
            .footer_hint("双击网格或按 Enter 插入 · Esc 取消")
            .labels("取消", "插入表格")
            .child(grid_panel)
            .child(steppers)
            .error(self.error.clone().map(Into::into))
            .into_any_element(),
        )
    }
}
