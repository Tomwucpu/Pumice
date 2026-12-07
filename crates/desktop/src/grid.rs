use std::{collections::BTreeMap, ops::Range};

use gpui::{prelude::*, *};
use pumice_core::{Markdown, Selection, Table};

use crate::{
    editor::{BackTab, Copy, Delete, Enter, Paste, Tab},
    field::Field,
    theme::Theme,
    workspace::{Workspace, command},
};

type Cell = (usize, usize);

#[derive(Default)]
pub struct GridState {
    selected: Option<GridSelection>,
    edit: Option<Entity<Field>>,
    widths: BTreeMap<usize, Vec<Pixels>>,
    dragging: bool,
    resize: Option<(usize, usize, Pixels, Pixels)>,
    focus: Option<FocusHandle>,
}

impl GridState {
    /// 表格是否处于选中状态，供 Esc 分层关闭使用。
    pub fn is_active(&self) -> bool {
        self.selected.is_some()
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Workspace>) {
        if let Some(field) = &self.edit {
            field.update(cx, |field, cx| field.set_theme(theme, cx));
        }
    }
}

#[derive(Clone, Copy)]
struct GridSelection {
    start: usize,
    end: usize,
    anchor: Cell,
    head: Cell,
}

#[derive(Clone, Copy)]
struct GridDrag {
    table: usize,
    index: usize,
    column: bool,
    theme: Theme,
}

impl Render for GridDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        div()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(6.))
            .bg(theme.window_bg)
            .border_1()
            .border_color(theme.border)
            .text_size(px(12.))
            .text_color(theme.text_2)
            .child(if self.column {
                "移动列"
            } else {
                "移动行"
            })
    }
}

impl Workspace {
    pub fn decorations(
        &self,
        mut line: Div,
        span: Range<usize>,
        reveal: Option<&Range<usize>>,
        width: Pixels,
        theme: &Theme,
        syntax: &Markdown,
    ) -> Div {
        let pictures = &syntax.pictures[syntax
            .pictures
            .partition_point(|item| item.range.start < span.start)..];
        for picture in pictures
            .iter()
            .take_while(|item| item.range.start < span.end)
        {
            if reveal == Some(&picture.range) {
                continue;
            }
            if let Some(path) = self.picture(&picture.target) {
                line = line.child(
                    div().w(width).py(px(6.)).child(
                        img(path)
                            .max_w(width)
                            .w(width.min(px(640.)))
                            .h(px(260.))
                            .rounded(px(8.))
                            .object_fit(ObjectFit::Contain)
                            .with_fallback({
                                let alt = picture.alt.clone();
                                let theme = *theme;
                                move || {
                                    div()
                                        .p(px(12.))
                                        .rounded(px(8.))
                                        .border_1()
                                        .border_color(theme.border)
                                        .bg(theme.panel_bg)
                                        .text_size(px(12.5))
                                        .text_color(theme.text_3)
                                        .child(format!("无法显示图片 {alt}"))
                                        .into_any_element()
                                }
                            }),
                    ),
                );
            } else {
                line = line.child(
                    div().w(width).py(px(6.)).child(
                        div()
                            .px(px(12.))
                            .py(px(10.))
                            .rounded(px(8.))
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.panel_bg)
                            .text_size(px(12.5))
                            .text_color(theme.text_3)
                            .child(format!("图片 {}", picture.alt)),
                    ),
                );
            }
        }
        line
    }

    pub fn grid_for_row(
        &self,
        row: usize,
        line: Range<usize>,
        width: Pixels,
        entity: &Entity<Self>,
    ) -> Option<AnyElement> {
        if self.editor.source || self.editor.has_composition() {
            return None;
        }
        let source = &self.editor.doc;
        let active = self
            .grid
            .selected
            .map(|selection| selection.start..selection.end);
        let range = if let Some(syntax) = self.editor.analysis() {
            let tables = &syntax.tables;
            tables.get(tables.partition_point(|table| table.end <= line.start))?
        } else {
            active.as_ref().filter(|range| range.end > line.start)?
        };
        if range.start >= line.end {
            return None;
        }
        let selected = self
            .grid
            .selected
            .filter(|selection| selection.start == range.start);
        if selected.is_none() && range.contains(&self.editor.selection.head) {
            return None;
        }
        let start_line = source.line_at(range.start);
        if let Some(table) = Table::parse(&source.slice(range.clone())) {
            if row == start_line {
                Some(self.grid_view(range.clone(), table, selected, width, entity))
            } else {
                Some(div().h_0().into_any_element())
            }
        } else {
            None
        }
    }

    fn grid_view(
        &self,
        range: Range<usize>,
        table: Table,
        selected: Option<GridSelection>,
        width: Pixels,
        entity: &Entity<Self>,
    ) -> AnyElement {
        let start = range.start;
        let theme = self.theme;
        let mut grid = div()
            .id(("table", start))
            .w(width)
            .my(px(8.))
            .border_1()
            .border_color(theme.border)
            .rounded(px(8.))
            .text_size(px(14.))
            .text_color(theme.text_2)
            .overflow_x_scroll()
            .cursor(CursorStyle::Arrow)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        if selected.is_some()
            && let Some(focus) = &self.grid.focus
        {
            grid = grid.track_focus(focus).key_context("Editor");
        }
        if selected.is_some() {
            let owner = entity.clone();
            grid = grid
                .on_action({
                    let owner = owner.clone();
                    move |_: &Enter, window, cx| {
                        owner.update(cx, |this, cx| this.grid_enter(window, cx))
                    }
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &Tab, window, cx| {
                        owner.update(cx, |this, cx| this.grid_tab(false, window, cx))
                    }
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &BackTab, window, cx| {
                        owner.update(cx, |this, cx| this.grid_tab(true, window, cx))
                    }
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &Paste, window, cx| {
                        owner.update(cx, |this, cx| this.grid_paste(window, cx))
                    }
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &Copy, _, cx| owner.update(cx, |this, cx| this.grid_copy(cx))
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &Delete, window, cx| {
                        owner.update(cx, |this, cx| {
                            this.grid_change(window, cx, |table, selection| {
                                for row in selection.anchor.0.min(selection.head.0)
                                    ..=selection.anchor.0.max(selection.head.0)
                                {
                                    for column in selection.anchor.1.min(selection.head.1)
                                        ..=selection.anchor.1.max(selection.head.1)
                                    {
                                        table.rows[row][column].clear();
                                    }
                                }
                            });
                        })
                    }
                })
                .on_mouse_move({
                    let owner = owner.clone();
                    move |event: &MouseMoveEvent, _, cx| {
                        owner.update(cx, |this, cx| {
                            if event.pressed_button == Some(MouseButton::Left)
                                && let Some((start, column, x, width)) = this.grid.resize
                            {
                                let widths = this.grid.widths.entry(start).or_default();
                                widths.resize(widths.len().max(column + 1), px(128.));
                                widths[column] =
                                    (width + event.position.x - x).clamp(px(64.), px(480.));
                                cx.notify();
                            }
                        })
                    }
                })
                .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                    owner.update(cx, |this, _| {
                        this.grid.dragging = false;
                        this.grid.resize = None;
                    })
                });
        }
        let columns = table.alignment.len();
        for (row_index, cells) in table.rows.iter().enumerate() {
            let mut row = div()
                .flex()
                .w_auto()
                .min_w_full()
                .border_b_1()
                .border_color(theme.border)
                .when(row_index == 0, |row| {
                    row.bg(theme.head_bg)
                        .text_color(theme.text)
                        .font_weight(FontWeight::SEMIBOLD)
                });
            if selected.is_some() {
                let handle = if row_index == 0 {
                    div().w(px(25.)).into_any_element()
                } else {
                    self.drag_handle(start, row_index, false, entity)
                        .into_any_element()
                };
                row = row.child(handle);
            }
            for (column, cell) in cells.iter().enumerate() {
                let cell_id = (row_index, column);
                let cell_width = self
                    .grid
                    .widths
                    .get(&start)
                    .and_then(|widths| widths.get(column))
                    .copied()
                    .unwrap_or_else(|| {
                        ((width - px(26.)) / columns.max(1) as f32).clamp(px(110.), px(230.))
                    });
                let selected_cell = selected.is_some_and(|selection| {
                    (selection.anchor.0.min(selection.head.0)
                        ..=selection.anchor.0.max(selection.head.0))
                        .contains(&row_index)
                        && (selection.anchor.1.min(selection.head.1)
                            ..=selection.anchor.1.max(selection.head.1))
                            .contains(&column)
                });
                let mut element = div()
                    .id(("cell", row_index * columns + column))
                    .w(cell_width)
                    .flex_shrink_0()
                    .min_h(px(31.))
                    .border_l_1()
                    .border_color(theme.border)
                    .px(px(13.))
                    .py(px(8.))
                    .when(selected_cell, |el| {
                        el.bg(theme.selected).text_color(theme.text)
                    });
                let owner = entity.clone();
                element = element
                    .on_mouse_down(MouseButton::Left, {
                        let owner = owner.clone();
                        move |event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            owner.update(cx, |this, cx| {
                                let extend = event.modifiers.shift;
                                this.grid_select(start..range.end, cell_id, extend, window, cx);
                                this.grid.dragging = true;
                                if event.click_count == 2 {
                                    this.grid_enter(window, cx);
                                }
                            });
                        }
                    })
                    .on_mouse_move(move |event: &MouseMoveEvent, _, cx| {
                        owner.update(cx, |this, cx| {
                            if event.pressed_button == Some(MouseButton::Left)
                                && this.grid.dragging
                                && let Some(selected) = &mut this.grid.selected
                                && selected.start == start
                                && selected.head != cell_id
                            {
                                selected.head = cell_id;
                                cx.notify();
                            }
                        })
                    });
                if row_index == 0 && selected.is_some() {
                    let owner = entity.clone();
                    element = element.child(
                        div()
                            .flex()
                            .justify_between()
                            .child(self.drag_handle(start, column, true, entity))
                            .child(
                                div()
                                    .id(("width", column))
                                    .cursor(CursorStyle::ResizeLeftRight)
                                    .child("↔")
                                    .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                                        cx.stop_propagation();
                                        owner.update(cx, |this, _| {
                                            this.grid.resize =
                                                Some((start, column, event.position.x, cell_width));
                                        });
                                    }),
                            ),
                    );
                }
                if selected.is_some_and(|selection| selection.head == cell_id)
                    && let Some(field) = &self.grid.edit
                {
                    element = element.child(field.clone());
                } else {
                    let cell = cell.replace("\\|", "|");
                    element = element.child(div().truncate().child(cell));
                }
                row = row.child(element);
            }
            grid = grid.child(row);
        }
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .child(grid)
            .into_any_element()
    }

    fn drag_handle(
        &self,
        start: usize,
        index: usize,
        column: bool,
        entity: &Entity<Self>,
    ) -> Stateful<Div> {
        let owner = entity.clone();
        div()
            .id((if column { "col-drag" } else { "row-drag" }, index))
            .cursor(CursorStyle::OpenHand)
            .px(px(4.))
            .text_color(self.theme.text_3)
            .child("⋮⋮")
            .on_drag(
                GridDrag {
                    table: start,
                    index,
                    column,
                    theme: self.theme,
                },
                |drag, _, _, cx| cx.new(|_| *drag),
            )
            .on_drop(move |drag: &GridDrag, window, cx| {
                if drag.table != start || drag.column != column || drag.index == index {
                    return;
                }
                owner.update(cx, |this, cx| {
                    this.grid_change(window, cx, |table, selection| {
                        if column
                            && drag.index < table.alignment.len()
                            && index < table.alignment.len()
                        {
                            let alignment = table.alignment.remove(drag.index);
                            table.alignment.insert(index, alignment);
                            for row in &mut table.rows {
                                let value = row.remove(drag.index);
                                row.insert(index, value);
                            }
                            selection.head.1 = index;
                        } else if !column
                            && drag.index > 0
                            && index > 0
                            && drag.index < table.rows.len()
                            && index < table.rows.len()
                        {
                            let row = table.rows.remove(drag.index);
                            table.rows.insert(index, row);
                            selection.head.0 = index;
                        }
                        selection.anchor = selection.head;
                    })
                });
            })
    }

    pub fn grid_toolbar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.grid.selected?;
        if self.editor.source {
            return None;
        }
        let theme = self.theme;
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .px(px(10.))
                .py(px(4.))
                .bg(theme.head_bg)
                .border_b_1()
                .border_color(theme.border)
                .text_size(px(12.))
                .text_color(theme.text_2)
                .child(command(
                    theme,
                    "grid-add-row",
                    "＋行",
                    cx,
                    |this, window, cx| {
                        this.grid_change(window, cx, |table, selection| {
                            table.rows.insert(
                                selection.head.0 + 1,
                                vec![String::new(); table.alignment.len()],
                            );
                            selection.head.0 += 1;
                            selection.anchor = selection.head;
                        })
                    },
                ))
                .child(command(
                    theme,
                    "grid-remove-row",
                    "−行",
                    cx,
                    |this, window, cx| {
                        this.grid_change(window, cx, |table, selection| {
                            if selection.head.0 > 0 {
                                table.rows.remove(selection.head.0);
                                selection.head.0 = selection.head.0.min(table.rows.len() - 1);
                                selection.anchor = selection.head;
                            }
                        })
                    },
                ))
                .child(command(
                    theme,
                    "grid-add-column",
                    "＋列",
                    cx,
                    |this, window, cx| {
                        this.grid_change(window, cx, |table, selection| {
                            selection.head.1 += 1;
                            let alignment = table.alignment[selection.head.1 - 1];
                            table.alignment.insert(selection.head.1, alignment);
                            for row in &mut table.rows {
                                row.insert(selection.head.1, String::new());
                            }
                            selection.anchor = selection.head;
                        })
                    },
                ))
                .child(command(
                    theme,
                    "grid-remove-column",
                    "−列",
                    cx,
                    |this, window, cx| {
                        this.grid_change(window, cx, |table, selection| {
                            if table.alignment.len() > 1 {
                                table.alignment.remove(selection.head.1);
                                for row in &mut table.rows {
                                    row.remove(selection.head.1);
                                }
                                selection.head.1 = selection.head.1.min(table.alignment.len() - 1);
                                selection.anchor = selection.head;
                            }
                        })
                    },
                ))
                .child(command(
                    theme,
                    "grid-exit",
                    "退出表格",
                    cx,
                    Self::grid_escape,
                ))
                .into_any_element(),
        )
    }

    fn grid_data(&self) -> Option<(GridSelection, Range<usize>, Table)> {
        let selection = self.grid.selected?;
        let range = selection.start..selection.end;
        if range.end > self.editor.doc.len() {
            return None;
        }
        let table = Table::parse(&self.editor.doc.slice(range.clone()))?;
        Some((selection, range, table))
    }

    fn grid_select(
        &mut self,
        range: Range<usize>,
        cell: Cell,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.grid_commit(window, cx);
        let start = range.start;
        // 提交上一格会改变同一张表的长度，沿用提交后的范围。
        let end = self
            .grid
            .selected
            .filter(|item| item.start == start)
            .map_or(range.end, |item| item.end);
        let anchor = if extend {
            self.grid
                .selected
                .filter(|current| current.start == start)
                .map_or(cell, |current| current.anchor)
        } else {
            cell
        };
        self.grid.selected = Some(GridSelection {
            start,
            end,
            anchor,
            head: cell,
        });
        self.grid
            .focus
            .get_or_insert_with(|| cx.focus_handle())
            .focus(window);
        self.editor.selection = Selection::caret(start);
        cx.notify();
    }

    fn grid_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.grid.edit.is_some() {
            self.grid_commit(window, cx);
            return;
        }
        let Some((selected, _, table)) = self.grid_data() else {
            return;
        };
        let Some(value) = table
            .rows
            .get(selected.head.0)
            .and_then(|row| row.get(selected.head.1))
        else {
            return;
        };
        let theme = self.theme;
        let field = cx.new(|cx| Field::new(value, theme, cx));
        field.read(cx).focus().focus(window);
        self.grid.edit = Some(field);
        cx.notify();
    }

    pub fn grid_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.grid.edit.take().is_some() {
            if let Some(focus) = &self.grid.focus {
                focus.focus(window);
            }
        } else {
            self.grid.selected.take();
            self.editor.focus.focus(window);
        }
        self.grid.resize = None;
        self.grid.dragging = false;
        cx.notify();
    }

    pub fn grid_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.grid.edit.take() else {
            return;
        };
        let value = Table::cell_text(&edit.read(cx).text());
        self.grid_change(window, cx, |table, selection| {
            table.rows[selection.head.0][selection.head.1] = value;
        });
    }

    pub fn grid_leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_commit(window, cx);
        self.clear_grid_selection();
    }

    pub fn clear_grid_selection(&mut self) {
        self.grid.selected = None;
        self.grid.edit = None;
        self.grid.dragging = false;
        self.grid.resize = None;
    }

    fn grid_change(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        update: impl FnOnce(&mut Table, &mut GridSelection),
    ) {
        let Some((mut selected, range, mut table)) = self.grid_data() else {
            return;
        };
        if selected.head.0 >= table.rows.len() || selected.head.1 >= table.alignment.len() {
            return;
        }
        let original = table.clone();
        if let Some(edit) = self.grid.edit.take() {
            table.rows[selected.head.0][selected.head.1] = Table::cell_text(&edit.read(cx).text());
        }
        update(&mut table, &mut selected);
        let source = self.editor.doc.slice(range.clone());
        let newline = if source.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let mut encoded = table.encode(newline);
        if !source.ends_with('\n') {
            encoded.truncate(encoded.len() - newline.len());
        }
        // 重新读取 GFM，只有单元格和对齐数据完整往返才提交。
        if original != table && Table::parse(&encoded).as_ref() == Some(&table) && source != encoded
        {
            self.replace(range, &encoded, cx);
            selected.end = selected.start + encoded.len();
            self.editor.reveal(selected.start);
        }
        self.grid.selected = Some(selected);
        self.editor.selection = Selection::caret(selected.start);
        if let Some(focus) = &self.grid.focus {
            focus.focus(window);
        }
        cx.notify();
    }

    fn grid_tab(&mut self, backward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_commit(window, cx);
        let Some((mut selection, _, table)) = self.grid_data() else {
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
        self.grid.selected = Some(selection);
        self.grid_enter(window, cx);
    }

    fn grid_paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        self.grid_change(window, cx, |table, selection| {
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

    fn grid_copy(&self, cx: &mut Context<Self>) {
        let Some((selection, _, table)) = self.grid_data() else {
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
}
