//! 编辑器生命周期管理：设置热应用、只读切换、文档重载、焦点闪烁、源码展开与 Esc 分层。

use std::{path::PathBuf, time::Instant};

use gpui::*;
use pumice_core::{BlockTree, EditOptions, Markdown, Selection};
use pumice_storage::{EditorSettings, PendingPicture};

use super::{
    EditorEvent, EditorView, code_block, reveal, source_reveal,
    state::{self, EditorState, PrebuiltDocument},
};
use crate::features::{outline::Entry as OutlineEntry, table};
use crate::ui::{
    caret::spawn_caret_blink,
    theme::{ActiveTheme, EditorScale},
};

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
        self.math.reset_for_document();
        self.diagram.reset_for_document();
        self.html.reset_for_document();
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
        self.blink.take();
        self.editor.caret_on = true;
        self.blink = Some(spawn_caret_blink(cx, |this, _| {
            this.editor.caret_on = !this.editor.caret_on;
        }));
    }

    pub fn stop_blink(&mut self, cx: &mut Context<Self>) {
        self.blink.take();
        self.end_text_drag();
        self.editor.caret_on = true;
        self.suggest.clear_all();
        if let Some(prev_guard) = self.editing_guard_line.take()
            && !self.editor.source
        {
            self.reparse_after_guard_change(prev_guard, cx);
        }
        // 失焦统一收起公式与 Mermaid 的编辑态，触发平滑收起动画并折叠回渲染结果；
        // 灯箱打开导致的失焦需保留编辑态与源码展开，关闭灯箱后可继续编辑。
        if !self.editor.source && self.picture.lightbox.is_none() {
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

    /// 动画帧内局部重排受影响的顶层列表项，同时保持视口顶部滚位不跳变。
    pub(super) fn relayout_source_reveals(&mut self, offsets: Vec<usize>) {
        if offsets.is_empty() || self.editor.source {
            return;
        }
        let prev_scroll = self.editor.list.logical_scroll_top();
        let width = self.fallback_content_width();
        let mut items: Vec<usize> = offsets
            .into_iter()
            .map(|offset| self.editor.item_at(offset))
            .collect();
        items.sort_unstable();
        items.dedup();
        let item_count = self.editor.list_len();
        let mut spliced_top = false;
        for ix in items.into_iter().filter(|&ix| ix < item_count) {
            let estimate = self.estimate_item_height(ix, width);
            self.editor.heights.invalidate(ix, Some(estimate));
            self.editor.list.splice(ix..ix + 1, 1);
            if ix == prev_scroll.item_ix {
                spliced_top = true;
            }
        }
        if spliced_top {
            let max_h = self.editor.heights.height(prev_scroll.item_ix).unwrap_or(0.0);
            self.editor.list.scroll_to(ListOffset {
                item_ix: prev_scroll.item_ix,
                offset_in_item: px(f32::from(prev_scroll.offset_in_item).clamp(0.0, max_h)),
            });
        }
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
            ignore_line_break: self.markdown_settings.ignore_line_break,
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

    /// 结束鼠标拖选并释放冻结快照，返回是否曾持有冻结态（用于决定是否需要刷新视图）。
    pub(super) fn end_text_drag(&mut self) -> bool {
        self.editor.text_drag = state::TextDrag::Idle;
        self.editor.reveal_freeze.take().is_some()
    }

    /// 拖选松手后清理已越界的行内公式/Emoji/图片显式编辑态，避免残留展开。
    pub(super) fn prune_stale_inline_edits(&mut self) {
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
