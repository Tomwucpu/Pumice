//! 编辑器右键上下文菜单命令、图片路径替换与公式/图表异步导出。

use std::ops::Range;

use gpui::*;
use pumice_core::{Markdown, Selection};

use super::super::{
    EditorEvent, EditorView,
    state::{SYNC_PARSE_LIMIT, code_block_body_lines, code_line_protected_prefix_len},
};
use crate::features::table;

impl EditorView {
    /// 将文档中匹配到的图片 URL/路径替换为目标引用（单次 `replace_with`，保留选区与撤销栈）。
    pub fn replace_picture_targets(
        &mut self,
        replacements: &[(String, String)],
        cx: &mut Context<Self>,
    ) -> bool {
        if replacements.is_empty() {
            return false;
        }
        let doc = self.editor.doc.snapshot().to_string();
        let pictures = pumice_core::Markdown::parse(&doc).pictures;
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        for pic in &pictures {
            let Some((_, pending_target)) =
                replacements.iter().find(|(orig, _)| orig == &pic.target)
            else {
                continue;
            };
            let current = &doc[pic.range.clone()];
            if let Some(updated) = pumice_core::replace_image_src(current, pending_target) {
                edits.push((pic.range.clone(), updated));
            } else {
                let alt = pic.alt.replace('\\', "\\\\").replace(']', "\\]");
                let formatted = pumice_storage::format_image_markdown_destination(pending_target);
                edits.push((pic.range.clone(), format!("![{alt}]({formatted})")));
            }
        }
        if edits.is_empty() {
            return false;
        }
        edits.sort_by_key(|(range, _)| range.start);
        let span_start = edits[0].0.start;
        let span_end = edits.iter().map(|(r, _)| r.end).max().unwrap_or(span_start);
        let mut patched = doc[span_start..span_end].to_owned();
        for (range, text) in edits.iter().rev() {
            let rel_start = range.start - span_start;
            let rel_end = range.end - span_start;
            patched.replace_range(rel_start..rel_end, text);
        }
        let sel = self.editor.selection;
        let adjust = |pos: usize| -> usize {
            let mut delta: isize = 0;
            for (range, text) in &edits {
                if range.end <= pos {
                    delta += text.len() as isize - range.len() as isize;
                } else if range.start < pos {
                    return (range.start as isize + delta + text.len() as isize).max(0) as usize;
                } else {
                    break;
                }
            }
            (pos as isize + delta).max(0) as usize
        };
        let next_sel = Selection {
            anchor: adjust(sel.anchor),
            head: adjust(sel.head),
        };
        self.replace_with(
            span_start..span_end,
            &patched,
            None,
            Some(next_sel),
            false,
            false,
            cx,
        );
        true
    }

    /// 右键菜单：剪切（遵循选区与 `line_wise_copy_cut`）。
    pub fn cut_selection_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        self.clipboard_copy(true, cx);
        self.editor.focus.focus(window);
    }

    /// 右键菜单：粘贴 / 粘贴为纯文本。
    pub fn paste_cmd(&mut self, plain: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.paste_from_toolbar(plain, window, cx);
    }

    /// 右键菜单：删除所选范围（或在折叠原始块上删除整块）。
    pub fn delete_selection_cmd(
        &mut self,
        raw_block: Option<super::super::context::ContextRawBlockKind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        let range = self.editor.selection.range();
        if !range.is_empty() {
            if let Some(span) = self.active_cell_span_containing(&range) {
                let clamped = range.start.clamp(span.start, span.end)
                    ..range.end.clamp(span.start, span.end);
                if !clamped.is_empty() {
                    self.replace_cell_span(
                        clamped.clone(),
                        "",
                        Selection::caret(clamped.start),
                        cx,
                    );
                }
            } else if let Some(table_range) = self.single_table_for_range(&range) {
                self.replace_selection_in_single_table(table_range, range, "", cx);
            } else if !self.try_apply_selection_erase(self.editor.selection, "", cx) {
                self.replace_with_selection(range.clone(), "", Selection::caret(range.start), cx);
                if !self.editor.source {
                    table::sync_table_after_selection_change(self);
                }
            }
            self.editor.focus.focus(window);
            return;
        }
        if let Some(raw) = raw_block {
            let start = match raw {
                super::super::context::ContextRawBlockKind::Math(s)
                | super::super::context::ContextRawBlockKind::Diagram(s)
                | super::super::context::ContextRawBlockKind::Html(s) => s,
            };
            self.delete_block_at_cmd(start..start, window, cx);
        }
    }

    /// 右键菜单：复制为 Markdown / HTML 代码 / 纯文本。
    pub fn copy_as_mode_cmd(
        &mut self,
        mode: table::TableCopyMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.copy_with_mode(mode, window, cx);
    }

    /// 右键菜单：复制内容并简化格式（同事务写入 Windows `CF_HTML` + 纯文本）。
    pub fn copy_without_theme_styling_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sel_range = self.editor.selection.range();
        if let Some(table_range) = self.single_table_for_range(&sel_range) {
            let source = self.editor.doc.slice(table_range.clone());
            if let Some(copied) = pumice_core::Table::extract_selection_clipboard(
                &source,
                table_range.start,
                sel_range.clone(),
                self.markdown_options,
            ) {
                if crate::ui::clipboard::write_html_and_plain(&copied.html, &copied.plain).is_ok() {
                    cx.emit(EditorEvent::Notice("已复制简化格式内容".into()));
                } else {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied.plain));
                    cx.emit(EditorEvent::Notice("已复制纯文本".into()));
                }
                self.editor.focus.focus(window);
                return;
            }
        }
        let text = self.editor.doc.snapshot().to_string();
        let owned_md;
        let md = if self.editor.parsed_generation == self.editor.generation
            && self.editor.parsed_revision == self.editor.doc.revision()
        {
            &self.editor.parsed
        } else if text.len() <= SYNC_PARSE_LIMIT {
            owned_md = Markdown::parse_with(&text, self.markdown_options);
            &owned_md
        } else {
            &self.editor.parsed
        };
        let sel_range = self.editor.selection.range();
        let (range, is_rule) = if !sel_range.is_empty() {
            (sel_range, false)
        } else if let Some(found) = self.fallback_block_copy_range(&text, md, true) {
            found
        } else {
            self.editor.focus.focus(window);
            return;
        };
        let (html, plain) = if is_rule {
            ("<hr />".to_owned(), "---".to_owned())
        } else {
            let html = pumice_core::slice_to_semantic_html(&text, range.clone(), self.markdown_options);
            let plain = pumice_core::plain_text_slice(&text, md, range)
                .trim_end_matches(['\r', '\n'])
                .to_owned();
            (html, plain)
        };
        if crate::ui::clipboard::write_html_and_plain(&html, &plain).is_ok() {
            cx.emit(EditorEvent::Notice("已复制简化格式内容".into()));
        } else {
            cx.write_to_clipboard(ClipboardItem::new_string(plain));
            cx.emit(EditorEvent::Notice("已复制纯文本".into()));
        }
        self.editor.focus.focus(window);
    }

    /// 右键菜单：复制代码块内容。
    pub fn copy_code_block_content_cmd(
        &mut self,
        content_range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let end = content_range.end.min(self.editor.doc.len());
        let start = content_range.start.min(end);
        let code = if !self.editor.source
            && let Some(md) = self.editor.analysis()
        {
            let full = self.editor.doc.snapshot().to_string();
            pumice_core::strip_container_prefixes_in_range(&full, md, start..end)
        } else {
            self.editor.doc.slice(start..end)
        };
        cx.write_to_clipboard(ClipboardItem::new_string(code));
        cx.emit(EditorEvent::Notice("已复制代码块内容".into()));
        self.editor.focus.focus(window);
    }

    /// 右键菜单：为选中内容 / 整个代码块调整缩进。
    pub fn auto_indent_code_block_cmd(
        &mut self,
        block_start: usize,
        selected_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly || self.editor.source {
            return;
        }
        let Some(syntax) = self.editor.analysis() else {
            return;
        };
        let Some(block) = syntax.code_block_at(block_start).cloned() else {
            return;
        };
        let doc = &self.editor.doc;
        let (first_body, last_body) = code_block_body_lines(doc, &block);
        if first_body > last_body {
            return;
        }
        let (start_line, end_line) = if selected_only {
            let sel = self.editor.selection.range();
            if sel.is_empty() {
                return;
            }
            let s = doc.line_at(sel.start).clamp(first_body, last_body);
            let mut e = doc.line_at(sel.end).clamp(first_body, last_body);
            if e > s && sel.end == doc.line_start(e) {
                e -= 1;
            }
            (s, e)
        } else {
            (first_body, last_body)
        };
        let code_indent = self.markdown_settings.effective_code_indent_size();
        let mut prefixes: Vec<String> = Vec::with_capacity(last_body - first_body + 1);
        let mut bodies: Vec<String> = Vec::with_capacity(last_body - first_body + 1);
        for line_idx in first_body..=last_body {
            let raw = doc.slice(doc.line_start(line_idx)..doc.line_end(line_idx));
            let pre_len =
                code_line_protected_prefix_len(doc, syntax, &block, line_idx).min(raw.len());
            prefixes.push(raw[..pre_len].to_owned());
            bodies.push(raw[pre_len..].to_owned());
        }
        let body_refs: Vec<&str> = bodies.iter().map(String::as_str).collect();
        let rel_start = start_line - first_body;
        let rel_end = end_line - first_body;
        let reindented = pumice_core::auto_indent_code_block(
            &body_refs,
            rel_start..=rel_end,
            code_indent,
        );
        let nl = self.newline();
        let edit_start = doc.line_start(start_line);
        let edit_end = doc.line_end(end_line);
        let replaced = reindented
            .iter()
            .enumerate()
            .map(|(i, line)| format!("{}{line}", prefixes[rel_start + i]))
            .collect::<Vec<_>>()
            .join(nl);
        if replaced != doc.slice(edit_start..edit_end) {
            let next_sel = if selected_only {
                Selection {
                    anchor: edit_start,
                    head: edit_start + replaced.len(),
                }
            } else {
                Selection::caret(edit_start)
            };
            self.replace_with_selection(edit_start..edit_end, &replaced, next_sel, cx);
        }
        self.editor.focus.focus(window);
    }

    /// 右键菜单：缩放图片（25%~200%，100% 清除 HTML zoom）。
    pub fn zoom_image_cmd(
        &mut self,
        range: Range<usize>,
        percent: u16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly || range.end > self.editor.doc.len() {
            return;
        }
        let raw = self.editor.doc.slice(range.clone());
        if let Some(updated) = pumice_core::apply_image_zoom(&raw, percent)
            && updated != raw
        {
            self.replace_with_selection(
                range.clone(),
                &updated,
                Selection::caret(range.start + updated.len()),
                cx,
            );
            self.picture.select_explicitly(range.start);
        }
        self.editor.focus.focus(window);
    }

    /// 右键菜单：在 Markdown 与 HTML `<img>` 语法间无损切换。
    pub fn switch_image_syntax_cmd(
        &mut self,
        range: Range<usize>,
        to_html: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly || range.end > self.editor.doc.len() {
            return;
        }
        let raw = self.editor.doc.slice(range.clone());
        if let Some(updated) = pumice_core::switch_image_syntax(&raw, to_html)
            && updated != raw
        {
            self.replace_with_selection(
                range.clone(),
                &updated,
                Selection::caret(range.start + updated.len()),
                cx,
            );
            self.picture.select_explicitly(range.start);
        }
        self.editor.focus.focus(window);
    }

    /// 右键菜单：替换单张图片源码中的目标地址，保留 alt/title/style。
    pub fn replace_single_image_src(
        &mut self,
        range: Range<usize>,
        new_src: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly || range.end > self.editor.doc.len() {
            return;
        }
        let raw = self.editor.doc.slice(range.clone());
        if let Some(updated) = pumice_core::replace_image_src(&raw, new_src)
            && updated != raw
        {
            self.replace_with_selection(
                range.clone(),
                &updated,
                Selection::caret(range.start + updated.len()),
                cx,
            );
            self.picture.select_explicitly(range.start);
        }
        self.editor.focus.focus(window);
    }

    pub fn viewport_contains(&self, pos: Point<Pixels>) -> bool {
        self.editor.list.viewport_bounds().contains(&pos)
    }

    pub fn is_source_mode(&self) -> bool {
        self.editor.source
    }

    /// 命中外部文件拖放的释放目标（Live 模式下优先命中已有图片预览或源码区间，闭合 `)` 末尾除外）。
    pub fn resolve_drop_target(&self, pos: Point<Pixels>) -> Option<super::super::DropTarget> {
        if !self.viewport_contains(pos) {
            return None;
        }
        if !self.editor.source {
            let preview_start = {
                let previews = self.picture.preview_bounds.borrow();
                previews
                    .iter()
                    .find_map(|(&start, bounds)| bounds.frame.contains(&pos).then_some(start))
            };
            if let Some(start) = preview_start
                && let Some(syntax) = self.editor.view_syntax()
                && let Some(pic) = super::super::reveal::picture_by_start(syntax, start)
            {
                return Some(super::super::DropTarget::Picture(pic.range.clone()));
            }
        }
        let offset = self.hit_document_offset(pos, self.editor.selection.anchor, true)?;
        let clamped = self
            .editor
            .doc
            .floor_boundary(offset.min(self.editor.doc.len()));
        if !self.editor.source
            && let Some(syntax) = self.editor.view_syntax()
            && let Some(pic) = syntax
                .pictures
                .iter()
                .find(|p| p.range.start <= clamped && clamped < p.range.end)
        {
            return Some(super::super::DropTarget::Picture(pic.range.clone()));
        }
        Some(super::super::DropTarget::Offset(clamped))
    }

    /// 更新或清除外部拖放悬停时的光标/目标图片高亮（仅在状态变化时触发重绘）。
    pub fn update_drop_indicator(
        &mut self,
        pos: Option<Point<Pixels>>,
        cx: &mut Context<Self>,
    ) {
        let (next_caret, next_pic) = match pos {
            Some(p) if !self.readonly && !self.editor.source => match self.resolve_drop_target(p) {
                Some(super::super::DropTarget::Picture(range)) => (None, Some(range.start)),
                Some(super::super::DropTarget::Offset(off)) => (Some(off), None),
                None => (None, None),
            },
            _ => (None, None),
        };
        if self.picture.drop_caret != next_caret || self.picture.drop_picture != next_pic {
            self.picture.drop_caret = next_caret;
            self.picture.drop_picture = next_pic;
            cx.notify();
        }
    }

    /// 切换指定图片目标的后台异步复制遮罩计数（对齐 Typora `.md-on-moving`）。
    pub fn set_picture_moving(
        &mut self,
        target: &str,
        moving: bool,
        cx: &mut Context<Self>,
    ) {
        let changed = {
            let mut map = self.picture.moving.borrow_mut();
            if moving {
                *map.entry(target.to_owned()).or_insert(0) += 1;
                true
            } else if let Some(count) = map.get_mut(target) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    map.remove(target);
                }
                true
            } else {
                false
            }
        };
        if changed {
            cx.notify();
        }
    }

    /// 拖放命中已有图片时替换其 `src` 并选中 `alt`（对齐 Typora 1.14.18），返回替换后的图片结束偏移。
    pub fn replace_picture_and_select_alt(
        &mut self,
        range: Range<usize>,
        new_src: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        if self.readonly || range.end > self.editor.doc.len() {
            return None;
        }
        let raw = self.editor.doc.slice(range.clone());
        let updated = pumice_core::replace_image_src(&raw, new_src)?;
        let alt_rel = pumice_core::Markdown::parse(&updated)
            .pictures
            .first()
            .and_then(|pic| pic.alt_range(&updated))
            .unwrap_or(0..0);
        let alt_sel = Selection {
            anchor: range.start + alt_rel.start,
            head: range.start + alt_rel.end,
        };
        self.replace_with_selection(range.clone(), &updated, alt_sel, cx);
        self.picture.dismissed = None;
        self.picture.select_explicitly(range.start);
        self.editor.focus.focus(window);
        Some(range.start + updated.len())
    }

    /// 在指定偏移（或当前选区）插入外部拖入的图片文本，并保持图片折叠态预览（对齐 Typora `removeClass("md-expand")`）。
    pub fn insert_images_collapsed(
        &mut self,
        offset: Option<usize>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly || text.is_empty() {
            return;
        }
        let range = match offset {
            Some(off) => {
                let clamped = self
                    .editor
                    .doc
                    .floor_boundary(off.min(self.editor.doc.len()));
                clamped..clamped
            }
            None => self.editor.selection.range(),
        };
        let prefixed_owned;
        let payload = if !self.editor.source
            && !self.editor.is_large_plain_mode()
            && text.contains(['\n', '\r'])
            && let Some(md) = self.editor.analysis()
        {
            let full = self.editor.doc.snapshot().to_string();
            prefixed_owned = pumice_core::prefix_multiline_for_container(
                &full,
                md,
                range.start,
                text,
                &self.effective_edit_options(),
            );
            prefixed_owned.as_str()
        } else {
            text
        };
        let end = range.start + payload.len();
        self.picture.selected = None;
        self.picture.dismissed = None;
        self.replace_with_selection(range, payload, Selection::caret(end), cx);
        self.editor.focus.focus(window);
    }

    pub fn insert_after_replaced_picture(
        &mut self,
        after: usize,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        if self.readonly || text.is_empty() || after > self.editor.doc.len() {
            return;
        }
        let keep_sel = self.editor.selection;
        let clamped = self.editor.doc.floor_boundary(after);
        let prefixed_owned;
        let payload = if !self.editor.source
            && !self.editor.is_large_plain_mode()
            && text.contains(['\n', '\r'])
            && let Some(md) = self.editor.analysis()
        {
            let full = self.editor.doc.snapshot().to_string();
            prefixed_owned = pumice_core::prefix_multiline_for_container(
                &full,
                md,
                clamped,
                text,
                &self.effective_edit_options(),
            );
            prefixed_owned.as_str()
        } else {
            text
        };
        self.replace_with(clamped..clamped, payload, None, Some(keep_sel), false, false, cx);
    }

    /// 右键菜单：删除文档中的图片引用语法。
    pub fn delete_image_syntax_cmd(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly || range.end > self.editor.doc.len() {
            return;
        }
        self.picture.selected = None;
        self.replace_with_selection(range.clone(), "", Selection::caret(range.start), cx);
        self.editor.focus.focus(window);
    }

    /// 右键菜单：进入公式块 / 图表块 / HTML 块的源码编辑态。
    pub fn enter_raw_block_edit_cmd(
        &mut self,
        kind: super::super::context::ContextRawBlockKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        match kind {
            super::super::context::ContextRawBlockKind::Math(start) => self.open_math(start, window, cx),
            super::super::context::ContextRawBlockKind::Diagram(start) => {
                self.open_diagram(start, window, cx)
            }
            super::super::context::ContextRawBlockKind::Html(start) => self.open_html(start, window, cx),
        }
    }

    /// 右键菜单：打开命中的超链接（支持 `#锚点` 跳转与外部 URL）。
    pub fn open_context_link_cmd(
        &mut self,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(fragment) = trimmed.strip_prefix('#') {
            if let Some(position) = self.editor.parsed.heading_anchor(fragment) {
                self.jump_top(position, window, cx);
            }
        } else {
            cx.open_url(trimmed);
        }
        self.editor.focus.focus(window);
    }

    /// 右键菜单：删除指定范围所在的顶层块。
    pub fn delete_block_at_cmd(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        if !self.editor.source && self.table.selected.is_some() {
            table::grid_delete_table(self, range, window, cx);
            return;
        }
        let at = range.start.min(self.editor.doc.len());
        self.editor.selection = Selection::caret(at);
        self.apply_toolbar_format(pumice_core::FormatCmd::DeleteBlock, window, cx);
    }

    /// 右键菜单：表格动作统一调度入口。
    pub fn run_table_context_action(
        &mut self,
        table_range: Range<usize>,
        cell: table::Cell,
        action: TableContextAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if action == TableContextAction::CopyTable {
            if table::grid_copy_table(self, Some(table_range), self.markdown_options, cx) {
                cx.emit(EditorEvent::Notice("已复制表格".into()));
            }
            self.editor.focus.focus(window);
            return;
        }
        if self.readonly {
            return;
        }
        // 确保目标表格和单元格处于激活态。
        if self
            .table
            .selected
            .is_none_or(|s| s.start != table_range.start)
        {
            self.table.selected = Some(crate::features::table::TableState::selection_for(
                table_range.clone(),
                cell,
            ));
            let _ = table::actions::sync_active_span(self);
        }
        match action {
            TableContextAction::InsertRowAbove => table::grid_insert_row_above(self, window, cx),
            TableContextAction::InsertRowBelow => table::grid_insert_row_below(self, window, cx),
            TableContextAction::InsertColBefore => {
                table::grid_insert_column_before(self, window, cx)
            }
            TableContextAction::InsertColAfter => table::grid_insert_column_after(self, window, cx),
            TableContextAction::MoveRowUp => table::grid_move_row_up(self, window, cx),
            TableContextAction::MoveRowDown => table::grid_move_row_down(self, window, cx),
            TableContextAction::MoveColLeft => table::grid_move_column_left(self, window, cx),
            TableContextAction::MoveColRight => table::grid_move_column_right(self, window, cx),
            TableContextAction::DeleteRow => table::grid_remove_row_shortcut(self, window, cx),
            TableContextAction::DeleteCol => table::grid_remove_column(self, window, cx),
            TableContextAction::CopyTable => {}
            TableContextAction::ReformatTable => {
                if table::grid_reformat_table(self, window, cx) {
                    cx.emit(EditorEvent::Notice("已格式化表格源码".into()));
                }
            }
            TableContextAction::DeleteTable => {
                table::grid_delete_table(self, table_range, window, cx)
            }
        }
    }

    /// 构造指定公式的完整 MathJax 渲染键（包含文档前置宏、自动编号与已知 `\label`）。
    pub(in super::super) fn build_math_export_key(
        &self,
        ctx_math: &super::super::context::ContextMath,
    ) -> super::super::math_render::Key {
        let text = self.editor.doc.snapshot().to_string();
        let md = &self.editor.parsed;
        let opts = self.markdown_options;
        let tags_mode = super::super::math_render::MathTagsMode::from(opts.auto_numbering);
        let eq_seed = if ctx_math.kind == pumice_core::MathKind::Display {
            md.math_index.eq_seed_for(ctx_math.range.start)
        } else {
            0
        };
        let preamble = md
            .math_index
            .preamble_before(&text, ctx_math.range.start)
            .map(std::sync::Arc::<str>::from);
        let known_labels = {
            let list = md.math_index.known_labels();
            (!list.is_empty()).then(|| std::sync::Arc::<[(String, String)]>::from(list))
        };
        super::super::math_render::Key::with_context(
            ctx_math.tex.clone(),
            ctx_math.kind,
            160,
            false,
            tags_mode,
            opts.allow_physics_conflict,
            eq_seed,
            preamble,
            known_labels,
        )
    }

    /// 优先取缓存的公式导出 SVG，若未命中则在后台线程同步渲染（返回带浅色墨色的独立 SVG）。
    pub(in super::super) fn resolve_math_export_svg_task(
        &self,
        ctx_math: &super::super::context::ContextMath,
    ) -> (Option<String>, super::super::math_render::Key) {
        let key = self.build_math_export_key(ctx_math);
        let cached = self.math.renderer.cached_export_svg(&key);
        (cached, key)
    }

    /// 右键菜单：公式「复制到 MS Word」/「复制为 MathML」。
    pub fn copy_math_as_mathml_cmd(
        &mut self,
        ctx_math: super::super::context::ContextMath,
        for_word: bool,
        cx: &mut Context<Self>,
    ) {
        let key = self.build_math_export_key(&ctx_math);
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { super::super::math_render::MathRenderer::render_mathml_blocking(key) })
                .await;
            _ = weak.update(cx, |_, cx| match res {
                Ok(mml) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(mml));
                    let msg = if for_word {
                        "已复制公式（可直接粘贴到 MS Word）"
                    } else {
                        "已复制为 MathML"
                    };
                    cx.emit(EditorEvent::Notice(msg.into()));
                }
                Err(err) => {
                    cx.emit(EditorEvent::Notice(format!("导出 MathML 失败：{err}")));
                }
            });
        })
        .detach();
    }

    /// 右键菜单：公式「复制为图片」（导出高分 PNG + CF_DIB）。
    pub fn copy_math_as_image_cmd(
        &mut self,
        ctx_math: super::super::context::ContextMath,
        cx: &mut Context<Self>,
    ) {
        let (cached, key) = self.resolve_math_export_svg_task(&ctx_math);
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let svg = match cached {
                        Some(s) => s,
                        None => super::super::math_render::MathRenderer::render_export_svgs_blocking(
                            vec![key],
                        )
                        .into_iter()
                        .next()
                        .flatten()
                        .ok_or_else(|| "公式渲染为 SVG 失败".to_owned())?,
                    };
                    let styled = svg.replace("currentColor", "#1f2328");
                    let (w, h, rgba, png) =
                        crate::ui::clipboard::rasterize_svg_to_rgba_and_png(&styled, 3.0)
                            .map_err(|e| e.to_string())?;
                    crate::ui::clipboard::write_image_rgba_and_png(w, h, &rgba, &png)
                        .map_err(|e| e.to_string())
                })
                .await;
            _ = weak.update(cx, |_, cx| match res {
                Ok(()) => cx.emit(EditorEvent::Notice("已复制公式为图片".into())),
                Err(err) => cx.emit(EditorEvent::Notice(format!("复制公式图片失败：{err}"))),
            });
        })
        .detach();
    }

    /// 右键菜单：图表「复制为 HTML 代码」（SVG HTML）。
    pub fn copy_diagram_as_html_cmd(
        &mut self,
        source: String,
        dark: bool,
        cx: &mut Context<Self>,
    ) {
        let theme = self.markdown_settings.mermaid_theme;
        let key = super::super::diagram_render::DiagramKey {
            source: source.clone(),
            dark,
            theme,
        };
        let cached = self.diagram.renderer.cached_svg(&key);
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    match cached {
                        Some(svg) => Ok(svg),
                        None => super::super::diagram_render::DiagramRenderer::render_export_svg_blocking(
                            source, dark, theme,
                        ),
                    }
                })
                .await;
            _ = weak.update(cx, |_, cx| match res {
                Ok(svg) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(svg));
                    cx.emit(EditorEvent::Notice("已复制图表 SVG HTML".into()));
                }
                Err(err) => cx.emit(EditorEvent::Notice(format!("导出图表失败：{err}"))),
            });
        })
        .detach();
    }

    /// 右键菜单：图表「复制为图片」（PNG + CF_DIB）。
    pub fn copy_diagram_as_image_cmd(
        &mut self,
        source: String,
        dark: bool,
        cx: &mut Context<Self>,
    ) {
        let theme = self.markdown_settings.mermaid_theme;
        let key = super::super::diagram_render::DiagramKey {
            source: source.clone(),
            dark,
            theme,
        };
        let cached = self.diagram.renderer.cached_svg(&key);
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let svg = match cached {
                        Some(svg) => svg,
                        None => super::super::diagram_render::DiagramRenderer::render_export_svg_blocking(
                            source, dark, theme,
                        )?,
                    };
                    let (w, h, rgba, png) =
                        crate::ui::clipboard::rasterize_svg_to_rgba_and_png(&svg, 2.0)
                            .map_err(|e| e.to_string())?;
                    crate::ui::clipboard::write_image_rgba_and_png(w, h, &rgba, &png)
                        .map_err(|e| e.to_string())
                })
                .await;
            _ = weak.update(cx, |_, cx| match res {
                Ok(()) => cx.emit(EditorEvent::Notice("已复制图表为图片".into())),
                Err(err) => cx.emit(EditorEvent::Notice(format!("复制图表图片失败：{err}"))),
            });
        })
        .detach();
    }

    /// 导出公式为 PNG 或 SVG 字节（供 Workspace「将公式另存为…」使用）。
    pub fn export_math_bytes(
        &self,
        ctx_math: &super::super::context::ContextMath,
        as_svg: bool,
        cx: &App,
    ) -> Task<Result<Vec<u8>, String>> {
        let (cached, key) = self.resolve_math_export_svg_task(ctx_math);
        cx.background_executor().spawn(async move {
            let svg = match cached {
                Some(s) => s,
                None => super::super::math_render::MathRenderer::render_export_svgs_blocking(vec![key])
                    .into_iter()
                    .next()
                    .flatten()
                    .ok_or_else(|| "公式渲染为 SVG 失败".to_owned())?,
            };
            let styled = svg.replace("currentColor", "#1f2328");
            if as_svg {
                Ok(styled.into_bytes())
            } else {
                let (_, _, _, png) =
                    crate::ui::clipboard::rasterize_svg_to_rgba_and_png(&styled, 3.0)
                        .map_err(|e| e.to_string())?;
                Ok(png)
            }
        })
    }

    /// 导出图表为 PNG 或 SVG 字节（供 Workspace「将图表另存为…」使用）。
    pub fn export_diagram_bytes(
        &self,
        source: String,
        dark: bool,
        as_svg: bool,
        cx: &App,
    ) -> Task<Result<Vec<u8>, String>> {
        let theme = self.markdown_settings.mermaid_theme;
        let key = super::super::diagram_render::DiagramKey {
            source: source.clone(),
            dark,
            theme,
        };
        let cached = self.diagram.renderer.cached_svg(&key);
        cx.background_executor().spawn(async move {
            let svg = match cached {
                Some(svg) => svg,
                None => super::super::diagram_render::DiagramRenderer::render_export_svg_blocking(
                    source, dark, theme,
                )?,
            };
            if as_svg {
                Ok(svg.into_bytes())
            } else {
                let (_, _, _, png) =
                    crate::ui::clipboard::rasterize_svg_to_rgba_and_png(&svg, 2.0)
                        .map_err(|e| e.to_string())?;
                Ok(png)
            }
        })
    }
}

fn is_remote_image_target(target: &str) -> bool {
    let trimmed = target.trim();
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("http://") {
        return true;
    }
    if trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://") {
        return true;
    }
    trimmed.starts_with("//") && !trimmed.starts_with(r"\\")
}

/// 表格右键子菜单动作枚举。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableContextAction {
    InsertRowAbove,
    InsertRowBelow,
    InsertColBefore,
    InsertColAfter,
    MoveRowUp,
    MoveRowDown,
    MoveColLeft,
    MoveColRight,
    DeleteRow,
    DeleteCol,
    CopyTable,
    ReformatTable,
    DeleteTable,
}

pub(super) fn extract_remote_image_targets(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    if !lower.contains("http://") && !lower.contains("https://") && !text.contains("//") {
        return Vec::new();
    }
    let mut urls: Vec<String> = Vec::new();
    for pic in pumice_core::Markdown::parse(text).pictures {
        if is_remote_image_target(&pic.target) && !urls.contains(&pic.target) {
            urls.push(pic.target);
        }
    }
    urls
}

#[cfg(test)]
mod tests {
    use super::extract_remote_image_targets;
    #[test]
    fn extracts_deduplicated_remote_image_targets_only() {
        let sample = "![a](https://example.com/1.png) ![b](http://example.com/2.jpg) \
                      ![dup](https://example.com/1.png) ![local](./a.png) \
                      ![proto](//cdn.example.com/3.webp) ![data](data:image/png;base64,AA==) \
                      `![code](https://example.com/skip.png)`";
        assert_eq!(
            extract_remote_image_targets(sample),
            vec![
                "https://example.com/1.png",
                "http://example.com/2.jpg",
                "//cdn.example.com/3.webp",
            ]
        );
    }
}
