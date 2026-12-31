//! 编辑器生命周期管理：设置热应用、只读切换、文档重载、焦点闪烁、源码展开与 Esc 分层。

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use gpui::*;
use pumice_core::{BlockTree, EditOptions, Markdown, Selection};
use pumice_storage::{EditorSettings, PendingPicture};

use super::{
    EditorEvent, EditorView, code_block, picture, reveal, source_reveal,
    state::{self, EditorState, PrebuiltDocument},
};
use crate::features::{outline::Entry as OutlineEntry, table};
use crate::ui::theme::{ActiveTheme, EditorScale};

impl EditorView {    /// 即时应用编辑器设置（配对、缩进、Emoji 补全、即时渲染、复制行为、换行符、打字机/专注模式）。
    pub fn apply_editor_settings(
        &mut self,
        settings: EditorSettings,
        edit_options: EditOptions,
        cx: &mut Context<Self>,
    ) {
        let prev = self.editor_settings;
        self.editor_settings = settings;
        self.edit_options = edit_options;
        if !settings.enable_emoji_autocomplete {
            self.suggest.emoji.clear();
        }
        if !settings.focus_mode {
            self.typewriter.focus_scroll_suspended = false;
        }
        if prev.typewriter_mode != settings.typewriter_mode {
            if !self.readonly {
                let width = self.fallback_content_width();
                self.rebuild_height_table(width);
                if settings.typewriter_mode {
                    self.typewriter.pending_center = true;
                    self.typewriter.reveal_budget = 2;
                } else {
                    self.typewriter.pending_center = false;
                    self.typewriter.reveal_budget = 0;
                    self.typewriter.last_caret = None;
                }
            }
        } else if !settings.always_keep_caret_in_middle {
            self.typewriter.last_caret = None;
        }
        if prev.expand_simple_block != settings.expand_simple_block
            || prev.focus_mode != settings.focus_mode
            || prev.typewriter_mode != settings.typewriter_mode
        {
            self.editor.clear_shape_cache();
        }
        cx.notify();
    }

    /// 编辑器当前是否处于可编辑聚焦态（只读模式下恒为 `false`，禁止一切焦点展开与光标编辑）。

    /// 切换预览/只读模式（对齐 Typora 1.14.9 `freshLock`：进入时退出全部局部编辑态、暂停打字机留白与居中；退出时按原设置恢复）。
    pub fn set_readonly(&mut self, readonly: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.readonly == readonly {
            return;
        }
        self.readonly = readonly;
        self.typewriter.preview_focus_range = None;
        self.typewriter.focus_scroll_suspended = false;
        if readonly {
            self.clear_composition(cx);
            table::grid_leave(self, window, cx);
            code_block::cancel_lang_edit(self, window, cx);
            self.math.clear_edit_session();
            self.diagram.clear_edit_session();
            self.html.clear_edit_session(true);
            self.suggest.clear_all();
            self.picture.selected = None;
            self.editing_guard_line = None;
            self.editor.reveal_freeze = None;
            self.editor.expanded_inline = None;
            self.editor.caret_on = false;
            self.editor.text_drag = state::TextDrag::Idle;
            self.typewriter.enter_readonly();
            self.source_reveals.borrow_mut().clear();
        } else if self.editor_settings.typewriter_mode {
            self.typewriter.pending_center = true;
            self.typewriter.reveal_budget = 2;
        }
        if self.editor_settings.typewriter_mode {
            let width = self.fallback_content_width();
            self.rebuild_height_table(width);
        }
        self.editor.clear_shape_cache();
        cx.notify();
    }


    /// 文档加载前统一清理全部视图级与子功能级文档状态，消除 `load_document` 与 `load_prebuilt_document` 重复。
    pub(super) fn reset_view_for_document_load(
        &mut self,
        path: Option<PathBuf>,
        pending_pictures: Vec<PendingPicture>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_lightbox(window, cx);
        self.doc_path = path;
        self.pending_pictures = pending_pictures;
        self.hover_tip.reset_for_document();
        self.toc_cache.borrow_mut().take();
        *self.caret_slot.borrow_mut() = None;
        self.math.reset_for_document();
        self.diagram.reset_for_document();
        self.html.reset_for_document(window, cx);
        self.suggest.clear_all();
        self.readonly = false;
        let effective_tw = self.effective_typewriter_mode();
        self.typewriter.reset_for_document(effective_tw);
        self.editing_guard_line = None;
        self.source_reveals.borrow_mut().clear();
        self.last_outline_sync = None;
        self.picture.reset_for_document(window, cx);
        table::clear_grid_selection(self);
        self.table.clear_layout_caches();
        self.cell_layouts.borrow_mut().clear();
        self.cell_shapes.borrow_mut().clear();
        self.code_block.reset();
        self.code_block.clear_copied();
        self.hover.clear(true, Instant::now());
    }

    pub fn load_document(
        &mut self,
        path: Option<PathBuf>,
        pending_pictures: Vec<PendingPicture>,
        text: &str,
        recovered: bool,
        caret: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reset_view_for_document_load(path, pending_pictures, window, cx);
        let block_metrics = self.scale.block_metrics();
        self.editor
            .load(text, recovered, caret, self.markdown_options, &block_metrics);
        self.editor.measured_width_bits = None;
        self.editor.measured_dark = None;
        self.editor.measured_source = None;
        self.editor.measured_text_scale_bits = None;
        self.editor.measured_zoom_bits = None;
        self.editor.pending_anchor = None;
        self.editor.list = EditorState::build_list_mode(
            self.editor.list_len(),
            self.editor.is_tier1_full_measure(),
            cx,
        );
        self.rebuild_height_table(self.fallback_content_width());
        self.editor.reveal(caret);
        self.spawn_all_picture_probes(cx);
        self.schedule_parse(cx);
        let initial_outline: Vec<OutlineEntry> = self
            .editor
            .analysis()
            .map(|md| {
                md.headings
                    .iter()
                    .map(|h| OutlineEntry {
                        level: h.level,
                        title: h.title.clone(),
                        start: h.range.start,
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.editor.outline = initial_outline.clone();
        cx.emit(EditorEvent::OutlineChanged(initial_outline));
        if self.editor.focus.is_focused(window) {
            window.blur();
        }
        self.stop_blink(cx);
        cx.notify();
    }

    /// 载入后台线程已预解析完成的文档，避免切文件时主线程重复解析与建树。
    pub fn load_prebuilt_document(
        &mut self,
        path: Option<PathBuf>,
        pending_pictures: Vec<PendingPicture>,
        prebuilt: PrebuiltDocument,
        caret: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reset_view_for_document_load(path, pending_pictures, window, cx);
        let parsed_complete = prebuilt.parsed_complete;
        let prebuilt_width = prebuilt.initial_width;
        self.editor.load_prebuilt(prebuilt, caret);
        if self.scale != EditorScale::default() {
            let block_metrics = self.scale.block_metrics();
            let text = self.editor.doc.snapshot().to_string();
            if self.editor.parsed_revision == self.editor.doc.revision() {
                self.editor.block_tree = BlockTree::build_with_active_blank(
                    &text,
                    &self.editor.parsed,
                    &block_metrics,
                    &self.editor.open_details,
                    self.editor.soft_break_line,
                );
            } else {
                let prefix = (self.editor.parsed_generation == self.editor.generation).then(|| {
                    let cut = pumice_core::prefix_boundary(&text, state::SYNC_PARSE_LIMIT);
                    (&self.editor.parsed, cut)
                });
                self.editor.block_tree = BlockTree::build_fast_plain(
                    &text,
                    prefix,
                    &block_metrics,
                    &self.editor.open_details,
                );
            }
            self.editor.mark_block_tree_synced();
        }
        self.editor.measured_width_bits = None;
        self.editor.measured_dark = None;
        self.editor.measured_source = None;
        self.editor.measured_text_scale_bits = None;
        self.editor.measured_zoom_bits = None;
        self.editor.pending_anchor = None;
        self.editor.list = EditorState::build_list_mode(
            self.editor.list_len(),
            self.editor.is_tier1_full_measure(),
            cx,
        );
        let fallback_w = self.fallback_content_width();
        let can_reuse_heights = !self.editor.source
            && self.scale == EditorScale::default()
            && (fallback_w - prebuilt_width).abs() < 0.5
            && self.editor.parsed.pictures.is_empty()
            && self.editor.parsed.math.is_empty()
            && self.editor.parsed.html_blocks.is_empty()
            && !self.editor.parsed.code_blocks.iter().any(|c| {
                c.language
                    .as_deref()
                    .is_some_and(|l| l.eq_ignore_ascii_case("mermaid"))
            });
        if can_reuse_heights {
            self.editor.measured_width_bits = Some(prebuilt_width.to_bits());
            self.editor.measured_dark = Some(cx.theme().dark);
            self.editor.measured_source = Some(false);
            self.editor.measured_text_scale_bits = Some(self.scale.text_scale.to_bits());
            self.editor.measured_zoom_bits = Some(self.scale.zoom_scale.to_bits());
        } else {
            self.rebuild_height_table(fallback_w);
        }
        self.editor.reveal(caret);
        self.spawn_all_picture_probes(cx);
        if !parsed_complete {
            self.schedule_parse(cx);
        }
        let initial_outline = self.editor.outline.clone();
        cx.emit(EditorEvent::OutlineChanged(initial_outline));
        if self.editor.focus.is_focused(window) {
            window.blur();
        }
        self.stop_blink(cx);
        cx.notify();
    }

    pub fn set_document_path(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        self.doc_path = path;
        self.picture.clear_for_path_change();
        self.spawn_all_picture_probes(cx);
        cx.notify();
    }

    pub fn set_pending_pictures(&mut self, pictures: Vec<PendingPicture>, cx: &mut Context<Self>) {
        self.pending_pictures = pictures;
        cx.notify();
    }


    pub fn focus_view(&self, window: &mut Window) {
        self.editor.focus.focus(window);
    }

    pub fn start_blink(&mut self, cx: &mut Context<Self>) {
        self.editor.caret_on = true;
        self.caret_overlay
            .update(cx, |overlay, cx| overlay.start_blink(cx));
    }

    /// 窗口失活（切换至其他系统窗口）时仅暂停光标闪烁与拖选，保留展开的图片/公式/Mermaid/HTML 源码态，
    /// 避免 GPUI 失焦后仍保留 `window.focus` 导致鼠标回到窗口时重新从 0 触发展开动画。
    pub(super) fn pause_blink_for_inactive_window(&mut self, cx: &mut Context<Self>) {
        self.caret_overlay
            .update(cx, |overlay, cx| overlay.stop_blink(cx));
        self.end_text_drag();
        self.editor.caret_on = true;
        self.suggest.clear_all();
        cx.notify();
    }

    pub fn stop_blink(&mut self, cx: &mut Context<Self>) {
        if self.preserve_active_caret {
            // 右键菜单接管键盘焦点期间保持光标正常闪烁与全部编辑态、守卫行和源码展开。
            self.caret_overlay
                .update(cx, |overlay, cx| overlay.start_blink(cx));
            self.end_text_drag();
            self.editor.caret_on = true;
            self.suggest.clear_all();
            cx.notify();
            return;
        }
        self.caret_overlay
            .update(cx, |overlay, cx| overlay.stop_blink(cx));
        if self.editor.caret_reveal.is_some() {
            self.cancel_caret_scroll();
        }
        self.picture.deferred_caret_reveal = None;
        let active_picture = self.active_picture_start(true);
        self.end_text_drag();
        self.editor.caret_on = true;
        self.suggest.clear_all();
        if let Some(prev_guard) = self.editing_guard_line.take()
            && !self.editor.source
        {
            self.reparse_after_guard_change(prev_guard, cx);
        }
        // 失焦统一收起公式、Mermaid、HTML 与图片的编辑态，触发平滑收起动画并折叠回渲染结果；
        // 灯箱或右键/浮层菜单打开导致的失焦需保留编辑态与源码展开。
        if !self.editor.source && self.picture.lightbox.is_none() {
            if !self.preserve_active_selection {
                if let Some(pic_start) = active_picture {
                    let (picture_item, span_end_item) = self.picture_item_span(pic_start);
                    self.picture.selected = None;
                    self.picture.pending_expand_reveal = None;
                    self.picture.collapse_anchor =
                        Some(source_reveal::RevealAnchorIntent::AnchorPicture {
                            picture_item,
                            span_end_item,
                        });
                    self.sync_source_reveals_for(source_reveal::RevealKind::Picture, None);
                } else {
                    self.picture.selected = None;
                }
            }
            let had_diagram = self
                .diagram
                .edit
                .take()
                .or_else(|| self.mermaid_block_at(self.editor.selection.head).map(|b| b.range.start))
                .is_some();
            if had_diagram {
                self.sync_source_reveals_for(source_reveal::RevealKind::Mermaid, None);
            }
            let had_html = self
                .html
                .edit
                .take()
                .or_else(|| self.html_block_at(self.editor.selection.head).map(|b| b.range.start))
                .is_some();
            if had_html {
                self.sync_source_reveals_for(source_reveal::RevealKind::Html, None);
            }
            if let Some((kind, start)) = self.math.edit.take() {
                if kind == pumice_core::MathKind::Display {
                    self.sync_source_reveals_for(source_reveal::RevealKind::Math, None);
                } else {
                    self.relayout_math([start], cx);
                    return;
                }
            }
        }
        cx.notify();
    }

    /// 返回当前逻辑激活的块级公式起始偏移（仅实时模式且编辑器聚焦时有效）。
    pub(super) fn active_display_math_start(&self, focused: bool) -> Option<usize> {
        if self.editor.source || !focused {
            return None;
        }
        let (pumice_core::MathKind::Display, start) = self.math.edit? else {
            return None;
        };
        let formula = self.math_by_start(start)?;
        self.editing_math(&formula, true)
            .then_some(formula.range.start)
    }

    /// 返回当前逻辑激活的 Mermaid 块起始偏移（仅实时模式且编辑器聚焦时有效）。
    pub(super) fn active_mermaid_start(&self, focused: bool) -> Option<usize> {
        if self.editor.source || !focused {
            return None;
        }
        if let Some(start) = self.diagram.edit
            && let Some(block) = self.mermaid_block_by_start(start)
            && self.editing_diagram(block, true)
        {
            return Some(block.range.start);
        }
        let (_, selection) = self.editor.view();
        let block = self.mermaid_block_at(selection.head)?;
        self.editing_diagram(block, true).then_some(block.range.start)
    }

    /// 返回当前逻辑激活的 HTML 块起始偏移（仅实时模式且编辑器聚焦时有效）。
    pub(super) fn active_html_start(&self, focused: bool) -> Option<usize> {
        if self.editor.source || !focused {
            return None;
        }
        if let Some(start) = self.html.edit
            && let Some(block) = self.html_block_by_start(start)
            && self.editing_html(block, true)
        {
            return Some(block.range.start);
        }
        let (_, selection) = self.editor.view();
        let block = self.html_block_at(selection.head)?;
        self.editing_html(block, true).then_some(block.range.start)
    }

    /// 返回当前逻辑激活的图片起始偏移（覆盖块级与行内图片，供 `SourceRevealAnimator` 与收起逻辑共用）。
    pub(super) fn active_picture_start(&self, focused: bool) -> Option<usize> {
        if self.editor.source || !focused {
            return None;
        }
        let syntax = self.editor.view_syntax()?;
        let ctx = self.reveal_context(syntax, true);
        reveal::active_picture_start(&ctx, self.active_reveal_freeze())
    }

    /// 计算图片完整语法跨度对应的顶层列表项闭区间 `(first_item, last_item)`（覆盖超长行内图多页拆分）。
    pub(super) fn picture_item_span(&self, pic_start: usize) -> (usize, usize) {
        let first = self.editor.item_at(pic_start);
        let end_off = self
            .editor
            .view_syntax()
            .and_then(|s| s.pictures.iter().find(|p| p.range.start == pic_start))
            .map_or(pic_start, |p| p.range.end.saturating_sub(1).max(p.range.start));
        let last = self.editor.item_at(end_off).max(first);
        (first, last)
    }

    /// 显式退出指定图片的源码展开态（用于 `Esc` 或点击块级图片左右留白），原位锚定收起不跳屏。
    pub(super) fn dismiss_picture_edit(&mut self, start: usize, cx: &mut Context<Self>) {
        let (picture_item, span_end_item) = self.picture_item_span(start);
        self.end_text_drag();
        self.picture.selected = None;
        self.picture.dismissed = Some(start);
        self.picture.pending_expand_reveal = None;
        self.picture.deferred_caret_reveal = None;
        self.picture.collapse_anchor = Some(source_reveal::RevealAnchorIntent::AnchorPicture {
            picture_item,
            span_end_item,
        });
        self.sync_source_reveals_for(source_reveal::RevealKind::Picture, None);
        cx.notify();
    }

    /// 同步单类块的展开/收起目标态，供交互触发点在当帧即可建立动画起点。
    pub(super) fn sync_source_reveals_for(
        &self,
        kind: source_reveal::RevealKind,
        active: Option<usize>,
    ) {
        if self.editor.source {
            return;
        }
        self.source_reveals
            .borrow_mut()
            .sync_active(kind, active, Instant::now());
    }

    /// 读取指定块的源码展开快照；若不在动画状态机中但正处于编辑态则返回稳态完全展开快照。
    pub(super) fn source_reveal_snapshot(
        &self,
        kind: source_reveal::RevealKind,
        start: usize,
        editing: bool,
    ) -> Option<source_reveal::RevealSnapshot> {
        if let Some(snap) = self.source_reveals.borrow().snapshot(kind, start) {
            return Some(snap);
        }
        editing.then_some(source_reveal::RevealSnapshot {
            progress: 1.0,
            target_open: true,
            running: false,
            measured_height: None,
        })
    }

    /// 动画帧内局部重排受影响的顶层列表项，同时按锚定策略做帧级滚位补偿杜绝跳屏。
    pub(super) fn relayout_source_reveals(&mut self, deltas: Vec<source_reveal::RevealDelta>) {
        if deltas.is_empty() || self.editor.source {
            return;
        }
        let prev_scroll = self.editor.list.logical_scroll_top();
        let prev_est_y = self.editor.estimated_scroll_y();
        let viewport_h = f32::from(self.editor.list.viewport_bounds().size.height);
        let width = self.fallback_content_width();
        let item_count = self.editor.list_len();

        let mut spans: Vec<(usize, usize, source_reveal::RevealDelta)> = Vec::with_capacity(deltas.len());
        let mut items: Vec<usize> = Vec::new();
        for d in deltas {
            let (first, last) = if d.kind == source_reveal::RevealKind::Picture {
                self.picture_item_span(d.start)
            } else {
                let ix = self.editor.item_at(d.start);
                (ix, ix)
            };
            if first < item_count {
                let clamped_last = last.min(item_count - 1);
                spans.push((first, clamped_last, d));
                for ix in first..=clamped_last {
                    items.push(ix);
                }
            }
        }
        items.sort_unstable();
        items.dedup();
        if items.is_empty() {
            return;
        }

        let mut spliced_top = false;
        for &ix in &items {
            let estimate = self.estimate_item_height(ix, width);
            self.editor.heights.invalidate(ix, Some(estimate));
            self.editor.list.splice(ix..ix + 1, 1);
            if ix == prev_scroll.item_ix {
                spliced_top = true;
            }
        }

        let new_top_item_h = self.editor.heights.height(prev_scroll.item_ix).unwrap_or(0.0);
        let max_scroll = self.editor.estimated_max_scroll(viewport_h);
        let intent = self.picture.collapse_anchor;
        let mut applied_comp = false;
        for (first, last, d) in &spans {
            if let Some(comp) = source_reveal::compensate_scroll_for_reveal(
                prev_scroll.item_ix,
                f32::from(prev_scroll.offset_in_item),
                prev_est_y,
                *first,
                *last,
                d.delta_h,
                new_top_item_h,
                max_scroll,
                (d.kind == source_reveal::RevealKind::Picture).then_some(intent).flatten(),
            ) {
                match comp {
                    source_reveal::ScrollCompensation::ListOffset {
                        item_ix,
                        offset_in_item,
                    } => {
                        self.editor.list.scroll_to(ListOffset {
                            item_ix,
                            offset_in_item: px(offset_in_item),
                        });
                    }
                    source_reveal::ScrollCompensation::EstimatedY(target_y) => {
                        let offset = self.editor.list_offset_for_estimated_y(target_y);
                        self.editor.list.scroll_to(offset);
                    }
                }
                applied_comp = true;
                break;
            }
        }
        if !applied_comp && spliced_top {
            let max_h = (new_top_item_h - 1.0).max(0.0);
            self.editor.list.scroll_to(ListOffset {
                item_ix: prev_scroll.item_ix,
                offset_in_item: px(f32::from(prev_scroll.offset_in_item).clamp(0.0, max_h)),
            });
        }

        if !self
            .source_reveals
            .borrow()
            .is_running_kind(source_reveal::RevealKind::Picture)
        {
            self.picture.collapse_anchor = None;
            // 收起结束后让视口消费仍有效的键盘请求，旧光标不会重新排队。
            self.picture.deferred_caret_reveal = None;
        }
    }

    /// 在判定是否需要保存确认前，将临时编辑提交到正文。
    pub fn commit_workspace_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let other_focus = window.focused(cx);
        table::grid_commit(self, window, cx);
        code_block::commit_lang_edit(self, None, window, cx);
        if let Some(focus) = other_focus {
            focus.focus(window);
        }
    }

    /// 提交临时编辑并清除仅属于当前显示分屏的浮层和查找高亮。
    pub fn leave_workspace_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let other_focus = window.focused(cx);
        self.commit_workspace_tab(window, cx);
        self.end_text_drag();
        self.picture.clear_selection_retention();
        self.close_lightbox(window, cx);
        self.clear_footnote_tip(cx);
        table::grid_leave(self, window, cx);
        self.clear_composition(cx);
        self.suggest.emoji.clear();
        self.suggest.fence.clear();
        self.editor.hits.clear();
        self.editor.hit = None;
        self.set_overlay_state(false, false, false, cx);
        if let Some(focus) = other_focus {
            focus.focus(window);
        }
        cx.notify();
    }

    /// 隐藏标签页两段式纹理回收（仅在同窗格切走且旧标签在所有分屏均不可见时调用，绝不改变光标、滚动位或展开态）：
    /// - 阶段 1（即刻）：取消在途图片任务，按 LRU 保留最多 16 MiB 近期纹理；
    /// - 阶段 2（持续隐藏满 30 秒）：彻底释放 `EditorImageCache` 至 0 MiB、收缩 `html.svg_renderer` 纹理并清理 `data_uris` 字节缓存，
    ///   全程保留 `sizes`/`boxes`/`size_hints` 防跳动。
    pub fn schedule_hidden_tab_texture_release(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        const HIDDEN_RELEASE_DELAY: Duration = Duration::from_secs(30);
        self.picture.image_cache.update(cx, |cache, cx| {
            cache.shrink_to_budget(picture::HIDDEN_TAB_IMAGE_CACHE_BUDGET, window, cx);
        });
        cx.notify();
        self.picture.hidden_release_task = Some(cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor().timer(HIDDEN_RELEASE_DELAY).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.picture.hidden_release_task = None;
                this.picture.image_cache.update(cx, |cache, cx| {
                    cache.shrink_to_budget(0, window, cx);
                });
                this.html.svg_watch = None;
                for image in this.html.svg_renderer.take_rasters() {
                    cx.drop_image(image, Some(window));
                }
                this.picture.clear_data_uri_cache();
                cx.notify();
            });
        }));
    }

    /// 标签页重新变为可见时立即取消尚未触发的延迟纹理回收任务。
    pub fn cancel_hidden_tab_texture_release(&mut self) {
        self.picture.hidden_release_task = None;
    }

    pub fn handle_esc_layer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.picture.lightbox.is_some() {
            self.close_lightbox(window, cx);
            return true;
        }
        if self.hover_tip.footnote_tip.is_some() {
            let refocus = self
                .hover_tip
                .footnote_tip
                .as_ref()
                .is_some_and(|tip| tip.focus.is_focused(window));
            self.clear_footnote_tip(cx);
            if refocus {
                self.editor.focus.focus(window);
            }
            return true;
        }
        if self.table.is_active() {
            if self.table.reorder.is_some() {
                table::grid_escape(self, window, cx);
                return true;
            }
            if self.editor.composition.is_some() {
                self.clear_composition(cx);
                return true;
            }
            if self.dismiss_emoji_suggest(cx) {
                return true;
            }
            if let Some(active_span) = self.table.active_span.clone()
                && let Some(pic_start) = self.active_picture_start(true)
                && self.picture.dismissed != Some(pic_start)
                && active_span.start <= pic_start
                && pic_start < active_span.end
            {
                self.end_text_drag();
                self.picture.selected = None;
                self.picture.dismissed = Some(pic_start);
                self.picture.pending_expand_reveal = None;
                self.picture.deferred_caret_reveal = None;
                cx.notify();
                return true;
            }
            table::grid_escape(self, window, cx);
            return true;
        }
        if self.code_block.is_editing() {
            code_block::cancel_lang_edit(self, window, cx);
            return true;
        }
        if self.editor.composition.is_some() {
            self.clear_composition(cx);
            return true;
        }
        if self.editor.focus.is_focused(window) {
            if self.dismiss_emoji_suggest(cx) {
                return true;
            }
            if self.dismiss_fence_suggest(cx) {
                return true;
            }
            if self.suggest.emoji_edit.take().is_some() {
                let head = self.editor.selection.head;
                if let Some(emoji) = self.editor.view_syntax().and_then(|s| s.emoji_at(head)) {
                    self.editor.selection = Selection::caret(emoji.range.end);
                }
                cx.notify();
                return true;
            }
            if self.close_or_complete_math(cx) {
                return true;
            }
            if !self.editor.source
                && let Some(start) = self
                    .diagram
                    .edit
                    .or_else(|| self.mermaid_block_at(self.editor.selection.head).map(|b| b.range.start))
            {
                self.finish_diagram(start, cx);
                return true;
            }
            if !self.editor.source
                && let Some(start) = self
                    .html
                    .edit
                    .or_else(|| self.html_block_at(self.editor.selection.head).map(|b| b.range.start))
            {
                self.finish_html(start, cx);
                return true;
            }
            if !self.editor.source
                && let Some(start) = self.active_picture_start(true)
            {
                self.dismiss_picture_edit(start, cx);
                return true;
            }
        }
        false
    }

    pub(super) fn reveal_context<'a>(
        &'a self,
        syntax: &'a Markdown,
        focused: bool,
    ) -> reveal::RevealContext<'a> {
        let (doc, selection) = self.editor.view();
        let reveal_head = match self.editor.composition.as_ref() {
            Some(ime) => ime.original.start,
            None => selection.head,
        };
        reveal::RevealContext {
            doc,
            syntax,
            selection,
            reveal_head,
            composing: self.editor.composition.is_some(),
            focused,
            expand_simple_block: self.effective_expand_simple_block(),
            expanded_inline: self.editor.expanded_inline.as_ref(),
            math_edit: self.math.edit,
            selected_picture: self.picture.selected,
            dismissed_picture: self.picture.dismissed,
            ignore_line_break: self.markdown_settings.ignore_line_break,
            find_hits: &self.editor.hits,
        }
    }

    pub(super) fn active_reveal_freeze(&self) -> Option<&reveal::RevealSnapshot> {
        reveal::active_freeze(
            &self.editor.text_drag,
            self.editor.reveal_freeze.as_ref(),
            self.editor.composition.is_some(),
        )
    }

    pub(super) fn capture_reveal_snapshot(&self, window: &Window) -> Option<reveal::RevealSnapshot> {
        if self.readonly || self.editor.source || self.editor.composition.is_some() {
            return None;
        }
        let focused = self.is_edit_focused(window);
        let syntax = self.editor.view_syntax()?;
        let ctx = self.reveal_context(syntax, focused);
        Some(reveal::capture_press_snapshot(&ctx))
    }

    /// 取消鼠标拖选并丢弃冻结快照。
    pub(super) fn end_text_drag(&mut self) {
        self.editor.text_drag = state::TextDrag::Idle;
        self.editor.reveal_freeze = None;
    }

    /// 将选区仍覆盖的已展开图片交给显式编辑态，供鼠标与键盘选区变化共用。
    pub(super) fn retain_picture_for_selection(
        &mut self,
        candidates: impl IntoIterator<Item = usize>,
        selection: Selection,
    ) -> Option<usize> {
        let retained = self.editor.view_syntax().and_then(|syntax| {
            reveal::retain_revealed_picture(syntax, candidates, selection, self.picture.dismissed)
        });
        self.picture.selected = retained.map(reveal::PictureEdit::Selection);
        retained
    }

    /// 在所有鼠标释放路径中移交图片冻结态，再统一同步动画与清理失效的行内编辑态。
    pub(super) fn finish_text_drag(
        &mut self,
        position: Option<Point<Pixels>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        // 松手事件可能先于最后一次移动到达，仍按预览实际命中补齐选区端点。
        if let Some(position) = position
            && let Some(head) = self.hit_revealed_picture_preview(position)
            && self.editor.text_drag.should_extend(position)
        {
            self.editor.selection.head = head;
            self.editor.caret_on = true;
            table::sync_table_after_selection_change(self);
            self.html.press = None;
            self.math.press = None;
            self.suggest.emoji_press = None;
        }
        self.editor.text_drag = state::TextDrag::Idle;
        let Some(snapshot) = self.editor.reveal_freeze.take() else {
            return;
        };
        self.retain_picture_for_selection(snapshot.pictures, self.editor.selection);
        self.prune_stale_inline_edits();
        let active = self.active_picture_start(self.is_edit_focused(window));
        if active.is_some() {
            self.picture.collapse_anchor = None;
        }
        self.sync_source_reveals_for(source_reveal::RevealKind::Picture, active);
        cx.notify();
    }

    /// 拖选松手后清理已越界的行内公式/Emoji/图片显式编辑态，避免残留展开。
    fn prune_stale_inline_edits(&mut self) {
        let sel = self.editor.selection.range();
        let syntax = self.editor.view_syntax();
        reveal::prune_stale_inline_edits(
            syntax,
            &sel,
            &mut self.math.edit,
            &mut self.suggest.emoji_edit,
            &mut self.picture.selected,
        );
    }
}
