//! 文档增量解析、Markdown 开关热刷新与编辑后滚动防抖修正。

use std::time::Duration;

use gpui::*;
use pumice_core::{BlockTree, Markdown, count_doc_stats};

use super::{EditorEvent, EditorView, layout, state::SYNC_PARSE_LIMIT};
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
                if this.editor.doc.revision() == revision && this.editor.generation == generation {
                    let top = this.editor.top_offset();
                    let mut scroll = this.editor.list.logical_scroll_top();
                    this.editor.block_tree = parsed.3;
                    this.editor.reset_items();
                    scroll.item_ix = this.editor.item_at(top);
                    this.editor.list.scroll_to(scroll);
                    this.editor.parsed = parsed.0;
                    this.editor.outline = parsed.1.clone();
                    this.editor.stats = parsed.2;
                    this.editor.parsed_revision = revision;
                    this.editor.parsed_generation = generation;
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
            let top = self.top_offset_helper();
            let mut scroll = self.editor.list.logical_scroll_top();
            self.editor.block_tree = BlockTree::build_with_open_details(
                &text,
                &markdown,
                &pumice_core::blocks::BlockMetrics::default(),
                &self.editor.open_details,
            );
            self.editor.reset_items();
            scroll.item_ix = self.editor.item_at(top);
            self.editor.list.scroll_to(scroll);
            self.editor.parsed = markdown;
            self.editor.parsed_revision = self.editor.doc.revision();
            self.editor.parsed_generation = self.editor.generation;
            cx.emit(EditorEvent::OutlineChanged(outline));
        } else {
            self.editor.parsed_revision = u64::MAX;
            self.schedule_parse(cx);
        }
        cx.notify();
    }

    fn top_offset_helper(&self) -> usize {
        self.editor.top_offset()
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
        cx: &mut Context<Self>,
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
            super::state::diff_block_splice(&old_items, new_items, &anchor_range, 0);
        if (old_items.len() <= super::state::MEASURE_ALL_LIMIT)
            != (new_items.len() <= super::state::MEASURE_ALL_LIMIT)
        {
            let top = self.editor.top_offset();
            let prev = self.editor.list.logical_scroll_top();
            self.editor.list = super::state::EditorState::build_list(new_items.len(), cx);
            self.editor.list.scroll_to(ListOffset {
                item_ix: self.editor.item_at(top),
                offset_in_item: prev.offset_in_item,
            });
        } else {
            self.editor.list.splice(old_splice, new_count);
        }
    }
}
