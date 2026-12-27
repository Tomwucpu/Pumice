//! 编辑器键盘动作绑定与表格活跃态拦截转发。

use gpui::{prelude::*, *};

use super::super::EditorView;
use crate::features::table;
use crate::ui::actions::{
    BackTab, Backspace, Bold, ClearFormat, Copy, CopyPlain, Cut, Delete, DeleteWordBackward,
    DeleteWordForward, DemoteHeading, Down, End, Enter, ExitCodeBlock, Finish, Heading1, Heading2,
    Heading3, Heading4, Heading5, Heading6, Home, Indent, InlineCode, InsertCodeFence, InsertLink,
    InsertMathBlock, InsertTable, Italic, Left, OrderedList, Outdent, Paragraph, Paste,
    PromoteHeading, Quote, Redo, Right, SelectAll, SelectDown, SelectEnd, SelectHome, SelectLeft,
    SelectRight, SelectUp, SoftBreak, Start, Strike, Tab, TableDeleteRow, TableMoveColLeft,
    TableMoveColRight, TableMoveRowDown, TableMoveRowUp, Underline, Undo, UnorderedList, Up,
};

impl EditorView {
    pub(super) fn bind_editor_actions(&self, el: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        el.on_action(cx.listener(|this, _: &Left, window, cx| {
            if !this.editor.source
                && this.table.is_active()
                && table::grid_step_horizontal(this, false, false, window, cx)
            {
                return;
            }
            this.navigate("left", false, cx);
        }))
            .on_action(cx.listener(|this, _: &Right, window, cx| {
                if !this.editor.source
                    && this.table.is_active()
                    && table::grid_step_horizontal(this, true, false, window, cx)
                {
                    return;
                }
                this.navigate("right", false, cx);
            }))
            .on_action(cx.listener(|this, _: &Up, window, cx| {
                if !this.editor.source
                    && this.table.is_active()
                    && table::grid_step_vertical(this, -1, false, window, cx)
                {
                    return;
                }
                this.navigate("up", false, cx);
            }))
            .on_action(cx.listener(|this, _: &Down, window, cx| {
                if !this.editor.source
                    && this.table.is_active()
                    && table::grid_step_vertical(this, 1, false, window, cx)
                {
                    return;
                }
                this.navigate("down", false, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectLeft, window, cx| {
                if !this.editor.source
                    && this.table.is_active()
                    && table::grid_step_horizontal(this, false, true, window, cx)
                {
                    return;
                }
                this.navigate("left", true, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectRight, window, cx| {
                if !this.editor.source
                    && this.table.is_active()
                    && table::grid_step_horizontal(this, true, true, window, cx)
                {
                    return;
                }
                this.navigate("right", true, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectUp, window, cx| {
                if !this.editor.source
                    && this.table.is_active()
                    && table::grid_step_vertical(this, -1, true, window, cx)
                {
                    return;
                }
                this.navigate("up", true, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectDown, window, cx| {
                if !this.editor.source
                    && this.table.is_active()
                    && table::grid_step_vertical(this, 1, true, window, cx)
                {
                    return;
                }
                this.navigate("down", true, cx);
            }))
            .on_action(cx.listener(|this, _: &Home, _, cx| this.navigate("home", false, cx)))
            .on_action(cx.listener(|this, _: &End, _, cx| this.navigate("end", false, cx)))
            .on_action(cx.listener(|this, _: &SelectHome, _, cx| this.navigate("home", true, cx)))
            .on_action(cx.listener(|this, _: &SelectEnd, _, cx| this.navigate("end", true, cx)))
            .on_action(cx.listener(|this, _: &Start, _, cx| this.navigate("start", false, cx)))
            .on_action(cx.listener(|this, _: &Finish, _, cx| this.navigate("finish", false, cx)))
            .on_action(cx.listener(|this, _: &Backspace, _, cx| {
                this.erase(false, cx);
            }))
            .on_action(cx.listener(|this, _: &Delete, _, cx| {
                this.erase(true, cx);
            }))
            .on_action(cx.listener(|this, _: &DeleteWordBackward, _, cx| {
                this.erase_word(false, cx);
            }))
            .on_action(cx.listener(|this, _: &DeleteWordForward, _, cx| {
                this.erase_word(true, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.select_all_smart(cx)))
            .on_action(cx.listener(|this, _: &Enter, window, cx| {
                if !this.editor.source && this.table.is_active() {
                    table::grid_enter_down(this, window, cx);
                    return;
                }
                this.handle_enter(cx);
            }))
            .on_action(cx.listener(|this, _: &SoftBreak, _, cx| {
                if !this.editor.source && table::grid_insert_line_break(this, cx) {
                    return;
                }
                this.handle_soft_break(cx);
            }))
            .on_action(cx.listener(|this, _: &ExitCodeBlock, window, cx| {
                if !this.editor.source && this.table.selected.is_some() {
                    table::grid_insert_row_below(this, window, cx);
                } else {
                    this.exit_code_block(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TableDeleteRow, window, cx| {
                if !this.editor.source && this.table.selected.is_some() {
                    table::grid_remove_row_shortcut(this, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TableMoveRowUp, window, cx| {
                if !this.editor.source && this.table.selected.is_some() {
                    table::grid_move_row_up(this, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TableMoveRowDown, window, cx| {
                if !this.editor.source && this.table.selected.is_some() {
                    table::grid_move_row_down(this, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TableMoveColLeft, window, cx| {
                if !this.editor.source && this.table.selected.is_some() {
                    table::grid_move_column_left(this, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TableMoveColRight, window, cx| {
                if !this.editor.source && this.table.selected.is_some() {
                    table::grid_move_column_right(this, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Tab, window, cx| {
                if !this.editor.source && this.table.is_active() {
                    table::grid_tab(this, false, window, cx);
                    return;
                }
                this.indent_list(false, cx);
            }))
            .on_action(cx.listener(|this, _: &BackTab, window, cx| {
                if !this.editor.source && this.table.is_active() {
                    table::grid_tab(this, true, window, cx);
                    return;
                }
                if !this.indent_code_block(true, cx) && !this.navigate_def_field(true, cx) {
                    this.indent_list(true, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Indent, window, cx| {
                this.handle_indent_command(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Outdent, window, cx| {
                this.handle_indent_command(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Bold, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Bold, cx)
            }))
            .on_action(cx.listener(|this, _: &Italic, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Italic, cx)
            }))
            .on_action(cx.listener(|this, _: &Underline, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Underline, cx)
            }))
            .on_action(cx.listener(|this, _: &InlineCode, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Code, cx)
            }))
            .on_action(cx.listener(|this, _: &Strike, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Strike, cx)
            }))
            .on_action(cx.listener(|this, _: &InsertLink, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Link, cx)
            }))
            .on_action(cx.listener(|this, _: &ClearFormat, _, cx| {
                this.apply_format(pumice_core::FormatCmd::ClearFormat, cx)
            }))
            .on_action(cx.listener(|this, _: &Paragraph, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Paragraph, cx)
            }))
            .on_action(cx.listener(|this, _: &PromoteHeading, _, cx| {
                this.apply_format(pumice_core::FormatCmd::PromoteHeading, cx)
            }))
            .on_action(cx.listener(|this, _: &DemoteHeading, _, cx| {
                this.apply_format(pumice_core::FormatCmd::DemoteHeading, cx)
            }))
            .on_action(cx.listener(|this, _: &Quote, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Quote, cx)
            }))
            .on_action(cx.listener(|this, _: &OrderedList, _, cx| {
                this.apply_format(pumice_core::FormatCmd::OrderedList, cx)
            }))
            .on_action(cx.listener(|this, _: &UnorderedList, _, cx| {
                this.apply_format(pumice_core::FormatCmd::UnorderedList, cx)
            }))
            .on_action(cx.listener(|this, _: &InsertTable, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Table, cx)
            }))
            .on_action(cx.listener(|this, _: &Heading1, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(1), cx)
            }))
            .on_action(cx.listener(|this, _: &Heading2, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(2), cx)
            }))
            .on_action(cx.listener(|this, _: &Heading3, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(3), cx)
            }))
            .on_action(cx.listener(|this, _: &Heading4, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(4), cx)
            }))
            .on_action(cx.listener(|this, _: &Heading5, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(5), cx)
            }))
            .on_action(cx.listener(|this, _: &Heading6, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(6), cx)
            }))
            .on_action(cx.listener(|this, _: &CopyPlain, window, cx| {
                if !this.editor.selection.range().is_empty() {
                    this.copy_plain_cmd(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &InsertMathBlock, _, cx| this.insert_math_block(None, cx)))
            .on_action(cx.listener(|this, _: &InsertCodeFence, window, cx| {
                this.insert_code_block(window, cx)
            }))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.clipboard_copy(false, cx)))
            .on_action(cx.listener(|this, _: &Cut, _, cx| this.clipboard_copy(true, cx)))
            .on_action(cx.listener(|this, _: &Paste, window, cx| {
                this.paste_from_toolbar(false, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &Undo, window, cx| this.edit_history(false, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Redo, window, cx| this.edit_history(true, window, cx)),
            )
    }
}
