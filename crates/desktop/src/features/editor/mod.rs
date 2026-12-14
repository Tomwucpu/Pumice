//! 编辑器独立 GPUI 实体模块：统一文档编辑、IME 组合、代码卡片、表格与图片嵌入。

mod block_view;
pub mod code_block;
mod commands;
mod geometry;
mod input;
pub mod layout;
mod parse;
pub mod picture;
pub mod projection;
mod render;
mod state;

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    time::Instant,
};

use gpui::*;
use pumice_core::{Markdown, MarkdownOptions, Selection};
use pumice_storage::{PendingPicture, ResolvedPicture, image_size, resolve_picture_source};

use self::{
    code_block::{CodeBlockHost, CodeBlockState},
    picture::{EditorImageCache, PictureHost},
    projection::Projection,
    state::{SCROLLBAR_HOLD, ScrollAnim, ScrollbarDrag, compute_scrollbar_metrics},
};
use crate::features::{outline::Entry as OutlineEntry, table::{self, TableHost, TableState}};
use crate::ui::{
    WheelOutcome,
    anim::{self, HoverAnimator},
    caret::spawn_caret_blink,
    smooth_scroll::PAGE_OMEGA,
    theme::{Theme, metrics},
};

pub use pumice_core::{DocStats, SelectionStats, count_selection_stats};
pub use state::{EditorState, PrebuiltDocument};

const MAX_PICTURE_SIZE_CACHE: usize = 256;

#[derive(Clone, Debug)]
pub enum EditorEvent {
    OutlineChanged(Vec<OutlineEntry>),
    TopOffsetChanged(usize),
    DocEdited,
    Interacted,
    PasteImage(Vec<u8>),
    TableWidthsChanged { key: String, widths: Vec<f32> },
    SourceToggled,
}

pub struct EditorView {
    pub editor: EditorState,
    pub table: TableState,
    pub code_block: CodeBlockState,
    pub markdown_options: MarkdownOptions,
    pub doc_path: Option<PathBuf>,
    pub pending_pictures: Vec<PendingPicture>,
    pub table_widths: BTreeMap<String, Vec<f32>>,
    pub sidebar_reserved_w: f32,
    pub overlay_blocked: bool,
    pub selected_picture: Option<usize>,
    pub link_tip: Option<SharedString>,
    picture_sizes: RefCell<HashMap<PathBuf, Option<(u32, u32)>>>,
    picture_probing: RefCell<HashSet<PathBuf>>,
    pending_picture_probes: RefCell<Vec<PathBuf>>,
    picture_probe_scheduled: std::cell::Cell<bool>,
    image_cache: Entity<EditorImageCache>,
    pub(super) last_outline_sync: Option<Option<usize>>,
    hover: HoverAnimator,
    blink: Option<Task<()>>,
    _focus_subs: [Subscription; 2],
}

impl EventEmitter<EditorEvent> for EditorView {}

impl EditorView {
    pub fn new(
        markdown_options: MarkdownOptions,
        table_widths: BTreeMap<String, Vec<f32>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = EditorState::new(cx);
        let focus = editor.focus.clone();
        let on_focus = cx.on_focus(&focus, window, |this, _, cx| this.start_blink(cx));
        let on_blur = cx.on_blur(&focus, window, |this, _, cx| this.stop_blink(cx));
        Self {
            editor,
            table: TableState::default(),
            code_block: CodeBlockState::default(),
            markdown_options,
            doc_path: None,
            pending_pictures: Vec::new(),
            table_widths,
            sidebar_reserved_w: 0.0,
            overlay_blocked: false,
            selected_picture: None,
            link_tip: None,
            picture_sizes: RefCell::new(HashMap::new()),
            picture_probing: RefCell::new(HashSet::new()),
            pending_picture_probes: RefCell::new(Vec::new()),
            picture_probe_scheduled: std::cell::Cell::new(false),
            image_cache: EditorImageCache::new(cx),
            last_outline_sync: None,
            hover: HoverAnimator::default(),
            blink: None,
            _focus_subs: [on_focus, on_blur],
        }
    }

    pub fn newline(&self) -> &'static str {
        let doc = &self.editor.doc;
        if doc.slice(doc.line_end(0)..doc.line_start(1)) == "\r\n" {
            "\r\n"
        } else {
            "\n"
        }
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
        self.doc_path = path;
        self.pending_pictures = pending_pictures;
        self.selected_picture = None;
        self.link_tip = None;
        self.last_outline_sync = None;
        self.picture_sizes.borrow_mut().clear();
        self.picture_probing.borrow_mut().clear();
        self.pending_picture_probes.borrow_mut().clear();
        self.image_cache.update(cx, |cache, cx| cache.clear(window, cx));
        table::clear_grid_selection(self);
        self.code_block.reset();
        self.editor.load(text, recovered, caret, self.markdown_options);
        self.editor.list = EditorState::build_list(self.editor.list_len(), cx);
        self.editor.reveal(caret);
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
        let table_focused = self
            .table
            .focus
            .as_ref()
            .is_some_and(|focus| focus.is_focused(window));
        if self.editor.focus.is_focused(window) || table_focused {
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
        self.doc_path = path;
        self.pending_pictures = pending_pictures;
        self.selected_picture = None;
        self.link_tip = None;
        self.last_outline_sync = None;
        self.picture_sizes.borrow_mut().clear();
        self.picture_probing.borrow_mut().clear();
        self.pending_picture_probes.borrow_mut().clear();
        self.image_cache.update(cx, |cache, cx| cache.clear(window, cx));
        table::clear_grid_selection(self);
        self.code_block.reset();
        self.editor.load_prebuilt(prebuilt, caret);
        self.editor.list = EditorState::build_list(self.editor.list_len(), cx);
        self.editor.reveal(caret);
        let initial_outline = self.editor.outline.clone();
        cx.emit(EditorEvent::OutlineChanged(initial_outline));
        let table_focused = self
            .table
            .focus
            .as_ref()
            .is_some_and(|focus| focus.is_focused(window));
        if self.editor.focus.is_focused(window) || table_focused {
            window.blur();
        }
        self.stop_blink(cx);
        cx.notify();
    }

    pub fn set_document_path(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        self.doc_path = path;
        self.picture_sizes.borrow_mut().clear();
        cx.notify();
    }

    pub fn set_pending_pictures(&mut self, pictures: Vec<PendingPicture>, cx: &mut Context<Self>) {
        self.pending_pictures = pictures;
        cx.notify();
    }

    pub fn set_sidebar_reserved_width(&mut self, width: f32) {
        self.sidebar_reserved_w = width;
    }

    pub fn set_overlay_blocked(&mut self, blocked: bool, cx: &mut Context<Self>) {
        if self.overlay_blocked != blocked {
            self.overlay_blocked = blocked;
            cx.notify();
        }
    }

    pub fn clear_render_cache(&self, cx: &mut Context<Self>) {
        self.editor.clear_shape_cache();
        cx.notify();
    }

    pub fn set_hover(&mut self, key: SharedString, hovered: bool, cx: &mut Context<Self>) {
        if self.hover.set_hover(key, hovered, Instant::now()) {
            cx.notify();
        }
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
        self.editor.caret_on = true;
        cx.notify();
    }

    pub fn handle_esc_layer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.table.is_active() {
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
        false
    }

    pub fn set_scrollbar_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if self.editor.scrollbar_hovered == hovered {
            return;
        }
        self.editor.scrollbar_hovered = hovered;
        if hovered {
            let viewport_h = f32::from(self.editor.list.viewport_bounds().size.height);
            let max_scroll = self.editor.estimated_max_scroll(viewport_h);
            if max_scroll > 1.0 {
                self.wake_scrollbar(cx);
                return;
            }
        } else {
            self.editor.scrollbar_hold_until = Some(Instant::now() + SCROLLBAR_HOLD);
        }
        cx.notify();
    }

    pub(super) fn handle_scrollbar_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        let Some(track_bounds) = self.editor.scrollbar_track_bounds.get() else {
            return;
        };
        let viewport_h = f32::from(self.editor.list.viewport_bounds().size.height);
        let max_scroll = self.editor.estimated_max_scroll(viewport_h);
        let scroll_y = self.editor.estimated_scroll_y().clamp(0.0, max_scroll);
        let Some(m) = compute_scrollbar_metrics(
            viewport_h,
            max_scroll,
            scroll_y,
            f32::from(track_bounds.size.height),
        ) else {
            return;
        };
        cx.stop_propagation();
        self.editor.cancel_scroll_animations();
        let local_y = f32::from(event.position.y - track_bounds.top());
        let start_scroll_y = if local_y >= m.thumb_top && local_y <= m.thumb_top + m.thumb_height {
            m.scroll_y
        } else {
            let travel = (m.track_height - m.thumb_height).max(1.0);
            let target_thumb_top = (local_y - m.thumb_height * 0.5).clamp(0.0, travel);
            let target_scroll_y = (target_thumb_top / travel) * m.max_scroll;
            if (target_scroll_y - m.scroll_y).abs() > 1.0 {
                self.editor.scroll_anim = Some(ScrollAnim {
                    start_y: m.scroll_y,
                    target_y: target_scroll_y,
                    target_item: None,
                    started: Instant::now(),
                    duration: anim::SCROLL_TRACK,
                });
            } else {
                let offset = self.editor.list_offset_for_estimated_y(target_scroll_y);
                self.editor.list.scroll_to(offset);
            }
            self.wake_scrollbar(cx);
            return;
        };
        self.editor.list.scrollbar_drag_started();
        self.editor.scrollbar_drag = Some(ScrollbarDrag {
            start_mouse_y: event.position.y,
            start_scroll_y,
            track_height: m.track_height,
            thumb_height: m.thumb_height,
        });
        self.wake_scrollbar(cx);
    }

    pub(super) fn handle_wheel_scroll(
        &mut self,
        event: &ScrollWheelEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.overlay_blocked {
            return false;
        }
        let now = Instant::now();
        match self.editor.wheel_scroll.ingest_wheel(event.delta, now) {
            WheelOutcome::Ignore => false,
            WheelOutcome::Direct(px_delta) => {
                self.editor.scroll_anim = None;
                self.editor.last_scroll_probe = None;
                self.editor.list.scroll_by(px(px_delta));
                self.wake_scrollbar(cx);
                true
            }
            WheelOutcome::Smooth => {
                self.editor.scroll_anim = None;
                self.editor.last_scroll_probe = None;
                self.wake_scrollbar(cx);
                true
            }
        }
    }

    /// 触发编辑器整页平滑翻页（保持现有焦点与光标不变，支持文档未聚焦时阅读翻页）。
    pub fn page_scroll(&mut self, direction: f32, cx: &mut Context<Self>) {
        if self.overlay_blocked || direction.abs() <= 1e-4 {
            return;
        }
        let viewport_h = f32::from(self.editor.list.viewport_bounds().size.height);
        let dist = direction.signum() * (viewport_h * 0.85).max(120.0);
        self.editor.scroll_anim = None;
        self.editor.last_scroll_probe = None;
        self.editor
            .wheel_scroll
            .push_smooth(dist, PAGE_OMEGA, Instant::now());
        self.wake_scrollbar(cx);
    }

    pub fn on_list_scrolled(&mut self, cx: &mut Context<Self>) {
        self.editor.cancel_scroll_animations();
        self.wake_scrollbar(cx);
    }

    pub fn wake_scrollbar(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.editor.scrollbar_hold_until = Some(now + SCROLLBAR_HOLD);
        let needs_in = (self.editor.scrollbar_opacity.target() - 1.0).abs() > 1e-4;
        if needs_in {
            self.editor.scrollbar_opacity =
                anim::Tween::settled(self.editor.scrollbar_opacity.value(), anim::SCROLLBAR_IN);
            self.editor.scrollbar_opacity.set_target(1.0, now, false);
        }
        self.editor.scrollbar_fade_task = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(SCROLLBAR_HOLD + std::time::Duration::from_millis(40))
                .await;
            _ = weak.update(cx, |this, cx| {
                this.editor.scrollbar_fade_task = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn handle_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if let Some(drag) = self.editor.scrollbar_drag {
            self.editor.cancel_scroll_animations();
            let viewport_h = f32::from(self.editor.list.viewport_bounds().size.height);
            let max_scroll = self.editor.estimated_max_scroll(viewport_h);
            let travel = (drag.track_height - drag.thumb_height).max(1.0);
            let delta_y = f32::from(event.position.y - drag.start_mouse_y);
            let next_y = (drag.start_scroll_y + delta_y * (max_scroll / travel)).clamp(0.0, max_scroll);
            let offset = self.editor.list_offset_for_estimated_y(next_y);
            self.editor.list.scroll_to(offset);
            self.editor.scrollbar_hold_until = Some(Instant::now() + SCROLLBAR_HOLD);
            cx.notify();
            return;
        }
        table::handle_grid_mouse_move(self, event, cx);
    }

    /// 若本帧渲染收集到了新的待探测图片，仅触发一次 `window.defer` 调度。
    pub(super) fn take_picture_probe_trigger(&self) -> bool {
        if !self.pending_picture_probes.borrow().is_empty()
            && !self.picture_probe_scheduled.replace(true)
        {
            true
        } else {
            false
        }
    }

    /// 排空渲染阶段收集的未缓存图片路径，在后台线程批量探测文件头尺寸。
    pub(super) fn flush_picture_probes(&self, cx: &mut Context<Self>) {
        self.picture_probe_scheduled.set(false);
        let paths: Vec<PathBuf> = self.pending_picture_probes.borrow_mut().drain(..).collect();
        if paths.is_empty() {
            return;
        }
        cx.spawn(async move |weak, cx| {
            let probed = cx
                .background_executor()
                .spawn(async move {
                    paths
                        .into_iter()
                        .map(|path| {
                            let size = image_size(&path);
                            (path, size)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            _ = weak.update(cx, |this, cx| {
                let mut sizes = this.picture_sizes.borrow_mut();
                let mut probing = this.picture_probing.borrow_mut();
                if sizes.len() + probed.len() > MAX_PICTURE_SIZE_CACHE {
                    sizes.clear();
                }
                let mut changed = false;
                for (path, size) in probed {
                    probing.remove(&path);
                    if sizes.insert(path, size) != Some(size) {
                        changed = true;
                    }
                }
                drop(sizes);
                drop(probing);
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn handle_mouse_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.scrollbar_drag.take().is_some() {
            self.editor.list.scrollbar_drag_ended();
            self.wake_scrollbar(cx);
        }
        table::handle_grid_mouse_up(self, window, cx);
    }
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.hover.advance(Instant::now()) {
            window.request_animation_frame();
        }
        let vp_w = window.viewport_size().width;
        let width = (vp_w - px(self.sidebar_reserved_w) - px(metrics::DOC_PAD_X * 2.))
            .max(px(200.))
            .min(px(metrics::doc_max_width(f32::from(vp_w)) - metrics::DOC_PAD_X * 2.));
        self.render_editor_viewport(width, window, cx)
    }
}

impl PictureHost for EditorView {
    fn resolve_picture(&self, target: &str) -> Option<ResolvedPicture> {
        let yaml = self
            .editor
            .analysis()
            .and_then(|md| md.front_matter_body())
            .map(|body| self.editor.doc.slice(body));
        resolve_picture_source(
            self.doc_path.as_deref(),
            yaml.as_deref(),
            &self.pending_pictures,
            target,
        )
    }

    fn image_cache(&self) -> &Entity<EditorImageCache> {
        &self.image_cache
    }

    fn picture_size(&self, path: &Path) -> Option<(u32, u32)> {
        if let Some(size) = self.picture_sizes.borrow().get(path).copied() {
            return size;
        }
        if self.picture_probing.borrow_mut().insert(path.to_path_buf()) {
            self.pending_picture_probes
                .borrow_mut()
                .push(path.to_path_buf());
        }
        None
    }

    fn selected_picture(&self) -> Option<usize> {
        self.selected_picture
    }

    fn slice_doc(&self, range: Range<usize>) -> String {
        self.editor.view().0.slice(range)
    }

    fn select_picture(
        &mut self,
        start: usize,
        alt_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_picture = Some(start);
        if let Some(r) = alt_range {
            self.editor.selection = Selection {
                anchor: r.start,
                head: r.end,
            };
        }
        self.editor.focus.focus(window);
        cx.notify();
    }
}

impl CodeBlockHost for EditorView {
    fn code_block_state(&self) -> &CodeBlockState {
        &self.code_block
    }

    fn code_block_state_mut(&mut self) -> &mut CodeBlockState {
        &mut self.code_block
    }

    fn doc_len(&self) -> usize {
        self.editor.doc.len()
    }

    fn slice_doc(&self, range: Range<usize>) -> String {
        self.editor.doc.slice(range)
    }

    fn selection_head(&self) -> usize {
        self.editor.selection.head
    }

    fn code_block_content_start(&self, block_start: usize) -> Option<usize> {
        self.editor
            .analysis()
            .and_then(|s| s.code_blocks.iter().find(|b| b.range.start == block_start))
            .map(|b| b.content.start)
    }

    fn replace_with_selection(
        &mut self,
        range: Range<usize>,
        text: &str,
        selection: Selection,
        cx: &mut Context<Self>,
    ) {
        self.replace_with_selection(range, text, selection, cx);
    }

    fn update_code_block_language(&mut self, block_start: usize, lang: Option<String>) {
        if let Some(block) = self
            .editor
            .parsed
            .code_blocks
            .iter_mut()
            .find(|b| b.range.start == block_start)
        {
            block.language = lang;
        }
    }

    fn leave_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        table::grid_leave(self, window, cx);
    }

    fn clear_composition(&mut self, cx: &mut Context<Self>) {
        self.clear_composition(cx);
    }

    fn focus_editor(&self, window: &mut Window) {
        self.editor.focus.focus(window);
    }
}

impl TableHost for EditorView {
    fn table_state(&self) -> &TableState {
        &self.table
    }

    fn table_state_mut(&mut self) -> &mut TableState {
        &mut self.table
    }

    fn editor_source(&self) -> bool {
        self.editor.source
    }

    fn overlay_blocked(&self) -> bool {
        self.overlay_blocked
    }

    fn doc_len(&self) -> usize {
        self.editor.doc.len()
    }

    fn doc_slice(&self, range: Range<usize>) -> String {
        self.editor.view().0.slice(range)
    }

    fn view_syntax(&self) -> Option<&Markdown> {
        self.editor.view_syntax()
    }

    fn doc_selection_range(&self) -> Range<usize> {
        self.editor.view().1.range()
    }

    fn collapsed_gap_before(&self, row: usize) -> f32 {
        let (doc, _) = self.editor.view();
        let line = self.editor.view_rows().range(doc, row).0;
        layout::collapsed_gap_before(self.editor.view_syntax(), doc, line)
    }

    fn table_key(&self, start: usize) -> String {
        let index = self
            .editor
            .analysis()
            .and_then(|syntax| syntax.tables.iter().position(|table| table.start == start))
            .unwrap_or(0);
        let path = self
            .doc_path
            .as_deref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        format!("{path}#{index}")
    }

    fn saved_table_widths(&self, key: &str) -> Option<&Vec<f32>> {
        self.table_widths.get(key)
    }

    fn save_table_widths(&mut self, start: usize, cx: &mut Context<Self>) {
        let Some(widths) = self.table.widths.get(&start) else {
            return;
        };
        let key = self.table_key(start);
        let values: Vec<f32> = widths.iter().map(|w| f32::from(*w)).collect();
        if self.table_widths.get(&key) == Some(&values) {
            return;
        }
        self.table_widths.insert(key.clone(), values.clone());
        cx.emit(EditorEvent::TableWidthsChanged {
            key,
            widths: values,
        });
    }

    fn replace_table(&mut self, range: Range<usize>, encoded: &str, cx: &mut Context<Self>) {
        self.replace_table(range, encoded, cx);
    }

    fn delete_table_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        self.replace(range, "", cx);
    }

    fn set_caret(&mut self, offset: usize) {
        self.editor.selection = Selection::caret(offset);
    }

    fn reveal_offset(&mut self, offset: usize) {
        self.editor.reveal(offset);
    }

    fn focus_editor(&self, window: &mut Window) {
        self.editor.focus.focus(window);
    }

    fn project_cell_text(
        &self,
        span: Range<usize>,
        syntax: Option<&Markdown>,
        text_color: Rgba,
        is_header: bool,
        doc_sel: Option<&Range<usize>>,
        theme: &Theme,
    ) -> (SharedString, Vec<TextRun>) {
        let raw = self.editor.view().0.slice(span.clone());
        let mut projection = Projection::new(
            &raw,
            span.start,
            syntax,
            &[],
            None,
            layout::RenderMode::Live,
            false,
            &[],
            None,
            None,
            theme,
            &[],
            None,
        );
        projection.apply_cell_styling(text_color, is_header, doc_sel, theme);
        (projection.display, projection.runs)
    }
}
