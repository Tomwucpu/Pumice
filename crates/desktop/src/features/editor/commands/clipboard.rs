//! 编辑器剪贴板复制/剪切/多模式复制、粘贴（含图片与网络图片提取）与格式命令。

use std::ops::Range;

use gpui::*;
use pumice_core::{Markdown, Selection};

use super::super::{EditorEvent, EditorView, code_block, state::SYNC_PARSE_LIMIT};
use crate::features::table;

impl EditorView {
    pub(in super::super) fn clipboard_copy(&mut self, cut: bool, cx: &mut Context<Self>) {
        if cut && self.readonly {
            return;
        }
        let range = self.editor.selection.range();
        // 表格内连续文本选区（含单格与跨格，编辑态与只读态统一生效）。
        if let Some(span) = self.active_cell_span_containing(&range) {
            let clamped =
                range.start.clamp(span.start, span.end)..range.end.clamp(span.start, span.end);
            let copy_range = if !clamped.is_empty() {
                clamped
            } else if self.editor_settings.line_wise_copy_cut {
                span
            } else {
                return;
            };
            let raw = self.editor.doc.slice(copy_range.clone());
            let payload = if self.editor_settings.copy_markdown_by_default {
                raw
            } else {
                let md = Markdown::parse_with(&raw, self.markdown_options);
                pumice_core::plain_text_slice(&raw, &md, 0..raw.len())
            };
            cx.write_to_clipboard(ClipboardItem::new_string(payload));
            if cut {
                self.replace_cell_span(
                    copy_range.clone(),
                    "",
                    Selection::caret(copy_range.start),
                    cx,
                );
            }
            return;
        }
        if let Some(table_range) = self.single_table_for_range(&range) {
            let source = self.editor.doc.slice(table_range.clone());
            if let Some(copied) = pumice_core::Table::extract_selection_clipboard(
                &source,
                table_range.start,
                range.clone(),
                self.markdown_options,
            ) {
                if self.editor_settings.copy_markdown_by_default {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied.markdown));
                } else if crate::ui::clipboard::write_html_and_plain(&copied.html, &copied.plain)
                    .is_err()
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied.plain));
                }
                if cut {
                    self.replace_selection_in_single_table(table_range, range, "", cx);
                }
                return;
            }
            if cut {
                return;
            }
        }

        let line_wise = range.is_empty();
        let (copy_range, del_range) = if !line_wise {
            (range.clone(), range)
        } else if self.editor_settings.line_wise_copy_cut {
            let doc = &self.editor.doc;
            let line = doc.line_at(range.start.min(doc.len()));
            let line_start = doc.line_start(line);
            let line_end = doc.line_end(line);
            let del = if line + 1 < doc.line_count() {
                line_start..doc.line_start(line + 1)
            } else if line > 0 {
                doc.line_end(line - 1)..line_end
            } else {
                0..doc.len()
            };
            (line_start..line_end, del)
        } else {
            return;
        };

        let copy_plain_text = !self.editor.source && !self.editor_settings.copy_markdown_by_default;
        let payload = if !self.editor.source {
            let doc = &self.editor.doc;
            let text = doc.snapshot().to_string();
            let owned_md;
            let md = if self.editor.parsed_generation == self.editor.generation
                && self.editor.parsed_revision == doc.revision()
            {
                &self.editor.parsed
            } else if text.len() <= SYNC_PARSE_LIMIT {
                owned_md = Markdown::parse_with(&text, self.markdown_options);
                &owned_md
            } else {
                &self.editor.parsed
            };
            let probe = copy_range.start.min(doc.len());
            let in_nested_literal_body = md.code_blocks.iter().any(|cb| {
                super::super::doc_span_contains_caret(doc, &cb.range, probe)
                    && (!cb.fenced || copy_range.start >= cb.content.start)
                    && copy_range.end <= cb.range.end
            }) || md.math.iter().any(|m| {
                m.kind == pumice_core::MathKind::Display
                    && super::super::doc_span_contains_caret(doc, &m.range, probe)
                    && copy_range.start >= m.content.start
                    && copy_range.end <= m.range.end
            }) || md.html_blocks.iter().any(|hb| {
                self.html.edit == Some(hb.range.start)
                    && super::super::doc_span_contains_caret(doc, &hb.range, probe)
                    && copy_range.end <= hb.range.end
            });
            let in_literal = in_nested_literal_body
                || md.code_blocks.iter().any(|cb| {
                    super::super::doc_span_contains_caret(doc, &cb.range, probe)
                })
                || md.math.iter().any(|m| {
                    m.kind == pumice_core::MathKind::Display
                        && super::super::doc_span_contains_caret(doc, &m.range, probe)
                })
                || md.html_blocks.iter().any(|hb| {
                    self.html.edit == Some(hb.range.start)
                        && super::super::doc_span_contains_caret(doc, &hb.range, probe)
                })
                || md
                    .front_matter
                    .as_ref()
                    .is_some_and(|r| super::super::doc_span_contains_caret(doc, r, probe));
            if in_nested_literal_body {
                // 实时模式在嵌套代码块/公式块/HTML 块内复制时剥离隐藏容器前缀，避免二次粘贴残留或双重前缀。
                pumice_core::strip_container_prefixes_in_range(&text, md, copy_range.clone())
            } else if copy_plain_text && !in_literal {
                self.plain_text_with_rendered_html(&text, md, copy_range.clone())
            } else {
                self.editor.doc.slice(copy_range.clone())
            }
        } else {
            self.editor.doc.slice(copy_range.clone())
        };
        cx.write_to_clipboard(ClipboardItem::new_string(payload));
        if cut {
            if line_wise
                && !self.editor.source
                && !self.editor.is_large_plain_mode()
                && let Some(syntax) = self.editor.analysis()
                && let Some(plan) = pumice_core::plan_empty_wrapped_block_at(
                    &self.editor.doc.snapshot().to_string(),
                    syntax,
                    self.editor.selection.head,
                    &self.effective_edit_options(),
                )
            {
                // 空块的整行剪切移除整个包裹，非空块仍剪切正文行。
                self.apply_plan(plan, cx);
                if !self.table.is_active() {
                    self.normalize_live_caret();
                }
                self.sync_wrapped_source_edits(false);
                return;
            }
            let cut_sel = Selection {
                anchor: del_range.start,
                head: del_range.end,
            };
            if self.try_apply_selection_erase(cut_sel, "", cx) {
                return;
            }
            self.replace_with_selection(
                del_range.clone(),
                "",
                Selection::caret(del_range.start),
                cx,
            );
            self.sync_wrapped_source_edits(false);
        }
    }

    pub(in super::super) fn apply_plan(&mut self, plan: pumice_core::EditPlan, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        if plan.range.is_empty() && plan.replacement.is_empty() {
            self.editor.selection = plan.selection;
            self.editor.caret_on = true;
            if !self.editor.source {
                table::sync_table_after_selection_change(self);
            }
            let table_cell = (!self.editor.source)
                .then(|| self.table.selected.map(|g| (g.start, g.head)))
                .flatten();
            self.editor.request_caret_reveal_at(plan.selection.head, table_cell);
            cx.emit(EditorEvent::Interacted);
            cx.notify();
        } else {
            self.replace_with_selection(plan.range, &plan.replacement, plan.selection, cx);
            self.editor.expanded_inline = plan.expand_owner;
            if !self.editor.source {
                table::sync_table_after_selection_change(self);
            }
        }
    }

    pub fn apply_format(&mut self, cmd: pumice_core::FormatCmd, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        let range = self.editor.selection.range();
        if cmd != pumice_core::FormatCmd::DeleteBlock
            && let Some(block) = self.collapsed_html_selection_edit(&range)
        {
            self.reveal_html_edit_selection(block.start, cx);
            return;
        }
        if let Some(table_range) = self.single_table_for_range(&range)
            && self.active_cell_span_containing(&range).is_none()
        {
            if matches!(
                cmd,
                pumice_core::FormatCmd::Bold
                    | pumice_core::FormatCmd::Italic
                    | pumice_core::FormatCmd::Underline
                    | pumice_core::FormatCmd::Code
                    | pumice_core::FormatCmd::Strike
                    | pumice_core::FormatCmd::Highlight
                    | pumice_core::FormatCmd::Superscript
                    | pumice_core::FormatCmd::Subscript
                    | pumice_core::FormatCmd::Link
                    | pumice_core::FormatCmd::ClearFormat
            ) {
                let _ = self.format_selection_in_single_table(table_range, range, cmd, cx);
            }
            return;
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
        let planner = if self.editor.source {
            pumice_core::plan_format_in_source_with
        } else {
            pumice_core::plan_format_with
        };
        let plan = planner(
            &text,
            self.editor.selection,
            md,
            cmd,
            self.effective_edit_options(),
        );
        self.apply_plan(plan, cx);
    }

    pub fn apply_toolbar_format(
        &mut self,
        cmd: pumice_core::FormatCmd,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        if matches!(
            cmd,
            pumice_core::FormatCmd::Indent | pumice_core::FormatCmd::Outdent
        ) {
            self.handle_indent_command(cmd == pumice_core::FormatCmd::Outdent, window, cx);
            return;
        }
        if !self.editor.source && self.table.selected.is_some() {
            if cmd == pumice_core::FormatCmd::DeleteBlock {
                let fallback = self
                    .table
                    .selected
                    .map(|s| s.start..s.end)
                    .unwrap_or(0..0);
                table::grid_delete_table(self, fallback, window, cx);
                return;
            }
            if matches!(
                cmd,
                pumice_core::FormatCmd::InsertParagraphBefore
                    | pumice_core::FormatCmd::InsertParagraphAfter
                    | pumice_core::FormatCmd::InsertFootnote
                    | pumice_core::FormatCmd::InsertLinkReference
                    | pumice_core::FormatCmd::InsertToc
                    | pumice_core::FormatCmd::Table
                    | pumice_core::FormatCmd::TableWithSize { .. }
            ) {
                let target_start = self
                    .table
                    .selected
                    .map(|s| s.start)
                    .unwrap_or(self.editor.selection.head);
                table::grid_leave(self, window, cx);
                self.editor.place_caret(target_start, false);
                self.apply_format(cmd, cx);
                if cmd == pumice_core::FormatCmd::InsertFootnote {
                    self.editor.request_caret_reveal_at(self.editor.selection.head, None);
                }
                self.editor.focus.focus(window);
                return;
            }
            // 单格与跨格连续选区统一交由 `apply_format` 处理（单格直改单元格，跨格逐格改写并护 `|`）。
            self.apply_format(cmd, cx);
            self.editor.focus.focus(window);
            return;
        }

        if self.code_block.is_editing() {
            code_block::cancel_lang_edit(self, window, cx);
        }
        self.apply_format(cmd, cx);
        if !self.editor.source {
            let head = self.editor.selection.head;
            if cmd == pumice_core::FormatCmd::MathBlock {
                if let Some(formula) = self.math_at(head)
                    && formula.kind == pumice_core::MathKind::Display
                {
                    let start = formula.range.start;
                    self.math.edit = Some((pumice_core::MathKind::Display, start));
                    self.sync_source_reveals_for(super::super::source_reveal::RevealKind::Math, Some(start));
                } else {
                    self.math.edit = None;
                    self.sync_source_reveals_for(super::super::source_reveal::RevealKind::Math, None);
                }
            } else if matches!(
                cmd,
                pumice_core::FormatCmd::CodeFence
                    | pumice_core::FormatCmd::Paragraph
                    | pumice_core::FormatCmd::DeleteBlock
                    | pumice_core::FormatCmd::HorizontalRule
                    | pumice_core::FormatCmd::InsertParagraphBefore
                    | pumice_core::FormatCmd::InsertParagraphAfter
                    | pumice_core::FormatCmd::Table
                    | pumice_core::FormatCmd::TableWithSize { .. }
            ) {
                if !self.table.is_active() {
                    self.normalize_live_caret();
                }
                self.sync_wrapped_source_edits(false);
            } else if cmd == pumice_core::FormatCmd::InsertFootnote {
                self.editor.request_caret_reveal_at(head, None);
            }
        }
        self.editor.focus.focus(window);
    }

    pub(super) fn fallback_block_copy_range(&self, text: &str, md: &Markdown, include_any_block: bool) -> Option<(Range<usize>, bool)> {
        let at = self.editor.selection.head.min(text.len());
        if let Some(rule) = md.blocks.iter().find(|b| {
            b.kind == pumice_core::BlockKind::Rule
                && pumice_core::span_contains_caret(text, &b.range, at)
        }) {
            return Some((rule.range.start..rule.range.end.min(text.len()), true));
        }
        if let Some(formula) = md.math.iter().find(|m| {
            m.kind == pumice_core::MathKind::Display
                && pumice_core::span_contains_caret(text, &m.range, at)
        }) {
            return Some((formula.range.clone(), false));
        }
        if let Some(tbl) = md
            .tables
            .iter()
            .find(|t| pumice_core::span_contains_caret(text, t, at))
        {
            return Some((tbl.clone(), false));
        }
        if let Some(cb) = md
            .code_blocks
            .iter()
            .find(|cb| pumice_core::span_contains_caret(text, &cb.range, at))
        {
            return Some((cb.range.clone(), false));
        }
        if include_any_block {
            if let Some(block) = md
                .blocks
                .iter()
                .filter(|b| pumice_core::span_contains_caret(text, &b.range, at))
                .max_by_key(|b| b.range.len())
            {
                return Some((block.range.clone(), false));
            }
            let line = self.editor.doc.line_at(at);
            let start = self.editor.doc.line_start(line);
            let end = self.editor.doc.line_end(line);
            if start < end {
                return Some((start..end, false));
            }
        }
        None
    }

    pub(in super::super) fn copy_with_mode(
        &mut self,
        mode: table::TableCopyMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sel_range = self.editor.selection.range();
        if let Some(table_range) = self.single_table_for_range(&sel_range) {
            let source = self.editor.doc.slice(table_range.clone());
            if let Some(copied) = pumice_core::Table::extract_selection_clipboard(
                &source,
                table_range.start,
                sel_range.clone(),
                self.markdown_options,
            ) {
                match mode {
                    table::TableCopyMode::Default => {
                        if self.editor_settings.copy_markdown_by_default {
                            cx.write_to_clipboard(ClipboardItem::new_string(copied.markdown));
                        } else if crate::ui::clipboard::write_html_and_plain(
                            &copied.html,
                            &copied.plain,
                        )
                        .is_err()
                        {
                            cx.write_to_clipboard(ClipboardItem::new_string(copied.plain));
                        }
                    }
                    table::TableCopyMode::Markdown => {
                        cx.write_to_clipboard(ClipboardItem::new_string(copied.markdown));
                    }
                    table::TableCopyMode::Html => {
                        cx.write_to_clipboard(ClipboardItem::new_string(copied.html));
                    }
                    table::TableCopyMode::Plain => {
                        cx.write_to_clipboard(ClipboardItem::new_string(copied.plain));
                    }
                }
                self.editor.focus.focus(window);
                return;
            }
        }
        if !self.editor.source
            && self.table.selected.is_some()
            && table::grid_copy_as(self, mode, self.markdown_options, cx)
        {
            return;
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
        } else if let Some(found) = self.fallback_block_copy_range(
            &text,
            md,
            mode != table::TableCopyMode::Default,
        ) {
            found
        } else {
            self.editor.focus.focus(window);
            return;
        };

        let output = match mode {
            table::TableCopyMode::Default | table::TableCopyMode::Markdown => {
                if is_rule {
                    "---".to_owned()
                } else {
                    text[range].trim_end_matches(['\r', '\n']).to_owned()
                }
            }
            table::TableCopyMode::Plain => {
                if is_rule {
                    String::new()
                } else {
                    self.plain_text_with_rendered_html(&text, md, range)
                        .trim_end_matches(['\r', '\n'])
                        .to_owned()
                }
            }
            table::TableCopyMode::Html => {
                if is_rule {
                    "<hr />".to_owned()
                } else if self.markdown_settings.math_format_on_copy
                    == pumice_storage::MathCopyFormat::Svg
                {
                    let opts = self.markdown_options;
                    let tags_mode = super::super::math_render::MathTagsMode::from(opts.auto_numbering);
                    let physics = opts.allow_physics_conflict;
                    let known_labels = {
                        let list = md.math_index.known_labels();
                        (!list.is_empty()).then(|| std::sync::Arc::<[(String, String)]>::from(list))
                    };
                    let build_key = |tex: &str, kind: pumice_core::MathKind, offset: usize| {
                        let eq_seed = if kind == pumice_core::MathKind::Display {
                            md.math_index.eq_seed_for(offset)
                        } else {
                            0
                        };
                        let preamble = md
                            .math_index
                            .preamble_before(&text, offset)
                            .map(std::sync::Arc::<str>::from);
                        super::super::math_render::Key::with_context(
                            tex.to_owned(),
                            kind,
                            160,
                            false,
                            tags_mode,
                            physics,
                            eq_seed,
                            preamble,
                            known_labels.clone(),
                        )
                    };
                    // 第一次扫描收集选区内所有公式键并检查内存缓存命中率。
                    let mut jobs: Vec<(usize, super::super::math_render::Key)> = Vec::new();
                    let mut cached: std::collections::HashMap<usize, String> =
                        std::collections::HashMap::new();
                    let mut missing_idx: Vec<usize> = Vec::new();
                    let mut missing_keys: Vec<super::super::math_render::Key> = Vec::new();
                    let _ = pumice_core::slice_to_html_with_math(
                        &text,
                        range.clone(),
                        opts,
                        |tex, kind, offset| {
                            let idx = jobs.len();
                            let key = build_key(tex, kind, offset);
                            if let Some(svg) = self.math.renderer.cached_export_svg(&key) {
                                cached.insert(idx, svg);
                            } else {
                                missing_idx.push(idx);
                                missing_keys.push(key.clone());
                            }
                            jobs.push((idx, key));
                            None
                        },
                    );
                    if missing_keys.is_empty() {
                        let mut cursor = 0usize;
                        pumice_core::slice_to_html_with_math(&text, range, opts, |_, _, _| {
                            let idx = cursor;
                            cursor += 1;
                            cached.get(&idx).cloned()
                        })
                    } else {
                        self.editor.focus.focus(window);
                        let bg_text = text;
                        let bg_range = range;
                        cx.spawn(async move |weak, cx| {
                            let rendered = cx
                                .background_executor()
                                .spawn(async move {
                                    super::super::math_render::MathRenderer::render_export_svgs_blocking(
                                        missing_keys,
                                    )
                                })
                                .await;
                            for (idx, svg) in missing_idx.into_iter().zip(rendered) {
                                if let Some(svg) = svg {
                                    cached.insert(idx, svg);
                                }
                            }
                            let mut cursor = 0usize;
                            let html = pumice_core::slice_to_html_with_math(
                                &bg_text,
                                bg_range,
                                opts,
                                |_, _, _| {
                                    let idx = cursor;
                                    cursor += 1;
                                    cached.get(&idx).cloned()
                                },
                            );
                            _ = weak.update(cx, |_, cx| {
                                if !html.is_empty() {
                                    cx.write_to_clipboard(ClipboardItem::new_string(html));
                                    cx.emit(EditorEvent::Notice(
                                        "已复制为 HTML 代码（含公式 SVG）".into(),
                                    ));
                                }
                            });
                        })
                        .detach();
                        return;
                    }
                } else {
                    pumice_core::slice_to_html(&text, range, self.markdown_options)
                }
            }
        };

        if !output.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(output));
        }
        self.editor.focus.focus(window);
    }

    pub(in super::super) fn paste_from_toolbar(
        &mut self,
        plain: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        let sel_range = self.editor.selection.range();
        if let Some(table_range) = self.single_table_for_range(&sel_range)
            && self.active_cell_span_containing(&sel_range).is_none()
        {
            if let Some(text) = cx.read_from_clipboard().and_then(|data| data.text()) {
                let is_tsv = !plain
                    && (text.contains('\t')
                        || (text.contains('\n')
                            && pumice_core::Table::from_tsv(&text, "\n").is_some()));
                if is_tsv && self.table.selected.is_some() {
                    let _ = table::grid_paste_text(self, plain, window, cx);
                } else {
                    self.replace_selection_in_single_table(table_range, sel_range, &text, cx);
                }
            }
            self.editor.focus.focus(window);
            return;
        }
        if !self.editor.source
            && self.table.selected.is_some()
            && table::grid_paste_text(self, plain, window, cx)
        {
            return;
        }
        if plain {
            if let Some(text) = cx.read_from_clipboard().and_then(|data| data.text()) {
                self.paste_plain_text(&text, cx);
            }
        } else {
            self.clipboard_paste(cx);
        }
        self.editor.focus.focus(window);
    }

    /// 按纯文本模式粘贴（跳过 URL 建链、TSV 转表与图片提取），在实时模式下仍执行清洗、容器前缀补齐与围栏升级。
    pub fn paste_plain_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        let sel_range = self.editor.selection.range();
        if self.editor.source || self.editor.is_large_plain_mode() {
            self.replace(sel_range, text, cx);
            return;
        }
        if self.collapsed_html_selection_edit(&sel_range).is_some() {
            self.replace(sel_range, text, cx);
            self.sync_wrapped_source_edits(false);
            return;
        }
        let doc = self.editor.doc.snapshot().to_string();
        let owned_md;
        let md = if self.editor.parsed_generation == self.editor.generation
            && self.editor.parsed_revision == self.editor.doc.revision()
        {
            &self.editor.parsed
        } else if doc.len() <= SYNC_PARSE_LIMIT {
            owned_md = Markdown::parse_live(
                &doc,
                self.markdown_options,
                self.editing_guard_line,
            );
            &owned_md
        } else {
            &self.editor.parsed
        };
        let plan = pumice_core::plan_paste_with_context(
            &doc,
            self.editor.selection,
            md,
            text,
            pumice_core::PasteMode::Plain,
            self.effective_edit_options(),
        );
        self.apply_plan(plan, cx);
        if !self.table.is_active() {
            self.normalize_live_caret();
        }
        self.sync_wrapped_source_edits(false);
    }

    pub(in super::super) fn clipboard_paste(&mut self, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        let payload = crate::ui::clipboard::read_clipboard_payload().or_else(|| {
            cx.read_from_clipboard().and_then(|data| {
                if let Some(ClipboardEntry::Image(image)) = data
                    .entries()
                    .iter()
                    .find(|entry| matches!(entry, ClipboardEntry::Image(_)))
                {
                    Some(crate::ui::clipboard::ClipboardPayload::Image {
                        bytes: image.bytes().to_vec(),
                        extension: "png",
                        html: None,
                    })
                } else {
                    data.text().map(crate::ui::clipboard::ClipboardPayload::Text)
                }
            })
        });
        let Some(payload) = payload else {
            return;
        };

        let sel_range = self.editor.selection.range();
        let in_table_cell = !self.editor.source
            && (self.active_cell_span_containing(&sel_range).is_some()
                || self.single_table_for_range(&sel_range).is_some());

        let doc_opt = (!self.editor.source && !in_table_cell)
            .then(|| self.editor.doc.snapshot().to_string());
        let owned_md: Option<Markdown> = doc_opt.as_deref().and_then(|doc| {
            let up_to_date = self.editor.parsed_generation == self.editor.generation
                && self.editor.parsed_revision == self.editor.doc.revision();
            (!up_to_date && doc.len() <= SYNC_PARSE_LIMIT).then(|| {
                Markdown::parse_live(doc, self.markdown_options, self.editing_guard_line)
            })
        });
        let md_opt: Option<&Markdown> = doc_opt
            .as_deref()
            .map(|_| owned_md.as_ref().unwrap_or(&self.editor.parsed));
        let (in_front_matter, in_inline_code_or_math, in_table, in_literal) =
            if let (Some(doc), Some(md)) = (doc_opt.as_deref(), md_opt) {
                let at = self.editor.selection.head.min(doc.len());
                let fm = md.front_matter.as_ref().is_some_and(|span| span.contains(&at));
                let inline_cm = pumice_core::is_in_inline_code_or_math(doc, md, at);
                let table = md
                    .tables
                    .iter()
                    .any(|t| pumice_core::span_contains_caret(doc, t, at));
                let literal = pumice_core::is_in_literal_or_hr(doc, md, at);
                (fm, inline_cm, table, literal)
            } else {
                (false, false, false, false)
            };
        let is_live_prose = !self.editor.source
            && !in_front_matter
            && !in_table_cell
            && !in_inline_code_or_math
            && !in_table
            && !in_literal;

        let text = match payload {
            crate::ui::clipboard::ClipboardPayload::Files(paths) => {
                if is_live_prose {
                    cx.emit(EditorEvent::PasteFiles(paths));
                }
                return;
            }
            crate::ui::clipboard::ClipboardPayload::Image {
                bytes, extension, ..
            } => {
                if is_live_prose {
                    cx.emit(EditorEvent::PasteImageBytes { bytes, extension });
                }
                return;
            }
            crate::ui::clipboard::ClipboardPayload::Html { html, plain } => {
                if is_live_prose && html.fragment.to_ascii_lowercase().contains("<img") {
                    cx.emit(EditorEvent::PasteRichHtml {
                        html_fragment: html.fragment,
                        source_url: html.source_url,
                        plain,
                    });
                    return;
                }
                let Some(plain) = plain else {
                    return;
                };
                plain
            }
            crate::ui::clipboard::ClipboardPayload::Text(text) => text,
        };

        if self.editor.source || self.editor.is_large_plain_mode() {
            self.replace(sel_range, &text, cx);
            return;
        }
        if let Some(span) = self.active_cell_span_containing(&sel_range) {
            let range = sel_range.start.clamp(span.start, span.end)
                ..sel_range.end.clamp(span.start, span.end);
            let prev = if range.start > span.start {
                self.editor.doc.slice(span.start..range.start)
            } else {
                String::new()
            };
            let clean = pumice_core::sanitize_clipboard_text(&text, true);
            let escaped = pumice_core::Table::escape_cell_input(&clean, &prev, true);
            let after = Selection::caret(range.start + escaped.len());
            self.replace_cell_span(range, &escaped, after, cx);
            return;
        }
        if let Some(table_range) = self.single_table_for_range(&sel_range)
            && self.active_cell_span_containing(&sel_range).is_none()
        {
            let clean = pumice_core::sanitize_clipboard_text(&text, true);
            self.replace_selection_in_single_table(table_range, sel_range, &clean, cx);
            return;
        }
        if self.collapsed_html_selection_edit(&sel_range).is_some() {
            let clean = pumice_core::sanitize_clipboard_text(&text, true);
            self.replace(sel_range, &clean, cx);
            self.sync_wrapped_source_edits(false);
            return;
        }
        let doc = doc_opt.unwrap_or_else(|| self.editor.doc.snapshot().to_string());
        let fallback_md;
        let md = match md_opt {
            Some(md) => md,
            None => {
                fallback_md = Markdown::parse_live(
                    &doc,
                    self.markdown_options,
                    self.editing_guard_line,
                );
                &fallback_md
            }
        };
        let skip_web = in_inline_code_or_math || in_literal || in_front_matter;
        let plan = pumice_core::plan_paste_with_context(
            &doc,
            self.editor.selection,
            md,
            &text,
            pumice_core::PasteMode::Rich,
            self.effective_edit_options(),
        );
        self.apply_plan(plan, cx);
        if !self.table.is_active() {
            self.normalize_live_caret();
        }
        self.sync_wrapped_source_edits(false);
        if !skip_web {
            let web_urls = super::export::extract_remote_image_targets(&text);
            if !web_urls.is_empty() {
                cx.emit(EditorEvent::WebImagesPasted(web_urls));
            }
        }
    }
}
