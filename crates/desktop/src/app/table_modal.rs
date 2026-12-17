//! 插入表格居中行列设置模态框（对标 Typora `#table-insert-dialog`）。

use gpui::{prelude::*, *};

use super::Workspace;
use crate::ui::{Field, Modal, theme::ActiveTheme};

pub struct InsertTableModalState {
    pub open: bool,
    pub cols_field: Entity<Field>,
    pub rows_field: Entity<Field>,
    pub error: Option<String>,
}

impl InsertTableModalState {
    pub fn new(cx: &mut Context<Workspace>) -> Self {
        let cols_field = cx.new(|cx| Field::new("3", cx).placeholder("列数 (1-50)").compact());
        let rows_field = cx.new(|cx| Field::new("4", cx).placeholder("行数 (2-100)").compact());
        Self {
            open: false,
            cols_field,
            rows_field,
            error: None,
        }
    }

    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Workspace>) {
        self.error = None;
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
        self.error = None;
        true
    }

    pub fn parse_dimensions(&self, cx: &App) -> Result<(usize, usize), String> {
        let cols_raw = self.cols_field.read(cx).text();
        let rows_raw = self.rows_field.read(cx).text();
        let cols = cols_raw
            .trim()
            .parse::<usize>()
            .map_err(|_| "请输入有效的列数（1 ~ 50）".to_owned())?;
        let rows = rows_raw
            .trim()
            .parse::<usize>()
            .map_err(|_| "请输入有效的行数（2 ~ 100）".to_owned())?;
        if !(1..=50).contains(&cols) {
            return Err("列数需在 1 ~ 50 之间".to_owned());
        }
        if !(2..=100).contains(&rows) {
            return Err("行数需在 2 ~ 100 之间（含表头行）".to_owned());
        }
        Ok((rows, cols))
    }

    pub fn render(&self, entity: &Entity<Workspace>, cx: &App) -> Option<AnyElement> {
        if !self.open {
            return None;
        }
        let theme = *cx.theme();
        let owner_cancel = entity.clone();
        let owner_confirm = entity.clone();
        let cols_focus = self.cols_field.read(cx).focus().clone();
        let rows_focus = self.rows_field.read(cx).focus().clone();

        let body = div()
            .flex()
            .items_center()
            .gap(px(14.))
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
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(12.5))
                            .text_color(theme.text.secondary)
                            .child("列数"),
                    )
                    .child(div().flex_1().min_w_0().child(self.cols_field.clone())),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(12.5))
                            .text_color(theme.text.secondary)
                            .child("行数"),
                    )
                    .child(div().flex_1().min_w_0().child(self.rows_field.clone())),
            );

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
            .width(380.)
            .description("设置表格列数与行数（含表头行），按 Enter 确认插入。")
            .labels("取消", "确定")
            .child(body)
            .error(self.error.clone().map(Into::into))
            .into_any_element(),
        )
    }
}
