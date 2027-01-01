//! 编辑器回车、软换行、列表/源码/代码块缩进与定义字段 Tab 导航。

use std::ops::Range;

use gpui::*;
use pumice_core::Selection;

use super::super::{
    EditorView,
    state::{code_block_body_lines, code_line_protected_prefix_len},
};
use crate::features::editor::code_block;

/// 在大文档中仅切取当前选区周围的连续列表/引用窗口，避免每次按 `Tab`/`Shift+Tab` 在 UI 线程整文 `to_string()`。
///
/// 返回 `(win_start, slice_text, prefix_pad)`，其中 `prefix_pad` 用于在 `win_start > 0` 且首行形如 `---`
/// 时前置一个 `"\n"` 防止 `front_matter_bounds` 将水平分割线误判为 YAML Front Matter。
fn extract_list_edit_window(
    doc: &pumice_core::Document,
    selection: Selection,
    syntax: Option<&pumice_core::Markdown>,
) -> (usize, String, usize) {
    const WINDOW_THRESHOLD: usize = 16 * 1024;
    if doc.len() <= WINDOW_THRESHOLD {
        return (0, doc.snapshot().to_string(), 0);
    }
    let sel = selection.range();
    let Some(md) = syntax else {
        return (0, doc.snapshot().to_string(), 0);
    };
    if md
        .front_matter
        .as_ref()
        .is_some_and(|fm| fm.start < sel.end && sel.start < fm.end)
        || md.code_block_at(sel.start).is_some()
    {
        return (0, doc.snapshot().to_string(), 0);
    }

    let total_lines = doc.line_count();
    let first_line = doc.line_at(sel.start.min(doc.len()));
    let last_line = doc.line_at(sel.end.min(doc.len()));

    let is_hard_boundary = |line_ix: usize| -> bool {
        let ls = doc.line_start(line_ix);
        let le = doc.line_end(line_ix);
        if ls == le {
            return false;
        }
        let line = doc.slice(ls..le);
        let Some(&first) = line.as_bytes().first() else {
            return false;
        };
        if matches!(first, b' ' | b'\t' | b'>' | b'`' | b'~') {
            return false;
        }
        pumice_core::parse_prefix(&line).is_none()
    };

    let mut win_first = first_line;
    let mut blank_run = 0usize;
    while win_first > 0 {
        win_first -= 1;
        let ls = doc.line_start(win_first);
        let le = doc.line_end(win_first);
        if doc.slice(ls..le).trim().is_empty() {
            blank_run += 1;
            if blank_run >= 4 {
                break;
            }
        } else {
            blank_run = 0;
            if is_hard_boundary(win_first) {
                break;
            }
        }
    }

    let mut win_last = last_line;
    let mut fwd_blanks = 0usize;
    while win_last + 1 < total_lines {
        win_last += 1;
        let ls = doc.line_start(win_last);
        let le = doc.line_end(win_last);
        if doc.slice(ls..le).trim().is_empty() {
            fwd_blanks += 1;
            if fwd_blanks >= 4 {
                break;
            }
        } else {
            fwd_blanks = 0;
            if is_hard_boundary(win_last) {
                break;
            }
        }
    }

    let win_start = doc.line_start(win_first);
    let win_end = if win_last + 1 < total_lines {
        doc.line_start(win_last + 1)
    } else {
        doc.len()
    };
    let raw = doc.slice(win_start..win_end);
    if win_start > 0 && raw.starts_with("---") {
        let mut padded = String::with_capacity(raw.len() + 1);
        padded.push('\n');
        padded.push_str(&raw);
        (win_start, padded, 1)
    } else {
        (win_start, raw, 0)
    }
}

impl EditorView {
    pub(in super::super) fn handle_soft_break(&mut self, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        self.clear_composition(cx);
        let nl = self.newline();
        let range = self.editor.selection.range();
        if let Some(table_range) = self.single_table_for_range(&range) {
            self.replace_selection_in_single_table(table_range, range, nl, cx);
            return;
        }
        if self.try_apply_cross_table_selection_edit(self.editor.selection, nl, cx) {
            return;
        }
        if self.editor.source
            || self
                .math_at(self.editor.selection.head)
                .is_some_and(|formula| formula.kind == pumice_core::MathKind::Display)
            || self.html_block_at(self.editor.selection.head).is_some()
        {
            self.insert(nl, cx);
            return;
        }
        let text = self.editor.doc.snapshot().to_string();
        let plan = pumice_core::plan_enter_with(
            &text,
            self.editor.selection,
            &self.editor.parsed,
            true,
            self.effective_edit_options(),
        );
        if plan.range.is_empty() && plan.replacement.is_empty() {
            self.editor.selection = plan.selection;
            self.editor.request_caret_reveal_at(plan.selection.head, None);
            cx.notify();
        } else {
            self.editor.task_anim = None;
            self.replace_with(
                plan.range,
                &plan.replacement,
                None,
                Some(plan.selection),
                true,
                true,
                cx,
            );
            self.editor.expanded_inline = plan.expand_owner;
        }
    }

    /// 结合当前「默认代码块语言」「触发时机」与窗口内 `last_code_lang` 生成本次编辑的 `EditOptions`。
    pub(in super::super) fn effective_edit_options(&self) -> pumice_core::EditOptions {
        use pumice_storage::{DEFAULT_CODE_LANG_LAST_USED, DefaultCodeLangTrigger};
        let mut opts = self.edit_options.clone();
        let raw_default = self.markdown_settings.default_code_lang.trim();
        let resolved_lang = if raw_default == DEFAULT_CODE_LANG_LAST_USED {
            self.code_scroll.last_lang.clone()
        } else if !raw_default.is_empty() {
            Some(raw_default.to_owned())
        } else {
            None
        };
        match self.markdown_settings.default_code_lang_option {
            DefaultCodeLangTrigger::Markdown => {
                opts.default_code_lang_markdown = resolved_lang;
                opts.default_code_lang_menubar = None;
            }
            DefaultCodeLangTrigger::Menubar => {
                opts.default_code_lang_markdown = None;
                opts.default_code_lang_menubar = resolved_lang;
            }
            DefaultCodeLangTrigger::Both => {
                opts.default_code_lang_markdown = resolved_lang.clone();
                opts.default_code_lang_menubar = resolved_lang;
            }
        }
        opts
    }

    pub(in super::super) fn handle_enter(&mut self, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        self.clear_composition(cx);
        if self.commit_emoji_suggest(None, None, cx) {
            return;
        }
        if self.commit_fence_suggest(None, true, None, cx) {
            return;
        }
        let nl = self.newline();
        if self.editor.source {
            self.insert(nl, cx);
            return;
        }
        if self.try_apply_cross_table_selection_edit(self.editor.selection, "", cx) {
            return;
        }
        if self.handle_math_enter(cx) {
            return;
        }
        if self.html_block_at(self.editor.selection.head).is_some() {
            self.insert(nl, cx);
            return;
        }
        // 空闭合代码块（` ```\n``` `）占位行回车：展开为 2 行空行并将光标落在第 2 行，与 ` ```\n\n``` ` 体验完全一致。
        let selection = self.editor.selection;
        let head = selection.head;
        if selection.range().is_empty()
            && let Some(block) = self
                .editor
                .analysis()
                .and_then(|syntax| syntax.code_block_at(head))
            && block.fenced
            && block.content.is_empty()
            && block.close_line.as_ref().is_some_and(|c| head == c.start)
        {
            let inserted = format!("{nl}{nl}");
            self.replace_with_selection(
                head..head,
                &inserted,
                Selection::caret(head + nl.len()),
                cx,
            );
            return;
        }
        // 若当前行是带显式语言的围栏触发行（含列表同行 `- ```rust` 与任意缩进续行），记忆为窗口最近使用语言。
        if selection.range().is_empty() {
            let line = self.editor.doc.line_at(head);
            let ls = self.editor.doc.line_start(line);
            let le = self.editor.doc.line_end(line);
            if head == le {
                let raw_line = self.editor.doc.slice(ls..le);
                let after_container = pumice_core::parse_prefix(&raw_line)
                    .filter(|p| p.task.is_none())
                    .map_or(raw_line.as_str(), |p| &raw_line[p.content..]);
                let trimmed = after_container.trim_start_matches([' ', '\t']);
                if let Some(ch) = trimmed.chars().next()
                    && (matches!(ch, '`' | '~')
                        || (self.edit_options.remap_cjk_punctuation && ch == '·'))
                {
                    let count = trimmed.chars().take_while(|&c| c == ch).count();
                    if count >= 3 {
                        let info = trimmed[count * ch.len_utf8()..].trim();
                        if !info.is_empty() && !info.contains(ch) {
                            if let Some(first) = info.split_whitespace().next()
                                && !first.eq_ignore_ascii_case("plain")
                            {
                                self.code_scroll.last_lang = Some(first.to_owned());
                            }
                        }
                    }
                }
            }
        }
        let was_in_display_math = self
            .math_at(head)
            .is_some_and(|f| f.kind == pumice_core::MathKind::Display);
        let text = self.editor.doc.snapshot().to_string();
        let plan = pumice_core::plan_enter_with(
            &text,
            self.editor.selection,
            &self.editor.parsed,
            false,
            self.effective_edit_options(),
        );
        self.apply_plan(plan, cx);
        // 锁定新建块级公式（`$$` / `- $$` / `> $$` / `  $$` / ```` ```math ````）后自动打开源码编辑态。
        if !was_in_display_math
            && let Some(formula) = self.math_at(self.editor.selection.head)
            && formula.kind == pumice_core::MathKind::Display
        {
            self.math.edit = Some((pumice_core::MathKind::Display, formula.range.start));
            self.diagram.edit = None;
            self.sync_source_reveals_for(
                super::super::source_reveal::RevealKind::Math,
                Some(formula.range.start),
            );
            cx.notify();
        }
    }

    /// 引用链接/脚注定义内按 `Tab`/`Shift+Tab` 在字段间跳转并选中目标字段（对齐 Typora）。
    pub(in super::super) fn navigate_def_field(&mut self, backward: bool, cx: &mut Context<Self>) -> bool {
        if self.editor.source {
            return false;
        }
        let Some(next) = next_def_field_selection(
            &self.editor.parsed,
            &self.editor.doc,
            self.editor.selection,
            backward,
        ) else {
            return false;
        };
        if next != self.editor.selection {
            self.editor.selection = next;
            self.editor.caret_on = true;
            self.editor.preferred_x.set(None);
            cx.notify();
        }
        true
    }

    pub(in super::super) fn indent_list(&mut self, dedent: bool, cx: &mut Context<Self>) {
        if self.readonly || self.editor.source {
            return;
        }
        if !dedent && self.commit_emoji_suggest(None, None, cx) {
            return;
        }
        if !dedent && self.commit_fence_suggest(None, false, None, cx) {
            return;
        }
        if !dedent && self.indent_code_block(false, cx) {
            return;
        }
        if self.navigate_def_field(dedent, cx) {
            return;
        }
        let selection = self.editor.selection;
        let opts = self.effective_edit_options();
        let (win_start, slice_text, prefix_pad) =
            extract_list_edit_window(&self.editor.doc, selection, self.editor.analysis());
        let shift = win_start as isize - prefix_pad as isize;
        let local_sel = Selection {
            anchor: (selection.anchor as isize - shift) as usize,
            head: (selection.head as isize - shift) as usize,
        };
        let list_edit = if dedent {
            pumice_core::plan_list_outdent(&slice_text, local_sel, opts.indent, opts.ol_style)
        } else {
            pumice_core::plan_list_indent(
                &slice_text,
                local_sel,
                opts.indent,
                opts.ol_style,
                opts.ul_style,
            )
        };
        if let Some(edit) = list_edit {
            // 首项列表 Tab 返回空编辑（拦截回退插空格变成代码块）。
            if edit.replacement != slice_text[edit.range.clone()] || edit.selection != local_sel {
                let abs_range = (edit.range.start as isize + shift) as usize
                    ..(edit.range.end as isize + shift) as usize;
                let abs_sel = Selection {
                    anchor: (edit.selection.anchor as isize + shift) as usize,
                    head: (edit.selection.head as isize + shift) as usize,
                };
                self.replace_with_selection(abs_range, &edit.replacement, abs_sel, cx);
            }
            return;
        }
        if !dedent {
            let fallback = if self.edit_options.indent.size.is_tab() {
                "\t".to_owned()
            } else {
                " ".repeat(self.edit_options.indent.size.effective_width())
            };
            self.insert(&fallback, cx);
        }
    }

    /// 对齐 Typora 1.14.9 `Ctrl+]`（增加缩进）/ `Ctrl+[`（减少缩进）：
    /// - 源码模式：整行增减缩进；
    /// - 表格内：无操作（不跳格）；
    /// - 围栏代码块 / YAML Front Matter：整行增减代码缩进（不触发行内插空白与 Shift+Tab 自动缩进）；
    /// - 列表 / 引用 / 普通段落：复用 `FormatCmd::Indent` / `FormatCmd::Outdent`。
    pub(in super::super) fn handle_indent_command(
        &mut self,
        dedent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        if self.editor.source {
            self.indent_source_lines(dedent, cx);
            return;
        }
        if self.table.is_active() {
            return;
        }
        if self.code_block.is_editing() {
            code_block::cancel_lang_edit(self, window, cx);
        }
        if self.indent_code_block_with(dedent, true, cx) {
            return;
        }
        let cmd = if dedent {
            pumice_core::FormatCmd::Outdent
        } else {
            pumice_core::FormatCmd::Indent
        };
        self.apply_format(cmd, cx);
    }

    /// 源码模式下对当前行或选区覆盖的全部行执行整行缩进/反缩进（对齐 Typora CodeMirror `indentMore` / `indentLess`）。
    fn indent_source_lines(&mut self, dedent: bool, cx: &mut Context<Self>) {
        let doc = &self.editor.doc;
        let last_doc_line = doc.line_count().saturating_sub(1);
        let sel_range = self.editor.selection.range();
        let start_line = doc.line_at(sel_range.start).min(last_doc_line);
        let mut end_line = doc.line_at(sel_range.end).min(last_doc_line);
        if !sel_range.is_empty()
            && end_line > start_line
            && sel_range.end == doc.line_start(end_line)
        {
            end_line -= 1;
        }
        let (unit, dedent_spaces) = if self.edit_options.indent.size.is_tab() {
            ("\t".to_owned(), self.edit_options.indent.size.effective_width())
        } else {
            let width = self.edit_options.indent.size.effective_width();
            (" ".repeat(width), width)
        };
        self.indent_line_range(start_line, end_line, dedent, &unit, dedent_spaces, cx);
    }

    /// 对 `[start_line..=end_line]` 执行整行缩进或反缩进，并精确同步选区锚点与光标位置。
    fn indent_line_range(
        &mut self,
        start_line: usize,
        end_line: usize,
        dedent: bool,
        unit: &str,
        dedent_spaces: usize,
        cx: &mut Context<Self>,
    ) {
        let selection = self.editor.selection;
        let doc = &self.editor.doc;
        let edit_start = doc.line_start(start_line);
        let edit_end = doc.line_end(end_line);
        let nl = self.newline();
        let mut replaced = String::with_capacity(
            edit_end - edit_start + (end_line - start_line + 1) * unit.len(),
        );
        let mut delta_anchor: isize = 0;
        let mut delta_head: isize = 0;

        for line_idx in start_line..=end_line {
            if line_idx > start_line {
                replaced.push_str(nl);
            }
            let ls = doc.line_start(line_idx);
            let le = doc.line_end(line_idx);
            let line_str = doc.slice(ls..le);
            let change: isize = if dedent {
                let removed = if line_str.starts_with('\t') {
                    1
                } else {
                    line_str
                        .bytes()
                        .take(dedent_spaces)
                        .take_while(|b| *b == b' ')
                        .count()
                };
                replaced.push_str(&line_str[removed..]);
                -(removed as isize)
            } else {
                replaced.push_str(unit);
                replaced.push_str(&line_str);
                unit.len() as isize
            };
            if change < 0 {
                let removed = (-change) as usize;
                if selection.anchor > ls {
                    delta_anchor -= (selection.anchor - ls).min(removed) as isize;
                }
                if selection.head > ls {
                    delta_head -= (selection.head - ls).min(removed) as isize;
                }
            } else if change > 0 {
                if selection.anchor >= ls {
                    delta_anchor += change;
                }
                if selection.head >= ls {
                    delta_head += change;
                }
            }
        }

        let new_anchor =
            (selection.anchor as isize + delta_anchor).max(edit_start as isize) as usize;
        let new_head = (selection.head as isize + delta_head).max(edit_start as isize) as usize;
        if replaced == doc.slice(edit_start..edit_end) {
            return;
        }
        self.replace_with_selection(
            edit_start..edit_end,
            &replaced,
            Selection {
                anchor: new_anchor,
                head: new_head,
            },
            cx,
        );
    }

    pub(in super::super) fn indent_code_block(&mut self, dedent: bool, cx: &mut Context<Self>) -> bool {
        self.indent_code_block_with(dedent, false, cx)
    }

    fn indent_code_block_with(
        &mut self,
        dedent: bool,
        line_mode: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.readonly || self.editor.source {
            return false;
        }
        let selection = self.editor.selection;
        let sel_range = selection.range();
        let doc = &self.editor.doc;
        let Some(syntax) = self.editor.analysis() else {
            return false;
        };
        let code_indent = self.markdown_settings.effective_code_indent_size();
        let (first_body, last_body, spaces, code_block_opt) = if let Some(body) =
            syntax.front_matter_body()
            && body.contains(&sel_range.start)
            && sel_range.end <= body.end
        {
            (
                doc.line_at(body.start),
                doc.line_at(body.end.saturating_sub(1)),
                "  ".to_owned(),
                None,
            )
        } else if let Some(block) = syntax.code_block_at(selection.head) {
            let (first, last) = code_block_body_lines(doc, block);
            (
                first,
                last,
                " ".repeat(code_indent as usize),
                Some(block.clone()),
            )
        } else {
            return false;
        };
        if !line_mode && !dedent && sel_range.is_empty() {
            self.insert(&spaces, cx);
            return true;
        }
        let start_line = doc.line_at(sel_range.start).clamp(first_body, last_body);
        let mut end_line = doc.line_at(sel_range.end).clamp(first_body, last_body);
        if !sel_range.is_empty()
            && end_line > start_line
            && sel_range.end == doc.line_start(end_line)
        {
            end_line -= 1;
        }

        // Shift+Tab 自动调整所选代码缩进：先剥离容器/缩进代码受保护前缀，重排后再原样拼回。
        if !line_mode
            && dedent
            && let Some(block) = code_block_opt.as_ref()
            && self.markdown_settings.shift_tab_auto_indent
        {
            let mut prefixes: Vec<String> = Vec::with_capacity(last_body - first_body + 1);
            let mut bodies: Vec<String> = Vec::with_capacity(last_body - first_body + 1);
            for line_idx in first_body..=last_body {
                let raw = doc.slice(doc.line_start(line_idx)..doc.line_end(line_idx));
                let pre_len = code_line_protected_prefix_len(doc, syntax, block, line_idx)
                    .min(raw.len());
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
            if replaced == doc.slice(edit_start..edit_end) {
                return true;
            }
            let next_sel = if sel_range.is_empty() {
                Selection::caret(edit_start + replaced.len())
            } else {
                Selection {
                    anchor: edit_start,
                    head: edit_start + replaced.len(),
                }
            };
            self.replace_with_selection(edit_start..edit_end, &replaced, next_sel, cx);
            return true;
        }

        if let Some(block) = code_block_opt.as_ref() {
            // 代码块整行缩进/反缩进：跳过受保护前缀（容器前缀与缩进代码 4 列语法缩进）。
            let prefix_lens: Vec<usize> = (start_line..=end_line)
                .map(|line_idx| code_line_protected_prefix_len(doc, syntax, block, line_idx))
                .collect();
            let edit_start = doc.line_start(start_line);
            let edit_end = doc.line_end(end_line);
            let nl = self.newline();
            let mut replaced = String::with_capacity(
                edit_end - edit_start + (end_line - start_line + 1) * spaces.len(),
            );
            let mut delta_anchor: isize = 0;
            let mut delta_head: isize = 0;
            for (i, line_idx) in (start_line..=end_line).enumerate() {
                if i > 0 {
                    replaced.push_str(nl);
                }
                let ls = doc.line_start(line_idx);
                let le = doc.line_end(line_idx);
                let line_str = doc.slice(ls..le);
                let pre_len = prefix_lens[i].min(line_str.len());
                let body_start = ls + pre_len;
                let prefix = &line_str[..pre_len];
                let body = &line_str[pre_len..];
                let change: isize = if dedent {
                    let removed = if body.starts_with('\t') {
                        1
                    } else {
                        body.bytes()
                            .take(spaces.len())
                            .take_while(|b| *b == b' ')
                            .count()
                    };
                    replaced.push_str(prefix);
                    replaced.push_str(&body[removed..]);
                    -(removed as isize)
                } else {
                    replaced.push_str(prefix);
                    replaced.push_str(&spaces);
                    replaced.push_str(body);
                    spaces.len() as isize
                };
                if change < 0 {
                    let removed = (-change) as usize;
                    if selection.anchor > body_start {
                        delta_anchor -= (selection.anchor - body_start).min(removed) as isize;
                    }
                    if selection.head > body_start {
                        delta_head -= (selection.head - body_start).min(removed) as isize;
                    }
                } else if change > 0 {
                    if selection.anchor >= body_start {
                        delta_anchor += change;
                    }
                    if selection.head >= body_start {
                        delta_head += change;
                    }
                }
            }
            if replaced != doc.slice(edit_start..edit_end) {
                let new_anchor =
                    (selection.anchor as isize + delta_anchor).max(edit_start as isize) as usize;
                let new_head =
                    (selection.head as isize + delta_head).max(edit_start as isize) as usize;
                self.replace_with_selection(
                    edit_start..edit_end,
                    &replaced,
                    Selection {
                        anchor: new_anchor,
                        head: new_head,
                    },
                    cx,
                );
            }
            return true;
        }

        self.indent_line_range(start_line, end_line, dedent, &spaces, spaces.len(), cx);
        true
    }
}

/// 计算引用链接/脚注定义内 `Tab` / `Shift+Tab` 跳转的目标选区（对齐 Typora 字段导航）。
fn next_def_field_selection(
    syntax: &pumice_core::Markdown,
    doc: &pumice_core::Document,
    selection: Selection,
    backward: bool,
) -> Option<Selection> {
    let head = selection.head;
    let fields: Vec<Range<usize>> = if let Some(def) = syntax.link_def_at(head) {
        let mut fs = vec![def.label.clone(), def.dest.clone()];
        if let Some(title) = &def.title {
            let raw = doc.slice(title.clone());
            let inner = if (raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2)
                || (raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2)
                || (raw.starts_with('(') && raw.ends_with(')') && raw.len() >= 2)
            {
                title.start + 1..title.end - 1
            } else {
                title.clone()
            };
            fs.push(inner);
        }
        fs
    } else if let Some(def) = syntax.footnote_def_at(head) {
        vec![def.label.clone(), def.content.clone()]
    } else {
        return None;
    };

    let cur_idx = fields
        .iter()
        .position(|r| r.start <= head && head <= r.end)
        .unwrap_or_else(|| fields.iter().rposition(|r| r.start <= head).unwrap_or(0));

    let target_idx = if backward {
        cur_idx.checked_sub(1)
    } else if cur_idx + 1 < fields.len() {
        Some(cur_idx + 1)
    } else {
        None
    };

    let Some(next) = target_idx.and_then(|i| fields.get(i)) else {
        return Some(selection);
    };
    Some(Selection {
        anchor: next.start,
        head: next.end,
    })
}

#[cfg(test)]
mod tests {
    use super::next_def_field_selection;
    use pumice_core::{Document, Markdown, Selection};

    #[test]
    fn def_tab_navigation_aligns_with_typora() {
        let link_text = "[Typora]: https://support.typora.io \"Typora 支持中心\"";
        let doc = Document::new(link_text);
        let md = Markdown::parse(link_text);
        let def = &md.link_defs[0];

        // label -> dest -> title（去掉引号）
        let s1 = next_def_field_selection(&md, &doc, Selection::caret(def.label.start), false)
            .unwrap();
        assert_eq!(doc.slice(s1.range()), "https://support.typora.io");
        let s2 = next_def_field_selection(&md, &doc, s1, false).unwrap();
        assert_eq!(doc.slice(s2.range()), "Typora 支持中心");
        // 已在末尾字段时保持消费按键不越界。
        let s3 = next_def_field_selection(&md, &doc, s2, false).unwrap();
        assert_eq!(s3, s2);
        // Shift+Tab 反向回退：title -> dest -> label
        let b1 = next_def_field_selection(&md, &doc, s2, true).unwrap();
        assert_eq!(doc.slice(b1.range()), "https://support.typora.io");
        let b2 = next_def_field_selection(&md, &doc, b1, true).unwrap();
        assert_eq!(doc.slice(b2.range()), "Typora");

        // 脚注定义：label <-> content
        let fn_text = "[^1]: 脚注正文";
        let fn_doc = Document::new(fn_text);
        let fn_md = Markdown::parse(fn_text);
        let fn_def = &fn_md.footnote_defs[0];
        let fs1 =
            next_def_field_selection(&fn_md, &fn_doc, Selection::caret(fn_def.label.start), false)
                .unwrap();
        assert_eq!(fn_doc.slice(fs1.range()), "脚注正文");
        let fb1 = next_def_field_selection(&fn_md, &fn_doc, fs1, true).unwrap();
        assert_eq!(fn_doc.slice(fb1.range()), "1");
    }
}
