//! 文档增量解析、Markdown 开关热刷新与编辑后滚动防抖修正。

use std::time::Duration;

use gpui::*;
use pumice_core::{BlockTree, Markdown, count_doc_stats};

use super::{
    EditorEvent, EditorView, layout,
    state::{EditorState, SYNC_PARSE_LIMIT, diff_block_splice},
};
use crate::features::outline::Entry as OutlineEntry;

impl EditorView {
    pub fn schedule_parse(&mut self, cx: &mut Context<Self>) {
        if self.editor.parsing || self.editor.parsed_revision == self.editor.doc.revision() {
            return;
        }
        self.editor.queued = Some(cx.spawn(async move |entity, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
            let snapshot = entity
                .update(cx, |this, _| {
                    this.editor.parsing = true;
                    (
                        this.editor.doc.snapshot(),
                        this.editor.doc.revision(),
                        this.editor.generation,
                        this.markdown_options,
                        this.editor.open_details.clone(),
                    )
                })
                .ok();
            let Some((snapshot, revision, generation, options, open_details)) = snapshot else {
                return;
            };
            let parsed = cx
                .background_executor()
                .spawn(async move {
                    let text = snapshot.to_string();
                    let markdown = Markdown::parse_with(&text, options);
                    let outline = markdown
                        .headings
                        .iter()
                        .map(|heading| OutlineEntry {
                            level: heading.level,
                            title: heading.title.clone(),
                            start: heading.range.start,
                        })
                        .collect::<Vec<_>>();
                    let stats = count_doc_stats(&text, options);
                    let tree = BlockTree::build_with_open_details(
                        &text,
                        &markdown,
                        &pumice_core::blocks::BlockMetrics::default(),
                        &open_details,
                    );
                    (markdown, outline, stats, tree)
                })
                .await;
            let _ = entity.update(cx, |this, cx| {
                this.editor.parsing = false;
                if this.editor.doc.revision() == revision
                    && this.editor.generation == generation
                    && this.markdown_options == options
                {
                    let anchor = this.capture_viewport_anchor();
                    this.editor.parsed = parsed.0;
                    this.editor.outline = parsed.1.clone();
                    this.editor.stats = parsed.2;
                    this.editor.parsed_revision = revision;
                    this.editor.parsed_generation = generation;
                    this.last_outline_sync = None;
                    let old_items = std::mem::take(&mut this.editor.block_tree.items);
                    this.editor.block_tree = parsed.3;
                    if !this.editor.source {
                        let new_len = this.editor.block_tree.items.len();
                        let (old_splice, new_count) =
                            diff_block_splice(&old_items, &this.editor.block_tree.items, &(0..0), 0);
                        let width = this.fallback_content_width();
                        let new_estimates: Vec<f32> = (old_splice.start
                            ..old_splice.start + new_count)
                            .map(|ix| this.estimate_item_height(ix, width))
                            .collect();
                        if old_splice == (0..old_items.len()) && new_count == new_len {
                            this.rebuild_height_table(width);
                            this.editor.list = EditorState::build_list_mode(
                                new_len,
                                this.editor.is_tier1_full_measure(),
                                cx,
                            );
                        } else {
                            this.editor.heights.splice(old_splice.clone(), new_estimates);
                            this.editor.list.splice(old_splice, new_count);
                        }
                    } else {
                        this.rebuild_height_table(this.fallback_content_width());
                    }
                    this.editor.last_scroll_probe = None;
                    this.restore_viewport_anchor(anchor);
                    this.spawn_all_picture_probes(cx);
                    cx.emit(EditorEvent::OutlineChanged(parsed.1));
                    cx.notify();
                } else {
                    this.schedule_parse(cx);
                }
            });
        }));
    }

    /// 切换 Markdown 偏好开关后立即清理缓存并重解析当前文档。
    pub fn apply_markdown_settings(
        &mut self,
        options: pumice_core::MarkdownOptions,
        cx: &mut Context<Self>,
    ) {
        self.markdown_options = options;
        self.editor.clear_shape_cache();
        let len = self.editor.doc.len();
        if len <= SYNC_PARSE_LIMIT {
            let text = self.editor.doc.snapshot().to_string();
            let markdown = Markdown::parse_with(&text, options);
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
            self.editor.stats = count_doc_stats(&text, options);
            let anchor = self.capture_viewport_anchor();
            self.editor.parsed = markdown;
            self.editor.parsed_revision = self.editor.doc.revision();
            self.editor.parsed_generation = self.editor.generation;
            self.editor.block_tree = BlockTree::build_with_open_details(
                &text,
                &self.editor.parsed,
                &pumice_core::blocks::BlockMetrics::default(),
                &self.editor.open_details,
            );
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

    pub(super) fn sync_parse_after_edit(&mut self, cx: &mut Context<Self>) {
        if self.editor.parsed_generation != self.editor.generation {
            return;
        }
        let options = self.markdown_options;
        let len = self.editor.doc.len();
        if len <= SYNC_PARSE_LIMIT {
            let text = self.editor.doc.snapshot().to_string();
            let markdown = Markdown::parse_with(&text, options);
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
            self.editor.stats = count_doc_stats(&text, options);
            self.editor.parsed = markdown;
            self.editor.parsed_revision = self.editor.doc.revision();
            cx.emit(EditorEvent::OutlineChanged(outline));
            return;
        }
        let head = self.editor.selection.head;
        let line = self.editor.doc.line_at(head);
        let Some(block) = self
            .editor
            .analysis()
            .and_then(|syntax| syntax.blocks_at_line(line).last())
        else {
            return;
        };
        let (first_line, last_line) = (block.first_line, block.last_line);
        let start = self.editor.doc.line_start(first_line);
        let end = (self.editor.doc.line_end(last_line) + 1).min(len);
        if start >= end || end - start > SYNC_PARSE_LIMIT {
            return;
        }
        let slice = self.editor.doc.slice(start..end);
        self.editor
            .parsed
            .merge_block_with(&slice, start..end, first_line, options);
    }

    pub(super) fn anchor_scroll_after_edit(&mut self, before_pad: f32, cx: &mut Context<Self>) {
        if self.editor.source {
            return;
        }
        let scroll = self.editor.list.logical_scroll_top();
        let tree = self.editor.tree();
        let edited_item = tree.item_for_offset(self.editor.selection.head);
        if edited_item > scroll.item_ix {
            return;
        }
        let after_pad = tree
            .items
            .get(edited_item)
            .map_or(0., |block| block.gap_before);
        let delta = after_pad - before_pad;
        if delta.abs() < 0.5 {
            return;
        }
        let layouts = self.editor.layouts.clone();
        let (item_ix, offset) = layout::shift_scroll(
            scroll.item_ix,
            f32::from(scroll.offset_in_item),
            delta,
            &|row: usize| {
                layouts
                    .borrow()
                    .get(&if self.editor.source {
                        self.editor
                            .rows
                            .range(
                                &self.editor.doc,
                                row.min(self.editor.rows.count(&self.editor.doc).saturating_sub(1)),
                            )
                            .1
                            .start
                    } else {
                        self.editor.tree().items.get(row)?.range.start
                    })
                    .map(|geometry| f32::from(geometry.bounds.size.height))
            },
        );
        self.editor.list.scroll_to(ListOffset {
            item_ix,
            offset_in_item: px(offset),
        });
        cx.notify();
    }

    /// 切换详情块展开态后局部重算块树并通过 `diff_block_splice` 增量更新虚拟列表。
    pub(super) fn rebuild_block_tree_after_details(
        &mut self,
        details_start: usize,
        _cx: &mut Context<Self>,
    ) {
        if self.editor.source {
            return;
        }
        let old_items = std::mem::take(&mut self.editor.block_tree.items);
        let text = self.editor.doc.snapshot().to_string();
        self.editor.block_tree = BlockTree::build_with_open_details(
            &text,
            &self.editor.parsed,
            &pumice_core::blocks::BlockMetrics::default(),
            &self.editor.open_details,
        );
        let new_items = &self.editor.block_tree.items;
        let anchor_range = details_start..details_start;
        let (old_splice, new_count) =
            diff_block_splice(&old_items, new_items, &anchor_range, 0);
        let width = self.fallback_content_width();
        let new_estimates: Vec<f32> = (old_splice.start..old_splice.start + new_count)
            .map(|ix| self.estimate_item_height(ix, width))
            .collect();
        self.editor.heights.splice(old_splice.clone(), new_estimates);
        self.editor.list.splice(old_splice, new_count);
    }
}
