//! 文档增量解析、Markdown 开关热刷新与编辑后滚动防抖修正。

use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use gpui::*;
use pumice_core::{
    BlockTree, EditOptions, Markdown, blocks::BlockMetrics, count_doc_stats_from_markdown,
    needs_editing_line_guard,
};

use super::{
    EditorEvent, EditorView,
    state::{EditorState, FAST_OPEN_BYTES, SYNC_PARSE_LIMIT, diff_block_splice},
};
use crate::features::outline::Entry as OutlineEntry;

impl EditorView {
    /// 源码模式切回实时模式前同步解析结果与块树，返回是否更新了语法树或需要异步补全。
    pub(super) fn sync_block_tree_for_live(&mut self) -> super::state::LiveSyncOutcome {
        let metrics = self.scale.block_metrics();
        let large_plain = self.editor.is_large_plain_mode();
        super::state::sync_block_tree_for_live_mode(
            &self.editor.doc,
            self.editor.generation,
            self.markdown_options,
            &metrics,
            &self.editor.open_details,
            self.editor.soft_break_line,
            large_plain,
            &mut self.editor.parsed,
            &mut self.editor.parsed_revision,
            &mut self.editor.parsed_generation,
            &mut self.editor.outline,
            &mut self.editor.stats,
            &mut self.editor.block_tree,
            &mut self.editor.block_tree_generation,
            &mut self.editor.block_tree_revision,
            &mut self.editor.block_tree_parsed_revision,
        )
    }

    pub fn schedule_parse(&mut self, cx: &mut Context<Self>) {
        if self.editor.parsed_revision == self.editor.doc.revision()
            && (self.editor.source
                || self.editor.is_large_plain_mode()
                || self.editor.block_tree_synced())
        {
            return;
        }
        // 新编辑到来时主动标记旧后台任务取消，减少连续输入期间的无用全量解析开销。
        self.editor.parse_cancel.store(true, Ordering::Relaxed);
        if self.editor.parsing {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.editor.parse_cancel = cancel.clone();
        let large_plain = self.editor.is_large_plain_mode();
        let debounce_ms = if self.editor.doc.len() <= FAST_OPEN_BYTES {
            50
        } else {
            150
        };
        self.editor.queued = Some(cx.spawn(async move |entity, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(debounce_ms))
                .await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            if large_plain {
                let snapshot = entity
                    .update(cx, |this, _| {
                        this.editor.parsing = true;
                        (
                            this.editor.doc.snapshot(),
                            this.editor.doc.revision(),
                            this.editor.generation,
                        )
                    })
                    .ok();
                let Some((snapshot, revision, generation)) = snapshot else {
                    return;
                };
                let stats = cx
                    .background_executor()
                    .spawn(async move {
                        let text = snapshot.to_string();
                        pumice_core::count_plain_stats(&text)
                    })
                    .await;
                let _ = entity.update(cx, |this, cx| {
                    this.editor.parsing = false;
                    if this.editor.doc.revision() == revision
                        && this.editor.generation == generation
                    {
                        this.editor.stats = stats;
                        this.editor.parsed_revision = revision;
                        cx.notify();
                    } else {
                        this.schedule_parse(cx);
                    }
                });
                return;
            }
            let snapshot = entity
                .update(cx, |this, _| {
                    this.editor.parsing = true;
                    (
                        this.editor.doc.snapshot(),
                        this.editor.doc.revision(),
                        this.editor.generation,
                        this.markdown_options,
                        (!this.editor.source)
                            .then_some(this.editing_guard_line)
                            .flatten(),
                        this.editor.open_details.clone(),
                        this.scale.block_metrics(),
                        (!this.editor.source)
                            .then_some(this.editor.soft_break_line)
                            .flatten(),
                    )
                })
                .ok();
            let Some((
                snapshot,
                revision,
                generation,
                options,
                guard_line,
                open_details,
                block_metrics,
                soft_break_line,
            )) = snapshot
            else {
                return;
            };
            let bg_cancel = cancel.clone();
            let parsed = cx
                .background_executor()
                .spawn(async move {
                    if bg_cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    let text = snapshot.to_string();
                    let markdown = Markdown::parse_live(&text, options, guard_line);
                    if bg_cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    let outline = markdown
                        .headings
                        .iter()
                        .map(|heading| OutlineEntry {
                            level: heading.level,
                            title: heading.title.clone(),
                            start: heading.range.start,
                        })
                        .collect::<Vec<_>>();
                    let stats = count_doc_stats_from_markdown(&text, &markdown);
                    if bg_cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    let tree = BlockTree::build_with_active_blank(
                        &text,
                        &markdown,
                        &block_metrics,
                        &open_details,
                        soft_break_line,
                    );
                    Some((markdown, outline, stats, tree, open_details))
                })
                .await;
            let _ = entity.update(cx, |this, cx| {
                this.editor.parsing = false;
                let Some(parsed) = parsed else {
                    this.schedule_parse(cx);
                    return;
                };
                let current_guard = (!this.editor.source)
                    .then_some(this.editing_guard_line)
                    .flatten();
                if this.editor.doc.revision() == revision
                    && this.editor.generation == generation
                    && this.markdown_options == options
                    && current_guard == guard_line
                {
                    let anchor = this.capture_viewport_anchor();
                    let current_metrics = this.scale.block_metrics();
                    let current_soft_break = (!this.editor.source)
                        .then_some(this.editor.soft_break_line)
                        .flatten();
                    let next_tree = resolve_parsed_block_tree(
                        parsed.3,
                        &block_metrics,
                        &current_metrics,
                        soft_break_line,
                        current_soft_break,
                        &parsed.4,
                        &this.editor.open_details,
                        || {
                            let text = this.editor.doc.snapshot().to_string();
                            BlockTree::build_with_active_blank(
                                &text,
                                &parsed.0,
                                &current_metrics,
                                &this.editor.open_details,
                                current_soft_break,
                            )
                        },
                    );
                    let prev_math_index = this.editor.parsed.math_index.clone();
                    this.editor.parsed = parsed.0;
                    this.editor.outline = parsed.1.clone();
                    this.editor.stats = parsed.2;
                    this.editor.parsed_revision = revision;
                    this.editor.parsed_generation = generation;
                    this.last_outline_sync = None;
                    let old_items = std::mem::take(&mut this.editor.block_tree.items);
                    this.editor.block_tree = next_tree;
                    this.editor.mark_block_tree_synced();
                    let prev_scroll = this.editor.list.logical_scroll_top();
                    let mut touched_top_or_above = false;
                    if !this.editor.source {
                        let new_len = this.editor.block_tree.items.len();
                        let (old_splice, new_count) =
                            diff_block_splice(&old_items, &this.editor.block_tree.items, &(0..0), 0);
                        let width = this.fallback_content_width();
                        let new_estimates = this.estimate_splice_heights(
                            old_splice.start..old_splice.start + new_count,
                            width,
                        );
                        if old_splice == (0..old_items.len()) && new_count == new_len {
                            touched_top_or_above = true;
                            this.editor.heights =
                                super::state::HeightTable::from_estimates(new_estimates);
                            this.editor.list = EditorState::build_list_mode(
                                new_len,
                                this.editor.is_tier1_full_measure(),
                                cx,
                            );
                        } else {
                            touched_top_or_above = old_splice.start <= prev_scroll.item_ix;
                            this.editor.heights.splice(old_splice.clone(), new_estimates);
                            this.editor.list.splice(old_splice, new_count);
                        }
                    }
                    // 源码模式的高度表仅依赖 Rows，后台 Markdown 解析完成时不再误触全量 rebuild_height_table。
                    this.editor.last_scroll_probe = None;
                    if touched_top_or_above {
                        this.restore_viewport_anchor(anchor);
                    }
                    this.relayout_math_for_index_change(&prev_math_index, cx);
                    this.spawn_all_picture_probes(cx);
                    cx.emit(EditorEvent::OutlineChanged(parsed.1));
                    cx.notify();
                } else {
                    this.schedule_parse(cx);
                }
            });
        }));
    }

    /// 即时应用全部 Markdown 设置：
    /// 精细区分「需要重解析的解析选项」与「仅需清缓存/重排的视觉选项」，避免无关切换触发整篇重解析。
    pub fn apply_markdown_settings(
        &mut self,
        settings: pumice_storage::MarkdownSettings,
        options: pumice_core::MarkdownOptions,
        edit_options: EditOptions,
        cx: &mut Context<Self>,
    ) {
        let prev_opts = self.markdown_options;
        let prev_cfg = &self.markdown_settings;

        let need_reparse = prev_opts.auto_link != options.auto_link
            || prev_opts.highlight != options.highlight
            || prev_opts.superscript != options.superscript
            || prev_opts.subscript != options.subscript
            || prev_opts.alert != options.alert
            || prev_opts.inline_math != options.inline_math
            || prev_opts.latex_delimiters != options.latex_delimiters
            || prev_opts.code_block_math != options.code_block_math
            || prev_opts.legacy_inline_math != options.legacy_inline_math
            || prev_opts.auto_numbering != options.auto_numbering
            || prev_opts.allow_physics_conflict != options.allow_physics_conflict;

        let mermaid_theme_changed = prev_cfg.mermaid_theme != settings.mermaid_theme;
        let need_relayout = prev_opts.diagram != options.diagram
            || mermaid_theme_changed
            || prev_cfg.show_code_line_numbers != settings.show_code_line_numbers
            || prev_cfg.code_line_wrapping != settings.code_line_wrapping
            || prev_cfg.code_indent_size != settings.code_indent_size
            || prev_cfg.indent_first_line != settings.indent_first_line
            || prev_cfg.show_br_tags != settings.show_br_tags
            || prev_cfg.ignore_line_break != settings.ignore_line_break;

        self.edit_options = edit_options;
        if self.markdown_settings == settings && self.markdown_options == options {
            cx.notify();
            return;
        }
        self.markdown_settings = settings;
        self.markdown_options = options;

        if !self.markdown_options.diagram {
            self.diagram.edit = None;
            self.sync_source_reveals_for(super::source_reveal::RevealKind::Mermaid, None);
        }
        if mermaid_theme_changed {
            self.diagram.previews.borrow_mut().clear();
        }
        if self.markdown_settings.code_line_wrapping {
            self.code_scroll.scroll_x.borrow_mut().clear();
            self.code_scroll.content_w.borrow_mut().clear();
            self.code_scroll.viewport_w.borrow_mut().clear();
        }

        if !need_reparse {
            if need_relayout {
                let anchor = self.capture_viewport_anchor();
                self.editor.clear_shape_cache();
                self.rebuild_height_table(self.fallback_content_width());
                self.editor.last_scroll_probe = None;
                self.editor.list = EditorState::build_list_mode(
                    self.editor.list_len(),
                    self.editor.is_tier1_full_measure(),
                    cx,
                );
                self.restore_viewport_anchor(anchor);
            }
            cx.notify();
            return;
        }

        self.editor.clear_shape_cache();
        let guard_line = (!self.editor.source)
            .then_some(self.editing_guard_line)
            .flatten();
        let len = self.editor.doc.len();
        if len <= SYNC_PARSE_LIMIT {
            let text = self.editor.doc.snapshot().to_string();
            let markdown = Markdown::parse_live(&text, options, guard_line);
            let outline: Vec<OutlineEntry> = markdown
                .headings
                .iter()
                .map(|heading| OutlineEntry {
                    level: heading.level,
                    title: heading.title.clone(),
                    start: heading.range.start,
                })
                .collect();
            self.editor.outline = outline.clone();
            self.editor.stats = count_doc_stats_from_markdown(&text, &markdown);
            let anchor = self.capture_viewport_anchor();
            self.editor.parsed = markdown;
            self.editor.parsed_revision = self.editor.doc.revision();
            self.editor.parsed_generation = self.editor.generation;
            let block_metrics = self.scale.block_metrics();
            self.editor.block_tree = BlockTree::build_with_active_blank(
                &text,
                &self.editor.parsed,
                &block_metrics,
                &self.editor.open_details,
                self.editor.soft_break_line,
            );
            self.editor.mark_block_tree_synced();
            self.rebuild_height_table(self.fallback_content_width());
            self.editor.last_scroll_probe = None;
            self.editor.list = EditorState::build_list_mode(
                self.editor.list_len(),
                self.editor.is_tier1_full_measure(),
                cx,
            );
            self.restore_viewport_anchor(anchor);
            self.spawn_all_picture_probes(cx);
            self.last_outline_sync = None;
            cx.emit(EditorEvent::OutlineChanged(outline));
        } else {
            self.editor.parsed_revision = u64::MAX;
            self.schedule_parse(cx);
        }
        cx.notify();
    }

    /// 计算当前光标所在行是否需要启用编辑行守护（未提交围栏 / 孤立 `$$` / Setext 候选行）。
    pub(super) fn compute_editing_guard_line(&self) -> Option<usize> {
        if self.editor.source || !self.editor.selection.range().is_empty() {
            return None;
        }
        let doc = &self.editor.doc;
        let line = doc.line_at(self.editor.selection.head);
        let cur = doc.slice(doc.line_start(line)..doc.line_end(line));
        let prev = line
            .checked_sub(1)
            .map(|p| doc.slice(doc.line_start(p)..doc.line_end(p)));
        needs_editing_line_guard(prev.as_deref(), &cur)
            .then_some(line)
            .or_else(|| self.is_trailing_indented_code_guard_line(line).then_some(line))
    }

    /// 判断当前行是否为紧接在缩进代码块末尾的纯缩进空续行（如 `    `、`>     `、`      `）。
    fn is_trailing_indented_code_guard_line(&self, line: usize) -> bool {
        if line == 0 {
            return false;
        }
        let doc = &self.editor.doc;
        let Some(syntax) = self.editor.analysis() else {
            return false;
        };
        let cur = doc.slice(doc.line_start(line)..doc.line_end(line));
        let cur_ws_only = cur
            .bytes()
            .all(|b| matches!(b, b' ' | b'\t' | b'>'));
        if !cur_ws_only {
            return false;
        }
        // 向上跳过中间纯空行/纯引用空行/纯缩进空行，定位最近的非空锚点行。
        let mut scan = line;
        let anchor_line = loop {
            if scan == 0 {
                return false;
            }
            scan -= 1;
            let s = doc.slice(doc.line_start(scan)..doc.line_end(scan));
            if !s.bytes().all(|b| matches!(b, b' ' | b'\t' | b'>')) {
                break scan;
            }
        };
        let a_start = doc.line_start(anchor_line);
        let a_end = doc.line_end(anchor_line);
        let Some(cb) = syntax
            .code_block_at(a_start)
            .or_else(|| syntax.code_block_at(a_end.saturating_sub(1).max(a_start)))
            .filter(|b| !b.fenced)
        else {
            return false;
        };
        let cb_first_line = doc.line_at(cb.range.start);
        let cb_first_start = doc.line_start(cb_first_line);
        let cb_first_end = doc.line_end(cb_first_line);
        let open_prefix_end = if cb.range.start > cb_first_start {
            cb.range.start
        } else {
            syntax.code_line_content_start(cb, cb_first_start, cb_first_end)
        };
        let open_prefix = doc.slice(cb_first_start..open_prefix_end.min(cb_first_end));
        let quote_depth = open_prefix.bytes().filter(|&b| b == b'>').count();
        let target_col = pumice_core::list::indent_columns_cm(&open_prefix).max(4);
        let cur_quotes = cur.bytes().filter(|&b| b == b'>').count();
        cur_quotes == quote_depth && pumice_core::list::indent_columns_cm(&cur) >= target_col
    }

    /// 光标通过方向键或点击离开被守护编辑行或临时软换行空续行时，同步活跃空续行状态并轻量收敛块树（不修改文档）。
    pub(super) fn sync_editing_guard_on_cursor_move(&mut self, cx: &mut Context<Self>) {
        let cur_line = self.editor.doc.line_at(self.editor.selection.head);
        let next_sb = if self.editor.source {
            None
        } else if self.editor.soft_break_line == Some(cur_line)
            && Self::line_is_soft_break_blank(&self.editor.doc, cur_line)
        {
            Some(cur_line)
        } else if self.editor.selection.range().is_empty()
            && self.is_owned_indented_list_blank_line(cur_line)
            && super::layout::is_live_hidden_line(
                self.editor.analysis(),
                &self.editor.doc,
                cur_line,
            )
        {
            Some(cur_line)
        } else {
            None
        };
        if next_sb != self.editor.soft_break_line {
            let changed_line = self.editor.soft_break_line.or(next_sb).unwrap_or(cur_line);
            self.editor.soft_break_line = next_sb;
            if !self.editor.source && self.editor.is_large_plain_mode() {
                // 大文档只更新受影响的空行段，避免重建全文。
                let prev_scroll = self.editor.list.logical_scroll_top();
                let prev_top_offset = self.editor.top_offset();
                let (old_splice, new_count) = self.editor.block_tree.splice_plain_lines(
                    changed_line,
                    changed_line,
                    &self.editor.doc,
                    changed_line,
                    0,
                    0,
                    &self.scale.block_metrics(),
                    self.editor.soft_break_line,
                );
                self.splice_list_preserving_top(
                    old_splice,
                    new_count,
                    false,
                    prev_scroll,
                    prev_top_offset,
                    self.editor.selection.head,
                );
            } else if !self.editor.source {
                let anchor = self
                    .editor
                    .doc
                    .line_start(changed_line.min(self.editor.doc.line_count().saturating_sub(1)));
                self.rebuild_block_tree_after_details(anchor, cx);
            }
        }
        let Some(guard_line) = self.editing_guard_line else {
            return;
        };
        if self.editor.source || cur_line != guard_line {
            self.editing_guard_line = None;
            if !self.editor.source {
                self.reparse_after_guard_change(guard_line, cx);
            }
        }
    }

    /// 清除编辑行守护后增量重解析并 `diff_block_splice` 更新虚拟列表，保持视口稳定。
    pub(super) fn reparse_after_guard_change(
        &mut self,
        prev_guard_line: usize,
        cx: &mut Context<Self>,
    ) {
        if self.editor.parsed_generation != self.editor.generation {
            return;
        }
        self.editor.clear_shape_cache();
        let len = self.editor.doc.len();
        if len > SYNC_PARSE_LIMIT {
            self.editor.parsed_revision = u64::MAX;
            self.schedule_parse(cx);
            return;
        }
        // 在旧块树和虚拟列表索引仍一致时记录视口位置。
        let prev_scroll = self.editor.list.logical_scroll_top();
        let anchor = self.capture_viewport_anchor();
        let options = self.markdown_options;
        let text = self.editor.doc.snapshot().to_string();
        let markdown = Markdown::parse_live(&text, options, self.editing_guard_line);
        let outline: Vec<OutlineEntry> = markdown
            .headings
            .iter()
            .map(|heading| OutlineEntry {
                level: heading.level,
                title: heading.title.clone(),
                start: heading.range.start,
            })
            .collect();
        self.editor.outline = outline.clone();
        self.editor.stats = count_doc_stats_from_markdown(&text, &markdown);
        let prev_math_index = self.editor.parsed.math_index.clone();
        self.editor.parsed = markdown;
        self.editor.parsed_revision = self.editor.doc.revision();
        let old_items = std::mem::take(&mut self.editor.block_tree.items);
        let block_metrics = self.scale.block_metrics();
        self.editor.block_tree = BlockTree::build_with_active_blank(
            &text,
            &self.editor.parsed,
            &block_metrics,
            &self.editor.open_details,
            self.editor.soft_break_line,
        );
        self.editor.mark_block_tree_synced();
        let clamped_line = prev_guard_line.min(self.editor.doc.line_count().saturating_sub(1));
        let guard_start = self
            .editor
            .doc
            .line_start(clamped_line.saturating_sub(1));
        let guard_end = self.editor.doc.line_end(clamped_line);
        let (old_splice, new_count) = diff_block_splice(
            &old_items,
            &self.editor.block_tree.items,
            &(guard_start..guard_end),
            guard_end - guard_start,
        );
        let width = self.fallback_content_width();
        let new_estimates: Vec<f32> = (old_splice.start..old_splice.start + new_count)
            .map(|ix| self.estimate_item_height(ix, width))
            .collect();
        let touches_top = old_splice.start <= prev_scroll.item_ix;
        self.editor.heights.splice(old_splice.clone(), new_estimates);
        self.editor.list.splice(old_splice, new_count);
        if touches_top {
            self.restore_viewport_anchor(anchor);
        }
        self.relayout_math_for_index_change(&prev_math_index, cx);
        cx.emit(EditorEvent::OutlineChanged(outline));
        cx.notify();
    }

    /// 同步执行编辑后的轻量解析或全量解析，返回变更前的公式索引供调用方在 `block_tree` 与高度表同步后再触发公式重排。
    pub(super) fn sync_parse_after_edit(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<pumice_core::MathDocIndex> {
        if self.editor.parsed_generation != self.editor.generation {
            return None;
        }
        let options = self.markdown_options;
        let guard_line = (!self.editor.source)
            .then_some(self.editing_guard_line)
            .flatten();
        let len = self.editor.doc.len();
        if len <= SYNC_PARSE_LIMIT {
            let text = self.editor.doc.snapshot().to_string();
            let markdown = Markdown::parse_live(&text, options, guard_line);
            let outline: Vec<OutlineEntry> = markdown
                .headings
                .iter()
                .map(|heading| OutlineEntry {
                    level: heading.level,
                    title: heading.title.clone(),
                    start: heading.range.start,
                })
                .collect();
            self.editor.outline = outline.clone();
            self.editor.stats = count_doc_stats_from_markdown(&text, &markdown);
            let prev_math_index = self.editor.parsed.math_index.clone();
            self.editor.parsed = markdown;
            self.editor.parsed_revision = self.editor.doc.revision();
            cx.emit(EditorEvent::OutlineChanged(outline));
            return Some(prev_math_index);
        }
        let head = self.editor.selection.head;
        let line = self.editor.doc.line_at(head);
        let Some(block) = self
            .editor
            .analysis()
            .and_then(|syntax| syntax.blocks_at_line(line).last())
        else {
            return None;
        };
        let (first_line, last_line) = (block.first_line, block.last_line);
        let start = self.editor.doc.line_start(first_line);
        let end = (self.editor.doc.line_end(last_line) + 1).min(len);
        if start >= end || end - start > SYNC_PARSE_LIMIT {
            return None;
        }
        let slice = self.editor.doc.slice(start..end);
        self.editor
            .parsed
            .merge_block_with(&slice, start..end, first_line, options);
        None
    }

    /// 判断指定 `<details>` 块起点是否被用户切换（与 HTML `open` 属性异或得展开态）。
    pub(super) fn is_details_toggled(&self, details_start: usize) -> bool {
        self.editor.is_details_toggled(details_start)
    }

    /// 切换指定 `<details>` 块展开/收起状态并同步增量更新虚拟列表。
    pub(super) fn toggle_details(&mut self, details_start: usize, cx: &mut Context<Self>) {
        if !self.editor.open_details.remove(&details_start) {
            self.editor.open_details.insert(details_start);
        }
        self.rebuild_block_tree_after_details(details_start, cx);
        cx.notify();
    }

    /// 切换详情块展开态后局部重算块树并通过 `diff_block_splice` 增量更新虚拟列表。
    pub(super) fn rebuild_block_tree_after_details(
        &mut self,
        details_start: usize,
        cx: &mut Context<Self>,
    ) {
        if self.editor.source {
            return;
        }
        let old_items = std::mem::take(&mut self.editor.block_tree.items);
        let text = self.editor.doc.snapshot().to_string();
        let block_metrics = self.scale.block_metrics();
        self.editor.block_tree = BlockTree::build_with_active_blank(
            &text,
            &self.editor.parsed,
            &block_metrics,
            &self.editor.open_details,
            self.editor.soft_break_line,
        );
        self.editor.mark_block_tree_synced();
        let new_items = &self.editor.block_tree.items;
        let anchor_line = self
            .editor
            .doc
            .line_at(details_start.min(self.editor.doc.len()));
        self.editor.layout_gap_anim = super::state::detect_layout_gap_anim(
            &old_items,
            new_items,
            anchor_line,
            0,
            self.scale.body_line(),
            self.editor.layout_gap_anim,
            std::time::Instant::now(),
        );
        let anchor_range = details_start..details_start;
        let (old_splice, new_count) =
            diff_block_splice(&old_items, new_items, &anchor_range, 0);
        let width = self.fallback_content_width();
        let new_estimates: Vec<f32> = (old_splice.start..old_splice.start + new_count)
            .map(|ix| self.estimate_item_height(ix, width))
            .collect();
        self.editor.heights.splice(old_splice.clone(), new_estimates);
        self.editor.list.splice(old_splice, new_count);
        if self.editor.layout_gap_anim.is_some() {
            cx.notify();
        }
    }
}

/// 校验后台解析产出的 `BlockTree` 是否仍与当前视图状态一致；
/// 若缩放指标、活跃软换行或 `<details>` 展开集合在解析期间发生变化，则按最新状态重建块树。
#[allow(clippy::too_many_arguments)]
fn resolve_parsed_block_tree(
    parsed_tree: BlockTree,
    snapshot_metrics: &BlockMetrics,
    current_metrics: &BlockMetrics,
    snapshot_soft_break: Option<usize>,
    current_soft_break: Option<usize>,
    snapshot_open_details: &BTreeSet<usize>,
    current_open_details: &BTreeSet<usize>,
    build_fresh: impl FnOnce() -> BlockTree,
) -> BlockTree {
    if current_metrics == snapshot_metrics
        && current_soft_break == snapshot_soft_break
        && current_open_details == snapshot_open_details
    {
        parsed_tree
    } else {
        build_fresh()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use pumice_core::{BlockTree, Markdown, MarkdownOptions, blocks::BlockMetrics};

    use super::resolve_parsed_block_tree;

    #[test]
    fn resolve_parsed_block_tree_reuses_when_view_state_unchanged() {
        let text = "<details>\n<summary>标题</summary>\n\n正文行\n</details>\n";
        let md = Markdown::parse_live(text, MarkdownOptions::default(), None);
        let metrics = BlockMetrics::default();
        let open = BTreeSet::new();
        let prebuilt = BlockTree::build_with_active_blank(text, &md, &metrics, &open, None);
        let expected_len = prebuilt.items.len();

        let mut rebuilt = false;
        let resolved = resolve_parsed_block_tree(
            prebuilt,
            &metrics,
            &metrics,
            None,
            None,
            &open,
            &open,
            || {
                rebuilt = true;
                BlockTree::build_with_active_blank(text, &md, &metrics, &open, None)
            },
        );
        assert!(!rebuilt);
        assert_eq!(resolved.items.len(), expected_len);
    }

    #[test]
    fn resolve_parsed_block_tree_rebuilds_when_open_details_toggled_in_flight() {
        let mut text = String::from("前段\n\n<details>\n<summary>标题</summary>\n\n");
        let details_start = text.find("<details>").unwrap();
        for i in 0..40 {
            text.push_str(&format!("子段 {i}\n\n"));
        }
        text.push_str("</details>\n\n后段\n");

        let md = Markdown::parse_live(&text, MarkdownOptions::default(), None);
        let metrics = BlockMetrics::default();
        let snapshot_open = BTreeSet::new();
        let stale_tree =
            BlockTree::build_with_active_blank(&text, &md, &metrics, &snapshot_open, None);
        let collapsed_len = stale_tree.items.len();

        let mut current_open = BTreeSet::new();
        current_open.insert(details_start);
        let expected_tree =
            BlockTree::build_with_active_blank(&text, &md, &metrics, &current_open, None);
        assert!(expected_tree.items.len() > collapsed_len);

        let mut rebuilt = false;
        let resolved = resolve_parsed_block_tree(
            stale_tree,
            &metrics,
            &metrics,
            None,
            None,
            &snapshot_open,
            &current_open,
            || {
                rebuilt = true;
                BlockTree::build_with_active_blank(&text, &md, &metrics, &current_open, None)
            },
        );
        assert!(rebuilt);
        assert_eq!(resolved.items.len(), expected_tree.items.len());
    }

    #[test]
    fn resolve_parsed_block_tree_rebuilds_when_metrics_or_soft_break_changed() {
        let text = "段落一\n\n段落二\n";
        let md = Markdown::parse_live(text, MarkdownOptions::default(), None);
        let metrics = BlockMetrics::default();
        let mut changed_metrics = metrics;
        changed_metrics.paragraph += 4.0;
        let open = BTreeSet::new();

        let prebuilt = BlockTree::build_with_active_blank(text, &md, &metrics, &open, None);
        let mut rebuilt_metrics = false;
        let _ = resolve_parsed_block_tree(
            prebuilt,
            &metrics,
            &changed_metrics,
            None,
            None,
            &open,
            &open,
            || {
                rebuilt_metrics = true;
                BlockTree::build_with_active_blank(text, &md, &changed_metrics, &open, None)
            },
        );
        assert!(rebuilt_metrics);

        let prebuilt = BlockTree::build_with_active_blank(text, &md, &metrics, &open, None);
        let mut rebuilt_soft_break = false;
        let _ = resolve_parsed_block_tree(
            prebuilt,
            &metrics,
            &metrics,
            None,
            Some(1),
            &open,
            &open,
            || {
                rebuilt_soft_break = true;
                BlockTree::build_with_active_blank(text, &md, &metrics, &open, Some(1))
            },
        );
        assert!(rebuilt_soft_break);
    }
}
