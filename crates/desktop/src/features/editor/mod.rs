//! 编辑器独立 GPUI 实体模块：统一文档编辑、IME 组合、代码卡片、表格与图片嵌入。

mod block_view;
pub mod code_block;
mod commands;
pub mod context;
mod diagram_edit;
mod diagram_render;
mod diagram_vector;
mod emoji_suggest;
mod fence_suggest;
mod geometry;
mod html_edit;
mod html_parse;
mod html_render;
mod input;
mod lightbox;
mod live_render;
mod math_edit;
mod math_render;
pub mod layout;
mod parse;
pub mod picture;
mod picture_wrap;
mod preview_state;
pub mod projection;
mod render;
mod reveal;
mod source_reveal;
mod state;
mod svg_raster;

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    time::Instant,
};

use gpui::*;
use pumice_core::{
    AlertKind, BlockKind, BlockTree, EditOptions, Markdown, MarkdownOptions, MathKind, Selection,
    Style as MarkdownStyle, parse_prefix,
};
use pumice_storage::{EditorSettings, PendingPicture, ResolvedPicture, image_size, resolve_picture_source};

use self::{
    code_block::{CodeBlockHost, CodeBlockState},
    lightbox::Lightbox,
    picture::{EditorImageCache, PictureHost},
    projection::Projection,
    state::{
        SCROLLBAR_HOLD, ScrollAnim, ScrollbarDrag, ViewportAnchor, compute_scrollbar_metrics,
        list_offset_for_y,
    },
};
use crate::features::{outline::Entry as OutlineEntry, table::{self, TableHost, TableState}};
use crate::ui::{
    WheelOutcome,
    anim::{self, HoverAnimator},
    caret::spawn_caret_blink,
    icons,
    inline_code::CodeTextLayout,
    smooth_scroll::PAGE_OMEGA,
    theme::{ActiveTheme, EditorScale, Theme, metrics},
};

pub use commands::TableContextAction;
pub use context::{
    ContextBlockKind, ContextImage, ContextRawBlockKind, ContextTable, EditorContextMenuRequest,
    EditorContextSnapshot, SaveMediaKind,
};
pub use pumice_core::{DocStats, SelectionStats, count_selection_stats};
pub use state::{EditorState, PrebuiltDocument};

const MAX_PICTURE_SIZE_CACHE: usize = 2048;

#[derive(Clone)]
pub(super) struct FootnoteTipState {
    pub ref_range: Range<usize>,
    pub raw_label: String,
    pub key: String,
    pub anchor: Bounds<Pixels>,
    pub hovered_ref: bool,
    pub hovered_card: bool,
    pub text: Rc<RefCell<SharedString>>,
    pub layout: Rc<RefCell<Option<CodeTextLayout>>>,
    pub selection: Option<Range<usize>>,
    pub dragging: bool,
    pub drag_anchor: usize,
    pub focus: FocusHandle,
}

/// 表格单元格最近一次渲染的富文本排版快照，用于精准点击命中、光标绘制与 IME 定位。
pub(super) struct CachedCellLayout {
    pub bounds: Bounds<Pixels>,
    pub sublines: Vec<projection::RichSubline>,
    pub projection: Projection,
    pub alignment: pumice_core::Alignment,
    pub scale_factor: f32,
    pub render_epoch: u64,
}

#[derive(Clone, Debug)]
pub enum EditorEvent {
    OutlineChanged(Vec<OutlineEntry>),
    TopOffsetChanged(usize),
    DocEdited,
    Interacted,
    PasteImage(Vec<u8>),
    WebImagesPasted(Vec<String>),
    SourceToggled,
    ZoomWheelStep(i32),
    Notice(String),
    OpenContextMenu(context::EditorContextMenuRequest),
}

/// 编辑器工具栏所需的当前块语义种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarBlockKind {
    Paragraph,
    Heading(u8),
    Table,
    Code,
    Math,
    Alert(AlertKind),
    Rule,
}

impl ToolbarBlockKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Paragraph => "段落",
            Self::Heading(1) => "一级标题",
            Self::Heading(2) => "二级标题",
            Self::Heading(3) => "三级标题",
            Self::Heading(4) => "四级标题",
            Self::Heading(5) => "五级标题",
            Self::Heading(_) => "六级标题",
            Self::Table => "表格",
            Self::Code => "代码块",
            Self::Math => "公式块",
            Self::Alert(AlertKind::Note) => "提醒内容",
            Self::Alert(AlertKind::Tip) => "建议内容",
            Self::Alert(AlertKind::Important) => "重要内容",
            Self::Alert(AlertKind::Warning) => "警告内容",
            Self::Alert(AlertKind::Caution) => "注意内容",
            Self::Rule => "水平分割线",
        }
    }
}

/// 编辑器工具栏所需的当前列表种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarListKind {
    Ordered,
    Unordered,
    Task,
}

/// 编辑器浮动工具栏只读状态快照（由当前选区与语法树 O(log N) 计算）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditorToolbarSnapshot {
    pub block: ToolbarBlockKind,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub code: bool,
    pub strike: bool,
    pub highlight: bool,
    pub superscript: bool,
    pub subscript: bool,
    pub link: bool,
    pub quote: bool,
    pub list: Option<ToolbarListKind>,
    pub source: bool,
    pub readonly: bool,
    pub in_table: bool,
    pub in_front_matter: bool,
    pub in_footnote_or_link_def: bool,
    pub can_cut: bool,
    pub inline_disabled: bool,
    pub block_disabled: bool,
}

impl Default for EditorToolbarSnapshot {
    fn default() -> Self {
        Self {
            block: ToolbarBlockKind::Paragraph,
            bold: false,
            italic: false,
            underline: false,
            code: false,
            strike: false,
            highlight: false,
            superscript: false,
            subscript: false,
            link: false,
            quote: false,
            list: None,
            source: false,
            readonly: false,
            in_table: false,
            in_front_matter: false,
            in_footnote_or_link_def: false,
            can_cut: false,
            inline_disabled: false,
            block_disabled: false,
        }
    }
}

pub(super) fn alert_meta(kind: AlertKind) -> (&'static str, &'static str, usize) {
    match kind {
        AlertKind::Note => ("Note", icons::ALERT_NOTE, 0),
        AlertKind::Tip => ("Tip", icons::ALERT_TIP, 1),
        AlertKind::Important => ("Important", icons::ALERT_IMPORTANT, 2),
        AlertKind::Warning => ("Warning", icons::ALERT_WARNING, 3),
        AlertKind::Caution => ("Caution", icons::ALERT_CAUTION, 4),
    }
}

/// 编辑器选区视觉状态：
/// - `Active`：编辑器聚焦或依附编辑区的非抢占浮层打开时，保持全强度高亮；
/// - `Inactive`：焦点移至侧边栏、查找栏或其他窗口时，降为柔和失焦底色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionVisual {
    Active,
    Inactive,
}

#[inline]
pub(super) fn resolve_selection_visual(focused: bool, preserve_active: bool) -> SelectionVisual {
    if focused || preserve_active {
        SelectionVisual::Active
    } else {
        SelectionVisual::Inactive
    }
}

#[inline]
pub(super) fn resolve_selection_color(
    focused: bool,
    preserve_active: bool,
    theme: &Theme,
) -> Hsla {
    match resolve_selection_visual(focused, preserve_active) {
        SelectionVisual::Active => theme.states.sel.into(),
        SelectionVisual::Inactive => crate::ui::theme::fade(theme.states.sel, 0.50),
    }
}

pub struct EditorView {
    pub editor: EditorState,
    pub table: TableState,
    pub code_block: CodeBlockState,
    pub markdown_options: MarkdownOptions,
    pub edit_options: EditOptions,
    pub editor_settings: EditorSettings,
    pub markdown_settings: pumice_storage::MarkdownSettings,
    /// 窗口内最近一次使用过的代码块语言（供默认语言 `"__LAST"` 动态解析）。
    pub(super) last_code_lang: Option<String>,
    /// 关闭代码块自动换行时，按 `block.range.start` 记录的横向滚动偏移。
    pub(super) code_scroll_x: RefCell<HashMap<usize, f32>>,
    /// 关闭代码块自动换行时，按 `block.range.start` 记录的最新最大行内容宽度。
    pub(super) code_content_w: RefCell<HashMap<usize, f32>>,
    /// 关闭代码块自动换行时，按 `block.range.start` 记录的视口宽度。
    pub(super) code_viewport_w: RefCell<HashMap<usize, f32>>,
    /// 预览/只读模式（对齐 Typora 1.14.9 `Readonly Mode`；窗口级运行态，不持久化）。
    pub readonly: bool,
    /// 预览 + 专注模式同时开启时的当前高亮目标范围（`None` 表示全部正常显示）。
    pub(super) preview_focus_range: Option<Range<usize>>,
    /// 打字机 + 专注模式同时开启时，滚轮滚动或拖动滚动条临时解除专注淡化。
    pub(super) focus_scroll_suspended: bool,
    pub(super) pending_typewriter_center: bool,
    pub(super) last_typewriter_caret: Option<usize>,
    pub(super) typewriter_reveal_budget: u8,
    pub(super) cached_viewport_h: std::cell::Cell<f32>,
    pub(super) editing_guard_line: Option<usize>,
    pub doc_path: Option<PathBuf>,
    pub pending_pictures: Vec<PendingPicture>,
    pub sidebar_reserved_w: f32,
    pub scale: EditorScale,
    pub zoom_by_mouse: bool,
    pub bottom_inset: f32,
    pub overlay_blocked: bool,
    /// 依附编辑区的非抢占浮层（右键菜单、浮动工具栏菜单、字数统计、文件/视图菜单）是否打开。
    pub preserve_active_selection: bool,
    pub selected_picture: Option<usize>,
    pub link_tip: Option<SharedString>,
    pub(super) hovered_def_url: bool,
    pub(super) ctrl_down: bool,
    pub(super) footnote_tip: Option<FootnoteTipState>,
    pub(super) footnote_tip_timer: Option<Task<()>>,
    math_renderer: Rc<math_render::MathRenderer>,
    math_watch: Option<Task<()>>,
    math_edit: Option<(pumice_core::MathKind, usize)>,
    math_press: Option<usize>,
    math_previews: RefCell<HashMap<usize, math_edit::MathPreviewState>>,
    math_error_wake_pending: std::cell::Cell<bool>,
    math_error_timer: Option<Task<()>>,
    diagram_renderer: Rc<diagram_render::DiagramRenderer>,
    diagram_watch: Option<Task<()>>,
    diagram_edit: Option<usize>,
    diagram_previews: RefCell<HashMap<usize, diagram_edit::BlockPreviewState>>,
    diagram_error_wake_pending: std::cell::Cell<bool>,
    diagram_error_timer: Option<Task<()>>,
    html_edit: Option<usize>,
    html_previews: RefCell<HashMap<usize, html_edit::HtmlPreviewState>>,
    html_layouts: RefCell<HashMap<usize, (u64, html_render::HtmlBlockSegments)>>,
    html_press: Option<html_edit::HtmlPressPending>,
    html_error_wake_pending: std::cell::Cell<bool>,
    html_error_timer: Option<Task<()>>,
    emoji_edit: Option<usize>,
    emoji_press: Option<Range<usize>>,
    emoji_suggest: emoji_suggest::EmojiSuggestState,
    fence_suggest: fence_suggest::FenceSuggestState,
    source_reveals: Rc<RefCell<source_reveal::SourceRevealAnimator>>,
    picture_sizes: RefCell<HashMap<PathBuf, Option<(u32, u32)>>>,
    picture_probing: RefCell<HashSet<PathBuf>>,
    pending_picture_probes: RefCell<Vec<PathBuf>>,
    picture_probe_scheduled: std::cell::Cell<bool>,
    picture_boxes: RefCell<HashMap<usize, (f32, f32)>>,
    pending_picture_relayouts: RefCell<Vec<usize>>,
    image_cache: Entity<EditorImageCache>,
    lightbox: Option<Entity<Lightbox>>,
    pub(super) cell_layouts: Rc<RefCell<HashMap<(usize, table::Cell), CachedCellLayout>>>,
    pub(super) render_epoch: u64,
    pub(super) last_outline_sync: Option<Option<usize>>,
    hover: HoverAnimator,
    blink: Option<Task<()>>,
    _focus_subs: [Subscription; 2],
}

impl EventEmitter<EditorEvent> for EditorView {}

/// O(log N) 零拷贝判断光标是否落在文档块级范围内，语义与 `pumice_core::span_contains_caret` 一致。
fn doc_span_contains_caret(doc: &pumice_core::Document, span: &Range<usize>, at: usize) -> bool {
    if span.is_empty() {
        return at == span.start;
    }
    let ends_nl = span.end <= doc.len() && doc.rope().byte(span.end - 1) == b'\n';
    if ends_nl {
        span.start <= at && at < span.end
    } else {
        span.start <= at && at <= span.end
    }
}

/// 零拷贝判断光标是否落在字面块（代码块、公式块、HTML 块、Front Matter）或水平分割线内。
fn doc_is_in_literal_or_hr(doc: &pumice_core::Document, md: &Markdown, at: usize) -> bool {
    md.code_blocks
        .iter()
        .any(|cb| doc_span_contains_caret(doc, &cb.range, at))
        || md
            .math
            .iter()
            .any(|m| m.kind == MathKind::Display && doc_span_contains_caret(doc, &m.range, at))
        || md
            .html_blocks
            .iter()
            .any(|hb| doc_span_contains_caret(doc, &hb.range, at))
        || md
            .front_matter
            .as_ref()
            .is_some_and(|r| doc_span_contains_caret(doc, r, at))
        || md
            .blocks
            .iter()
            .any(|b| b.kind == BlockKind::Rule && doc_span_contains_caret(doc, &b.range, at))
}

impl EditorView {
    pub fn new(
        markdown_options: MarkdownOptions,
        edit_options: EditOptions,
        editor_settings: EditorSettings,
        markdown_settings: pumice_storage::MarkdownSettings,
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
            edit_options,
            editor_settings,
            markdown_settings,
            last_code_lang: None,
            code_scroll_x: RefCell::new(HashMap::new()),
            code_content_w: RefCell::new(HashMap::new()),
            code_viewport_w: RefCell::new(HashMap::new()),
            readonly: false,
            preview_focus_range: None,
            focus_scroll_suspended: false,
            pending_typewriter_center: false,
            last_typewriter_caret: None,
            typewriter_reveal_budget: 0,
            cached_viewport_h: std::cell::Cell::new(0.0),
            editing_guard_line: None,
            doc_path: None,
            pending_pictures: Vec::new(),
            sidebar_reserved_w: 0.0,
            scale: EditorScale::default(),
            zoom_by_mouse: false,
            bottom_inset: metrics::CONTENT_FOOTER_H + 8.0,
            overlay_blocked: false,
            preserve_active_selection: false,
            selected_picture: None,
            link_tip: None,
            hovered_def_url: false,
            ctrl_down: false,
            footnote_tip: None,
            footnote_tip_timer: None,
            math_renderer: Rc::new(math_render::MathRenderer::default()),
            math_watch: None,
            math_edit: None,
            math_press: None,
            math_previews: RefCell::new(HashMap::new()),
            math_error_wake_pending: std::cell::Cell::new(false),
            math_error_timer: None,
            diagram_renderer: Rc::new(diagram_render::DiagramRenderer::new(
                cx.text_system().clone(),
            )),
            diagram_watch: None,
            diagram_edit: None,
            diagram_previews: RefCell::new(HashMap::new()),
            diagram_error_wake_pending: std::cell::Cell::new(false),
            diagram_error_timer: None,
            html_edit: None,
            html_previews: RefCell::new(HashMap::new()),
            html_layouts: RefCell::new(HashMap::new()),
            html_press: None,
            html_error_wake_pending: std::cell::Cell::new(false),
            html_error_timer: None,
            emoji_edit: None,
            emoji_press: None,
            emoji_suggest: emoji_suggest::EmojiSuggestState::default(),
            fence_suggest: fence_suggest::FenceSuggestState::default(),
            source_reveals: Rc::new(RefCell::new(source_reveal::SourceRevealAnimator::default())),
            picture_sizes: RefCell::new(HashMap::new()),
            picture_probing: RefCell::new(HashSet::new()),
            pending_picture_probes: RefCell::new(Vec::new()),
            picture_probe_scheduled: std::cell::Cell::new(false),
            picture_boxes: RefCell::new(HashMap::new()),
            pending_picture_relayouts: RefCell::new(Vec::new()),
            image_cache: EditorImageCache::new(cx),
            lightbox: None,
            cell_layouts: Rc::new(RefCell::new(HashMap::new())),
            render_epoch: 0,
            last_outline_sync: None,
            hover: HoverAnimator::default(),
            blink: None,
            _focus_subs: [on_focus, on_blur],
        }
    }

    pub fn newline(&self) -> &'static str {
        let doc = &self.editor.doc;
        if doc.line_count() > 1 {
            if doc.slice(doc.line_end(0)..doc.line_start(1)) == "\r\n" {
                "\r\n"
            } else {
                "\n"
            }
        } else {
            self.editor_settings.default_line_ending.as_str()
        }
    }

    /// 即时应用编辑器设置（配对、缩进、Emoji 补全、即时渲染、复制行为、换行符、打字机/专注模式）。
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
            self.emoji_suggest.clear();
        }
        if !settings.focus_mode {
            self.focus_scroll_suspended = false;
        }
        if prev.typewriter_mode != settings.typewriter_mode {
            if !self.readonly {
                let width = self.fallback_content_width();
                self.rebuild_height_table(width);
                if settings.typewriter_mode {
                    self.pending_typewriter_center = true;
                    self.typewriter_reveal_budget = 2;
                } else {
                    self.pending_typewriter_center = false;
                    self.typewriter_reveal_budget = 0;
                    self.last_typewriter_caret = None;
                }
            }
        } else if !settings.always_keep_caret_in_middle {
            self.last_typewriter_caret = None;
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
    #[inline]
    pub(super) fn is_edit_focused(&self, window: &Window) -> bool {
        !self.readonly && self.editor.focus.is_focused(window)
    }

    /// 返回当前帧用于绘制选区的颜色。
    #[inline]
    pub(super) fn selection_paint_color(&self, theme: &Theme, window: &Window) -> Hsla {
        resolve_selection_color(
            self.editor.focus.is_focused(window),
            self.preserve_active_selection,
            theme,
        )
    }

    /// 当前实际生效的打字机模式（进入预览模式时临时暂停，不修改已持久化设置）。
    #[inline]
    pub(super) fn effective_typewriter_mode(&self) -> bool {
        !self.readonly && self.editor_settings.typewriter_mode
    }

    /// 当前实际生效的「聚焦时展开简单块源码」开关（预览模式下恒为 `false`）。
    #[inline]
    pub(super) fn effective_expand_simple_block(&self) -> bool {
        !self.readonly && self.editor_settings.expand_simple_block
    }

    /// 切换预览/只读模式（对齐 Typora 1.14.9 `freshLock`：进入时退出全部局部编辑态、暂停打字机留白与居中；退出时按原设置恢复）。
    pub fn set_readonly(&mut self, readonly: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.readonly == readonly {
            return;
        }
        self.readonly = readonly;
        self.preview_focus_range = None;
        self.focus_scroll_suspended = false;
        if readonly {
            self.clear_composition(cx);
            table::grid_leave(self, window, cx);
            code_block::cancel_lang_edit(self, window, cx);
            self.math_edit = None;
            self.math_press = None;
            self.diagram_edit = None;
            self.html_edit = None;
            self.html_press = None;
            self.emoji_edit = None;
            self.emoji_press = None;
            self.emoji_suggest.clear();
            self.emoji_suggest.dismissed_colon = None;
            self.fence_suggest.clear();
            self.fence_suggest.dismissed_line = None;
            self.selected_picture = None;
            self.editing_guard_line = None;
            self.editor.reveal_freeze = None;
            self.editor.expanded_inline = None;
            self.editor.caret_on = false;
            self.editor.text_drag = state::TextDrag::Idle;
            self.pending_typewriter_center = false;
            self.typewriter_reveal_budget = 0;
            self.last_typewriter_caret = None;
            self.source_reveals.borrow_mut().clear();
        } else if self.editor_settings.typewriter_mode {
            self.pending_typewriter_center = true;
            self.typewriter_reveal_budget = 2;
        }
        if self.editor_settings.typewriter_mode {
            let width = self.fallback_content_width();
            self.rebuild_height_table(width);
        }
        self.editor.clear_shape_cache();
        cx.notify();
    }

    /// 供打字机 + 专注模式同时开启时：在滚轮滚动或拖动滚动条时临时解除专注淡化。
    pub(super) fn suspend_focus_on_scroll(&mut self, cx: &mut Context<Self>) {
        if self.editor_settings.focus_mode
            && self.effective_typewriter_mode()
            && !self.focus_scroll_suspended
        {
            self.focus_scroll_suspended = true;
            cx.notify();
        }
    }

    /// 计算当前视口下的文档首尾内边距（打字机模式开启时提供半屏留白使首末行均可居中）。
    pub(super) fn typewriter_padding(&self, viewport_h: f32) -> (f32, f32) {
        let base_bottom = if self.editor.source {
            layout::SOURCE_BOTTOM_PAD
        } else {
            layout::LIVE_BOTTOM_PAD
        };
        if !self.effective_typewriter_mode() || viewport_h <= 1.0 {
            return (metrics::DOC_PAD_TOP, base_bottom);
        }
        let line_h = self.scale.body_line();
        (
            ((viewport_h - line_h) * 0.5).max(metrics::DOC_PAD_TOP),
            ((viewport_h + line_h) * 0.5).max(base_bottom),
        )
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
        self.close_lightbox(window, cx);
        self.doc_path = path;
        self.pending_pictures = pending_pictures;
        self.selected_picture = None;
        self.link_tip = None;
        self.hovered_def_url = false;
        self.footnote_tip = None;
        self.footnote_tip_timer = None;
        self.math_edit = None;
        self.math_press = None;
        self.math_previews.borrow_mut().clear();
        self.math_error_wake_pending.set(false);
        self.math_error_timer = None;
        self.diagram_edit = None;
        self.diagram_previews.borrow_mut().clear();
        self.diagram_error_wake_pending.set(false);
        self.diagram_error_timer = None;
        self.html_edit = None;
        self.html_previews.borrow_mut().clear();
        self.html_layouts.borrow_mut().clear();
        self.html_press = None;
        self.html_error_wake_pending.set(false);
        self.html_error_timer = None;
        self.emoji_edit = None;
        self.emoji_press = None;
        self.emoji_suggest.clear();
        self.emoji_suggest.dismissed_colon = None;
        self.fence_suggest.clear();
        self.fence_suggest.dismissed_line = None;
        self.readonly = false;
        self.preview_focus_range = None;
        self.focus_scroll_suspended = false;
        self.editing_guard_line = None;
        self.last_typewriter_caret = None;
        self.typewriter_reveal_budget = 0;
        self.pending_typewriter_center = self.effective_typewriter_mode();
        self.source_reveals.borrow_mut().clear();
        self.last_outline_sync = None;
        self.picture_sizes.borrow_mut().clear();
        self.picture_probing.borrow_mut().clear();
        self.pending_picture_probes.borrow_mut().clear();
        self.picture_boxes.borrow_mut().clear();
        self.pending_picture_relayouts.borrow_mut().clear();
        self.image_cache.update(cx, |cache, cx| cache.clear(window, cx));
        table::clear_grid_selection(self);
        self.table.clear_layout_caches();
        self.cell_layouts.borrow_mut().clear();
        self.code_block.reset();
        self.code_block.clear_copied();
        self.hover.clear(true, Instant::now());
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
        self.close_lightbox(window, cx);
        self.doc_path = path;
        self.pending_pictures = pending_pictures;
        self.selected_picture = None;
        self.link_tip = None;
        self.hovered_def_url = false;
        self.footnote_tip = None;
        self.footnote_tip_timer = None;
        self.math_edit = None;
        self.math_press = None;
        self.math_previews.borrow_mut().clear();
        self.math_error_wake_pending.set(false);
        self.math_error_timer = None;
        self.diagram_edit = None;
        self.diagram_previews.borrow_mut().clear();
        self.diagram_error_wake_pending.set(false);
        self.diagram_error_timer = None;
        self.html_edit = None;
        self.html_previews.borrow_mut().clear();
        self.html_layouts.borrow_mut().clear();
        self.html_press = None;
        self.html_error_wake_pending.set(false);
        self.html_error_timer = None;
        self.emoji_edit = None;
        self.emoji_press = None;
        self.emoji_suggest.clear();
        self.emoji_suggest.dismissed_colon = None;
        self.fence_suggest.clear();
        self.fence_suggest.dismissed_line = None;
        self.readonly = false;
        self.preview_focus_range = None;
        self.focus_scroll_suspended = false;
        self.editing_guard_line = None;
        self.last_typewriter_caret = None;
        self.typewriter_reveal_budget = 0;
        self.pending_typewriter_center = self.effective_typewriter_mode();
        self.source_reveals.borrow_mut().clear();
        self.last_outline_sync = None;
        self.picture_sizes.borrow_mut().clear();
        self.picture_probing.borrow_mut().clear();
        self.pending_picture_probes.borrow_mut().clear();
        self.picture_boxes.borrow_mut().clear();
        self.pending_picture_relayouts.borrow_mut().clear();
        self.image_cache.update(cx, |cache, cx| cache.clear(window, cx));
        table::clear_grid_selection(self);
        self.table.clear_layout_caches();
        self.cell_layouts.borrow_mut().clear();
        self.code_block.reset();
        self.code_block.clear_copied();
        self.hover.clear(true, Instant::now());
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
        self.picture_sizes.borrow_mut().clear();
        self.picture_probing.borrow_mut().clear();
        self.picture_boxes.borrow_mut().clear();
        self.spawn_all_picture_probes(cx);
        cx.notify();
    }

    pub fn set_pending_pictures(&mut self, pictures: Vec<PendingPicture>, cx: &mut Context<Self>) {
        self.pending_pictures = pictures;
        cx.notify();
    }

    pub fn set_sidebar_reserved_width(&mut self, width: f32) {
        self.sidebar_reserved_w = width;
    }

    pub fn set_preserve_active_selection(&mut self, preserve: bool, cx: &mut Context<Self>) {
        if self.preserve_active_selection != preserve {
            self.preserve_active_selection = preserve;
            cx.notify();
        }
    }

    pub fn set_overlay_state(
        &mut self,
        blocked: bool,
        preserve_active_selection: bool,
        cx: &mut Context<Self>,
    ) {
        if self.overlay_blocked != blocked
            || self.preserve_active_selection != preserve_active_selection
        {
            self.overlay_blocked = blocked;
            self.preserve_active_selection = preserve_active_selection;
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

    pub fn set_hover_member(
        &mut self,
        key: SharedString,
        member: usize,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        if self.hover.set_hover_member(key, member, hovered, Instant::now()) {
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
        self.end_text_drag();
        self.editor.caret_on = true;
        self.emoji_edit = None;
        self.emoji_press = None;
        self.emoji_suggest.clear();
        self.emoji_suggest.dismissed_colon = None;
        self.fence_suggest.clear();
        self.fence_suggest.dismissed_line = None;
        if let Some(prev_guard) = self.editing_guard_line.take()
            && !self.editor.source
        {
            self.reparse_after_guard_change(prev_guard, cx);
        }
        // 失焦统一收起公式与 Mermaid 的编辑态，触发平滑收起动画并折叠回渲染结果；
        // 灯箱打开导致的失焦需保留编辑态与源码展开，关闭灯箱后可继续编辑。
        if !self.editor.source && self.lightbox.is_none() {
            let had_diagram = self
                .diagram_edit
                .take()
                .or_else(|| self.mermaid_block_at(self.editor.selection.head).map(|b| b.range.start))
                .is_some();
            if had_diagram {
                self.sync_source_reveals_for(source_reveal::RevealKind::Mermaid, None);
            }
            let had_html = self
                .html_edit
                .take()
                .or_else(|| self.html_block_at(self.editor.selection.head).map(|b| b.range.start))
                .is_some();
            if had_html {
                self.sync_source_reveals_for(source_reveal::RevealKind::Html, None);
            }
            if let Some((kind, start)) = self.math_edit.take() {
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
    fn active_display_math_start(&self, focused: bool) -> Option<usize> {
        if self.editor.source || !focused {
            return None;
        }
        let (pumice_core::MathKind::Display, start) = self.math_edit? else {
            return None;
        };
        let formula = self.math_by_start(start)?;
        self.editing_math(&formula, true)
            .then_some(formula.range.start)
    }

    /// 返回当前逻辑激活的 Mermaid 块起始偏移（仅实时模式且编辑器聚焦时有效）。
    fn active_mermaid_start(&self, focused: bool) -> Option<usize> {
        if self.editor.source || !focused {
            return None;
        }
        if let Some(start) = self.diagram_edit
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
    fn active_html_start(&self, focused: bool) -> Option<usize> {
        if self.editor.source || !focused {
            return None;
        }
        if let Some(start) = self.html_edit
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
    fn sync_source_reveals_for(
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
    fn source_reveal_snapshot(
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
    fn relayout_source_reveals(&mut self, offsets: Vec<usize>) {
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
        if self.lightbox.is_some() {
            self.close_lightbox(window, cx);
            return true;
        }
        if self.footnote_tip.is_some() {
            let refocus = self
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
            if self.emoji_edit.take().is_some() {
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
                    .diagram_edit
                    .or_else(|| self.mermaid_block_at(self.editor.selection.head).map(|b| b.range.start))
            {
                self.finish_diagram(start, cx);
                return true;
            }
            if !self.editor.source
                && let Some(start) = self
                    .html_edit
                    .or_else(|| self.html_block_at(self.editor.selection.head).map(|b| b.range.start))
            {
                self.finish_html(start, cx);
                return true;
            }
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
        self.sync_visible_heights();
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
                    target_bias_y: 0.0,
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
        self.suspend_focus_on_scroll(cx);
        self.editor.scrollbar_drag = Some(ScrollbarDrag {
            start_mouse_y: event.position.y,
            start_scroll_y,
            track_height: m.track_height,
            thumb_height: m.thumb_height,
            locked_max_scroll: m.max_scroll,
            locked_offsets: self.editor.heights.offsets().to_vec(),
            current_scroll_y: m.scroll_y,
        });
        self.wake_scrollbar(cx);
    }

    /// 更新编辑区字号与缩放比例，重建块间距与缓存并通过视口锚点保持阅读位置稳定。
    pub fn set_scale(&mut self, scale: EditorScale, cx: &mut Context<Self>) {
        if self.scale == scale {
            return;
        }
        let anchor = self.capture_viewport_anchor();
        self.scale = scale;
        let block_metrics = scale.block_metrics();
        if !self.editor.source {
            let text = self.editor.doc.snapshot().to_string();
            if self.editor.is_large_plain_mode() || self.editor.parsed_revision != self.editor.doc.revision() {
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
            } else {
                self.editor.block_tree = BlockTree::build_with_active_blank(
                    &text,
                    &self.editor.parsed,
                    &block_metrics,
                    &self.editor.open_details,
                    self.editor.soft_break_line,
                );
            }
        }
        self.editor.clear_shape_cache();
        self.picture_boxes.borrow_mut().clear();
        self.html_layouts.borrow_mut().clear();
        self.table.clear_layout_caches();
        self.cell_layouts.borrow_mut().clear();
        let width = self.fallback_content_width();
        self.editor.measured_text_scale_bits = Some(scale.text_scale.to_bits());
        self.editor.measured_zoom_bits = Some(scale.zoom_scale.to_bits());
        self.rebuild_height_table(width);
        self.editor.list = EditorState::build_list_mode(
            self.editor.list_len(),
            self.editor.is_tier1_full_measure(),
            cx,
        );
        self.restore_viewport_anchor(anchor);
        cx.notify();
    }

    pub fn set_zoom_by_mouse(&mut self, enabled: bool) {
        self.zoom_by_mouse = enabled;
    }

    pub fn set_bottom_inset(&mut self, inset: f32, cx: &mut Context<Self>) {
        if (self.bottom_inset - inset).abs() > 0.5 {
            self.bottom_inset = inset;
            cx.notify();
        }
    }

    /// 供底部浮动工具栏读取当前光标处的块类型与行内/块级激活态（兼容实时/源码/表格态）。
    pub fn toolbar_snapshot(&self, _cx: &App) -> EditorToolbarSnapshot {
        let (doc, sel) = self.editor.view();
        let selected = sel.range();
        let at = selected.start.min(doc.len());
        let end = selected.end.min(doc.len());
        let line = doc.line_at(at);
        let line_start = doc.line_start(line);
        let line_end = doc.line_end(line);
        let line_text = doc.slice(line_start..line_end);

        let mut snap = EditorToolbarSnapshot {
            source: self.editor.source,
            readonly: self.readonly,
            can_cut: !self.readonly
                && (!selected.is_empty() || self.editor_settings.line_wise_copy_cut),
            ..Default::default()
        };

        if !self.editor.source && self.table.selected.is_some() {
            snap.block = ToolbarBlockKind::Table;
            snap.in_table = true;
            snap.block_disabled = true;
            if let Some(md) = self.editor.view_syntax() {
                let end_probe = if end > at { end - 1 } else { at };
                for span in &md.inline_spans {
                    let hit = if at == end {
                        span.owner.start <= at && at <= span.owner.end
                    } else {
                        span.owner.start <= at && end_probe < span.owner.end
                    };
                    if hit {
                        match span.kind {
                            MarkdownStyle::Strong => snap.bold = true,
                            MarkdownStyle::Emphasis => snap.italic = true,
                            MarkdownStyle::Underline => snap.underline = true,
                            MarkdownStyle::Code => snap.code = true,
                            MarkdownStyle::Strike => snap.strike = true,
                            MarkdownStyle::Highlight => snap.highlight = true,
                            MarkdownStyle::Superscript => snap.superscript = true,
                            MarkdownStyle::Subscript => snap.subscript = true,
                            MarkdownStyle::Link => snap.link = true,
                            _ => {}
                        }
                    }
                }
            }
            return snap;
        }

        let syntax = self.editor.view_syntax();
        let mut inside_literal_or_hr = false;
        if let Some(md) = syntax {
            snap.in_front_matter = md
                .front_matter
                .as_ref()
                .is_some_and(|r| doc_span_contains_caret(doc, r, at));
            snap.in_footnote_or_link_def = md
                .footnote_defs
                .iter()
                .any(|d| doc_span_contains_caret(doc, &d.range, at))
                || md
                    .link_defs
                    .iter()
                    .any(|d| doc_span_contains_caret(doc, &d.range, at));

            let end_probe = if end > at { end - 1 } else { at };
            inside_literal_or_hr = doc_is_in_literal_or_hr(doc, md, at)
                || (end > at && doc_is_in_literal_or_hr(doc, md, end_probe));
            if !inside_literal_or_hr {
                let check_inline = |kind: MarkdownStyle| -> bool {
                    md.inline_spans.iter().any(|s| {
                        s.kind == kind && s.owner.start <= at && end <= s.owner.end
                    })
                };
                snap.bold = check_inline(MarkdownStyle::Strong);
                snap.italic = check_inline(MarkdownStyle::Emphasis);
                snap.underline = check_inline(MarkdownStyle::Underline);
                snap.code = check_inline(MarkdownStyle::Code);
                snap.strike = check_inline(MarkdownStyle::Strike);
                snap.highlight = check_inline(MarkdownStyle::Highlight);
                snap.superscript = check_inline(MarkdownStyle::Superscript);
                snap.subscript = check_inline(MarkdownStyle::Subscript);
                snap.link = check_inline(MarkdownStyle::Link);
            }

            if md
                .code_blocks
                .iter()
                .any(|cb| doc_span_contains_caret(doc, &cb.range, at))
            {
                snap.block = ToolbarBlockKind::Code;
            } else if md.math.iter().any(|m| {
                m.kind == MathKind::Display && doc_span_contains_caret(doc, &m.range, at)
            }) {
                snap.block = ToolbarBlockKind::Math;
            } else if md
                .tables
                .iter()
                .any(|t| doc_span_contains_caret(doc, t, at))
            {
                snap.block = ToolbarBlockKind::Table;
                snap.in_table = true;
                snap.block_disabled = true;
            } else if let Some(h) = md
                .headings
                .iter()
                .find(|h| doc_span_contains_caret(doc, &h.range, at))
            {
                snap.block = ToolbarBlockKind::Heading(h.level);
            } else if md
                .blocks
                .iter()
                .any(|b| b.kind == BlockKind::Rule && doc_span_contains_caret(doc, &b.range, at))
            {
                snap.block = ToolbarBlockKind::Rule;
            }

            // 仅在非字面块内检查引用块与 GFM Alert 警告块。
            if !inside_literal_or_hr
                && let Some(qb) = md
                    .blocks
                    .iter()
                    .find(|b| b.kind == BlockKind::Quote && doc_span_contains_caret(doc, &b.range, at))
            {
                snap.quote = true;
                if let Some(alert) = md.alert_for_quote(qb.range.start)
                    && snap.block == ToolbarBlockKind::Paragraph
                {
                    snap.block = ToolbarBlockKind::Alert(alert.kind);
                }
            }
        } else {
            // 超大文档兜底：按行首语法识别标题。
            let hashes = line_text.bytes().take_while(|&b| b == b'#').count();
            if (1..=6).contains(&hashes) && line_text.as_bytes().get(hashes) == Some(&b' ') {
                snap.block = ToolbarBlockKind::Heading(hashes as u8);
            }
        }

        snap.inline_disabled = inside_literal_or_hr;
        if inside_literal_or_hr {
            snap.block_disabled = true;
        }

        if !inside_literal_or_hr
            && !snap.in_table
            && let Some(pre) = parse_prefix(&line_text)
        {
            if !pre.quote.is_empty() {
                snap.quote = true;
            }
            if !pre.marker.is_empty() {
                let body = &line_text[pre.content..];
                let is_task = !pre.ordered
                    && (body.starts_with("[ ] ")
                        || body.starts_with("[x] ")
                        || body.starts_with("[X] ")
                        || matches!(body, "[ ]" | "[x]" | "[X]"));
                snap.list = Some(if pre.ordered {
                    ToolbarListKind::Ordered
                } else if is_task {
                    ToolbarListKind::Task
                } else {
                    ToolbarListKind::Unordered
                });
            }
        }

        snap
    }

    pub fn insert_math_block_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_toolbar_format(pumice_core::FormatCmd::MathBlock, window, cx);
    }

    pub fn insert_code_block_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_toolbar_format(pumice_core::FormatCmd::CodeFence, window, cx);
    }

    pub fn insert_table_with_size_cmd(
        &mut self,
        rows: usize,
        cols: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_toolbar_format(
            pumice_core::FormatCmd::TableWithSize { rows, cols },
            window,
            cx,
        );
    }

    pub fn copy_selection_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_with_mode(table::TableCopyMode::Default, window, cx);
    }

    pub fn copy_as_markdown_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_with_mode(table::TableCopyMode::Markdown, window, cx);
    }

    pub fn copy_as_html_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_with_mode(table::TableCopyMode::Html, window, cx);
    }

    pub fn copy_plain_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_with_mode(table::TableCopyMode::Plain, window, cx);
    }

    pub fn paste_clipboard_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.paste_from_toolbar(false, window, cx);
    }

    pub fn paste_as_plain_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.paste_from_toolbar(true, window, cx);
    }

    pub(super) fn handle_wheel_scroll(
        &mut self,
        event: &ScrollWheelEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.overlay_blocked {
            return false;
        }
        if self.zoom_by_mouse && event.modifiers.control {
            let dy = match event.delta {
                ScrollDelta::Lines(pt) => pt.y,
                ScrollDelta::Pixels(pt) => f32::from(pt.y),
            };
            if dy.abs() > 1e-4 {
                cx.emit(EditorEvent::ZoomWheelStep(if dy > 0.0 { 1 } else { -1 }));
            }
            return true;
        }
        let now = Instant::now();
        match self.editor.wheel_scroll.ingest_wheel(event.delta, now) {
            WheelOutcome::Ignore => false,
            WheelOutcome::Direct(px_delta) => {
                if px_delta.abs() >= 4.0 {
                    self.suspend_focus_on_scroll(cx);
                }
                self.clear_footnote_tip(cx);
                self.editor.scroll_anim = None;
                self.editor.last_scroll_probe = None;
                self.scroll_by_stable(px_delta);
                self.wake_scrollbar(cx);
                true
            }
            WheelOutcome::Smooth => {
                let dy = match event.delta {
                    ScrollDelta::Lines(pt) => f32::from(pt.y) * self.scale.body_line(),
                    ScrollDelta::Pixels(pt) => f32::from(pt.y),
                };
                if dy.abs() >= 4.0 {
                    self.suspend_focus_on_scroll(cx);
                }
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
        self.suspend_focus_on_scroll(cx);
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
        if self.editor.scrollbar_drag.is_some() {
            if event.pressed_button != Some(MouseButton::Left) {
                self.end_scrollbar_drag(cx);
                return;
            }
            self.editor.cancel_scroll_animations();
            let offset = {
                let drag = self.editor.scrollbar_drag.as_mut().unwrap();
                let travel = (drag.track_height - drag.thumb_height).max(1.0);
                let delta_y = f32::from(event.position.y - drag.start_mouse_y);
                let next_y = (drag.start_scroll_y + delta_y * (drag.locked_max_scroll / travel))
                    .clamp(0.0, drag.locked_max_scroll);
                drag.current_scroll_y = next_y;
                list_offset_for_y(&drag.locked_offsets, next_y)
            };
            self.editor.list.scroll_to(offset);
            self.editor.scrollbar_hold_until = Some(Instant::now() + SCROLLBAR_HOLD);
            cx.notify();
            return;
        }
        table::handle_grid_mouse_move(self, event, cx);
    }

    pub(super) fn fallback_content_width(&self) -> f32 {
        self.editor
            .measured_width_bits
            .map(f32::from_bits)
            .unwrap_or_else(|| {
                let vp_w = f32::from(self.editor.list.viewport_bounds().size.width);
                if vp_w > 1.0 {
                    vp_w.min(metrics::doc_max_width(vp_w + self.sidebar_reserved_w) - metrics::DOC_PAD_X * 2.)
                        .max(200.)
                } else {
                    860. - metrics::DOC_PAD_X * 2.
                }
            })
    }

    /// 估算单个列表条目（Live 顶层块或 Source 显示行）的像素高度。
    pub(super) fn estimate_item_height(&self, ix: usize, content_width: f32) -> f32 {
        let (doc, _) = self.editor.view();
        let (tw_top, tw_bottom) = self.typewriter_padding(self.cached_viewport_h.get());
        if self.editor.source {
            let rows = self.editor.view_rows();
            let total = rows.count(doc);
            if ix >= total {
                return 0.0;
            }
            let (_, span) = rows.range(doc, ix);
            let mut h = layout::estimate_source_row_height(
                ix,
                total,
                doc,
                &span,
                content_width,
                self.scale,
            );
            if ix == 0 {
                h += tw_top - metrics::DOC_PAD_TOP;
            }
            if ix + 1 == total {
                h += tw_bottom - layout::SOURCE_BOTTOM_PAD;
            }
            return h.max(1.0);
        }
        let tree = self.editor.tree();
        let Some(block) = tree.items.get(ix) else {
            return 0.0;
        };
        let total = tree.items.len();
        let syntax = self.editor.view_syntax();
        let dark = self.editor.measured_dark.unwrap_or(false);
        let mut h = layout::estimate_live_block_height(
            block,
            ix,
            total,
            doc,
            syntax,
            content_width,
            self.scale,
            &self.editor.open_details,
            &|pic, max_w| {
                let size = self.resolved_picture_size(&pic.target);
                layout::picture_box_sized(
                    size,
                    pic.sizing,
                    max_w,
                    layout::PICTURE_MAX_H,
                    !pic.block,
                    self.scale.zoom_scale,
                )
                .1
            },
            &|code, max_w| {
                if code.is_math_fence_with(self.markdown_options.code_block_math) {
                    let span = math_edit::math_span_from_fence(code);
                    self.estimate_math_block_height(&span, max_w, dark)
                } else if self.is_mermaid_code_block_enabled(code) {
                    self.estimate_mermaid_card_height(code, max_w, dark)
                } else {
                    None
                }
            },
            &|formula, max_w| self.estimate_math_block_height(formula, max_w, dark),
            &|html, max_w| Some(self.estimate_html_block_height(html, max_w)),
        );
        if ix == 0 {
            h += tw_top - metrics::DOC_PAD_TOP;
        }
        if ix + 1 == total {
            h += tw_bottom - layout::LIVE_BOTTOM_PAD;
        }
        h.max(1.0)
    }

    /// 结合给定正文列宽重建整篇高度表。
    pub(super) fn rebuild_height_table(&mut self, content_width: f32) {
        let len = self.editor.list_len();
        let mut estimates = Vec::with_capacity(len);
        for ix in 0..len {
            estimates.push(self.estimate_item_height(ix, content_width));
        }
        self.editor.heights = state::HeightTable::from_estimates(estimates);
    }

    /// 将当前视口已由 GPUI 测量的条目实际像素高度回写到 `HeightTable`。
    pub(super) fn sync_visible_heights(&mut self) {
        let len = self.editor.list_len();
        if len == 0 {
            return;
        }
        let start = self.editor.list.logical_scroll_top().item_ix.min(len);
        let mut updates = Vec::new();
        for ix in start..len {
            let Some(bounds) = self.editor.list.bounds_for_item(ix) else {
                if !updates.is_empty() {
                    break;
                }
                continue;
            };
            updates.push((ix, f32::from(bounds.size.height)));
        }
        if !updates.is_empty() {
            self.editor.heights.set_measured_batch(&updates);
        }
    }

    /// 捕获当前视口顶部可见源文位置，用于重排/重测后无跳动锚定恢复。
    fn capture_viewport_anchor(&self) -> ViewportAnchor {
        let fallback_scroll = self.editor.list.logical_scroll_top();
        let top_offset = self.editor.top_offset();
        let vp_top = f32::from(self.editor.list.viewport_bounds().top());
        let screen_dy = self
            .editor
            .layouts
            .borrow()
            .range(..=top_offset)
            .next_back()
            .and_then(|(_, g)| g.position(top_offset))
            .map(|pos| f32::from(pos.y) - vp_top);
        ViewportAnchor {
            top_offset,
            screen_dy,
            fallback_scroll,
        }
    }

    /// 根据预先捕获的视口锚点恢复滚动位置，并在下一帧通过精确行坐标微调亚行偏差。
    fn restore_viewport_anchor(&mut self, anchor: ViewportAnchor) {
        let len = self.editor.list_len();
        if len == 0 {
            self.editor.pending_anchor = None;
            return;
        }
        let item_ix = self.editor.item_at(anchor.top_offset).min(len - 1);
        let max_in_item = self.editor.heights.height(item_ix).unwrap_or(0.0);
        let offset_in_item = if item_ix == anchor.fallback_scroll.item_ix {
            f32::from(anchor.fallback_scroll.offset_in_item).clamp(0.0, max_in_item)
        } else {
            0.0
        };
        self.editor.list.scroll_to(ListOffset {
            item_ix,
            offset_in_item: px(offset_in_item),
        });
        if anchor.screen_dy.is_some() {
            self.editor.pending_anchor = Some(anchor);
        }
    }

    /// 跨未测量块安全滚动：已测量相邻区直走 `ListState::scroll_by`，跨未测量区经 `HeightTable` 定位，防止向回跳回顶部。
    pub(super) fn scroll_by_stable(&mut self, delta: f32) {
        if delta.abs() <= 1e-4 || self.editor.list_len() == 0 {
            return;
        }
        self.sync_visible_heights();
        let cur = self.editor.list.logical_scroll_top();
        let viewport_h = f32::from(self.editor.list.viewport_bounds().size.height);
        let max_scroll = self.editor.estimated_max_scroll(viewport_h);
        let cur_y = self.editor.heights.scroll_y_for(cur).clamp(0.0, max_scroll);
        let next_y = (cur_y + delta).clamp(0.0, max_scroll);
        let target = self.editor.heights.list_offset_for_y(next_y);
        let all_measured_in_list = self.editor.is_tier1_full_measure()
            && self.editor.measured_width_bits.is_some()
            && self.editor.heights.unmeasured_count() == 0;
        let within_current_or_down_bounds = all_measured_in_list
            || (delta >= 0.0 && self.editor.list.bounds_for_item(target.item_ix).is_some())
            || (delta < 0.0
                && target.item_ix == cur.item_ix
                && f32::from(cur.offset_in_item) + delta >= 0.0);
        if within_current_or_down_bounds {
            self.editor.list.scroll_by(px(delta));
        } else {
            self.editor.list.scroll_to(target);
        }
    }

    fn resolved_picture_size(&self, target: &str) -> Option<(u32, u32)> {
        let resolved = self.resolve_picture(target)?;
        match resolved {
            ResolvedPicture::Local(path) => self.picture_sizes.borrow().get(&path).copied().flatten(),
            ResolvedPicture::DataUri { bytes, .. } => pumice_storage::image_size_of(&bytes),
            ResolvedPicture::Remote(_) => None,
        }
    }

    /// 载入或解析完成后，在后台线程批量预探测全篇本地图片文件头尺寸，避免滚动至图片时发生尺寸突变。
    pub(super) fn spawn_all_picture_probes(&self, cx: &mut Context<Self>) {
        let Some(syntax) = self.editor.analysis() else {
            return;
        };
        let mut paths = Vec::new();
        let mut probing = self.picture_probing.borrow_mut();
        let sizes = self.picture_sizes.borrow();
        for pic in &syntax.pictures {
            if let Some(ResolvedPicture::Local(path)) = self.resolve_picture(&pic.target)
                && !sizes.contains_key(&path)
                && probing.insert(path.clone())
            {
                paths.push(path);
            }
        }
        drop(sizes);
        drop(probing);
        if paths.is_empty() {
            return;
        }
        let generation = self.editor.generation;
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
                if this.editor.generation != generation {
                    return;
                }
                this.apply_picture_size_updates(probed, cx);
            });
        })
        .detach();
    }

    fn apply_picture_size_updates(
        &mut self,
        probed: Vec<(PathBuf, Option<(u32, u32)>)>,
        cx: &mut Context<Self>,
    ) {
        let mut changed_paths = HashSet::new();
        {
            let mut sizes = self.picture_sizes.borrow_mut();
            let mut probing = self.picture_probing.borrow_mut();
            if sizes.len() + probed.len() > MAX_PICTURE_SIZE_CACHE {
                sizes.clear();
            }
            for (path, size) in probed {
                probing.remove(&path);
                if sizes.insert(path.clone(), size) != Some(size) {
                    changed_paths.insert(path);
                }
            }
        }
        if changed_paths.is_empty() {
            return;
        }
        if !self.editor.source {
            let mut affected_items = Vec::new();
            if let Some(syntax) = self.editor.analysis() {
                for pic in &syntax.pictures {
                    if let Some(ResolvedPicture::Local(path)) = self.resolve_picture(&pic.target)
                        && changed_paths.contains(&path)
                    {
                        affected_items.push(self.editor.item_at(pic.range.start));
                    }
                }
            }
            affected_items.sort_unstable();
            affected_items.dedup();
            if !affected_items.is_empty() {
                let anchor = self.editor.scrollbar_drag.is_none().then(|| self.capture_viewport_anchor());
                let width = self.fallback_content_width();
                for ix in affected_items {
                    if ix < self.editor.list_len() {
                        let est = self.estimate_item_height(ix, width);
                        self.editor.heights.invalidate(ix, Some(est));
                        self.editor.list.splice(ix..ix + 1, 1);
                    }
                }
                if let Some(anchor) = anchor {
                    self.restore_viewport_anchor(anchor);
                }
            }
        }
        cx.notify();
    }

    /// 若本帧渲染收集到了新的待探测图片，仅触发一次 `window.defer` 调度。
    pub(super) fn take_picture_probe_trigger(&self) -> bool {
        if (!self.pending_picture_probes.borrow().is_empty()
            || !self.pending_picture_relayouts.borrow().is_empty())
            && !self.picture_probe_scheduled.replace(true)
        {
            true
        } else {
            false
        }
    }

    /// 排空渲染阶段收集的未缓存图片路径与尺寸突变重排请求。
    pub(super) fn flush_picture_probes(&mut self, cx: &mut Context<Self>) {
        self.picture_probe_scheduled.set(false);
        let relayout_offsets: Vec<usize> = self.pending_picture_relayouts.borrow_mut().drain(..).collect();
        if !relayout_offsets.is_empty() && !self.editor.source {
            let mut affected = Vec::new();
            for start in relayout_offsets {
                affected.push(self.editor.item_at(start));
                if let Some(picture) = self.editor.view_syntax().and_then(|md| {
                    md.pictures_in(start..start.saturating_add(1))
                        .find(|pic| pic.range.start == start)
                }) {
                    // 展开时预览归末行，异步获得尺寸后重排末行所在页。
                    let end = picture.range.end.saturating_sub(1).max(start);
                    affected.extend([self.editor.item_at(end), self.editor.item_for_caret(end)]);
                    let (doc, _) = self.editor.view();
                    let first = doc.line_start(doc.line_at(start));
                    let last = doc.line_start(doc.line_at(end));
                    self.editor
                        .picture_wraps
                        .borrow_mut()
                        .retain(|line, _| !(first..=last).contains(line));
                }
            }
            affected.sort_unstable();
            affected.dedup();
            let anchor = self.editor.scrollbar_drag.is_none().then(|| self.capture_viewport_anchor());
            let width = self.fallback_content_width();
            let mut any = false;
            for ix in affected {
                if ix < self.editor.list_len() {
                    let est = self.estimate_item_height(ix, width);
                    self.editor.heights.invalidate(ix, Some(est));
                    self.editor.list.splice(ix..ix + 1, 1);
                    any = true;
                }
            }
            if let Some(anchor) = anchor {
                self.restore_viewport_anchor(anchor);
            }
            if any {
                cx.notify();
            }
        }
        let paths: Vec<PathBuf> = self.pending_picture_probes.borrow_mut().drain(..).collect();
        if paths.is_empty() {
            return;
        }
        let generation = self.editor.generation;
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
                if this.editor.generation != generation {
                    return;
                }
                this.apply_picture_size_updates(probed, cx);
            });
        })
        .detach();
    }

    fn end_scrollbar_drag(&mut self, cx: &mut Context<Self>) {
        if self.editor.scrollbar_drag.is_some() {
            let anchor = self.capture_viewport_anchor();
            self.editor.scrollbar_drag = None;
            self.editor.list.scrollbar_drag_ended();
            self.sync_visible_heights();
            self.restore_viewport_anchor(anchor);
            self.wake_scrollbar(cx);
        }
    }

    pub fn handle_mouse_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end_scrollbar_drag(cx);
        table::handle_grid_mouse_up(self, window, cx);
        if self.end_text_drag() {
            self.prune_stale_inline_edits();
            cx.notify();
        }
    }

    fn reveal_context<'a>(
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
            math_edit: self.math_edit,
            selected_picture: self.selected_picture,
            ignore_line_break: self.markdown_settings.ignore_line_break,
        }
    }

    fn active_reveal_freeze(&self) -> Option<&reveal::RevealSnapshot> {
        reveal::active_freeze(
            &self.editor.text_drag,
            self.editor.reveal_freeze.as_ref(),
            self.editor.composition.is_some(),
        )
    }

    fn capture_reveal_snapshot(&self, window: &Window) -> Option<reveal::RevealSnapshot> {
        if self.readonly || self.editor.source || self.editor.composition.is_some() {
            return None;
        }
        let focused = self.is_edit_focused(window);
        let syntax = self.editor.view_syntax()?;
        let ctx = self.reveal_context(syntax, focused);
        Some(reveal::capture_press_snapshot(&ctx))
    }

    /// 结束鼠标拖选并释放冻结快照，返回是否曾持有冻结态（用于决定是否需要刷新视图）。
    fn end_text_drag(&mut self) -> bool {
        self.editor.text_drag = state::TextDrag::Idle;
        self.editor.reveal_freeze.take().is_some()
    }

    /// 拖选松手后清理已越界的行内公式/Emoji/图片显式编辑态，避免残留展开。
    fn prune_stale_inline_edits(&mut self) {
        let sel = self.editor.selection.range();
        let syntax = self.editor.view_syntax();
        reveal::prune_stale_inline_edits(
            syntax,
            &sel,
            &mut self.math_edit,
            &mut self.emoji_edit,
            &mut self.selected_picture,
        );
    }
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.hover.advance(Instant::now()) {
            window.request_animation_frame();
        }
        self.emoji_suggest.scroll.advance(window);
        let vp_w = window.viewport_size().width;
        let width = (vp_w - px(self.sidebar_reserved_w) - px(metrics::DOC_PAD_X * 2.))
            .max(px(200.))
            .min(px(metrics::doc_max_width(f32::from(vp_w)) - metrics::DOC_PAD_X * 2.));
        if self.lightbox.is_some() {
            let dark = cx.theme().dark;
            self.sync_lightbox_theme(dark, cx);
            self.watch_math(cx);
            self.watch_diagrams(cx);
        }
        let lightbox = self.lightbox.clone();
        let viewport = self.render_editor_viewport(width, window, cx);
        let root = div()
            .relative()
            .size_full()
            .flex_1()
            .min_h_0()
            .child(viewport);
        match lightbox {
            Some(lightbox) => root.child(lightbox),
            None => root,
        }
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

    fn slice_doc(&self, range: Range<usize>) -> String {
        self.editor.view().0.slice(range)
    }

    fn zoom_scale(&self) -> f32 {
        self.scale.zoom_scale
    }

    fn record_picture_box(&self, start: usize, w: f32, h: f32) {
        let mut boxes = self.picture_boxes.borrow_mut();
        if let Some((prev_w, prev_h)) = boxes.insert(start, (w, h))
            && ((prev_w - w).abs() > 0.5 || (prev_h - h).abs() > 0.5)
        {
            let mut relayouts = self.pending_picture_relayouts.borrow_mut();
            if !relayouts.contains(&start) {
                relayouts.push(start);
            }
        }
    }

    fn select_picture(
        &mut self,
        start: usize,
        alt_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.readonly {
            return;
        }
        // 图片预览和图标自行处理点击，需要结束旧拖选并激活正文选区。
        self.end_text_drag();
        self.focus_scroll_suspended = false;
        self.editor.preferred_x.set(None);
        self.editor.caret_on = true;
        self.selected_picture = Some(start);
        let range = alt_range.unwrap_or(start..start);
        self.editor.selection = Selection {
            anchor: range.start,
            head: range.end,
        };
        self.editor.focus.focus(window);
        cx.notify();
    }

    fn open_picture_context_menu(
        &mut self,
        start: usize,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_editor_right_click(
            pos,
            Some(context::ExplicitRightClickTarget::Picture(start)),
            window,
            cx,
        );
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
        if let Some(ref l) = lang
            && !l.trim().is_empty()
        {
            self.last_code_lang = Some(l.trim().to_owned());
        }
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

    fn is_readonly(&self) -> bool {
        self.readonly
    }
}

impl TableHost for EditorView {
    type RichCellProjection = Projection;

    fn table_state(&self) -> &TableState {
        &self.table
    }

    fn table_state_mut(&mut self) -> &mut TableState {
        &mut self.table
    }

    fn editor_source(&self) -> bool {
        self.editor.source
    }

    fn editor_scale(&self) -> EditorScale {
        self.scale
    }

    fn overlay_blocked(&self) -> bool {
        self.overlay_blocked
    }

    fn is_readonly(&self) -> bool {
        self.readonly
    }

    fn is_text_dragging(&self) -> bool {
        !matches!(self.editor.text_drag, state::TextDrag::Idle)
    }

    fn render_epoch(&self) -> u64 {
        self.render_epoch
    }

    fn focus_readonly_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        self.focus_scroll_suspended = false;
        self.preview_focus_range = Some(range);
        cx.notify();
    }

    fn is_editor_focused(&self, window: &Window) -> bool {
        self.is_edit_focused(window)
    }

    fn caret_visible(&self) -> bool {
        !self.readonly && self.editor.caret_on
    }

    fn doc_len(&self) -> usize {
        self.editor.doc.len()
    }

    fn doc_slice(&self, range: Range<usize>) -> String {
        self.editor.view().0.slice(range)
    }

    fn doc_grapheme_step(&self, offset: usize, forward: bool) -> usize {
        self.editor.view().0.grapheme(offset, forward)
    }

    fn view_syntax(&self) -> Option<&Markdown> {
        self.editor.view_syntax()
    }

    fn doc_selection(&self) -> Selection {
        self.editor.view().1
    }

    fn collapsed_gap_before(&self, row: usize) -> f32 {
        let (doc, _) = self.editor.view();
        let line = self.editor.view_rows().range(doc, row).0;
        let block_metrics = self.scale.block_metrics();
        layout::collapsed_gap_before_with(self.editor.view_syntax(), doc, line, &block_metrics)
    }

    fn replace_table(&mut self, range: Range<usize>, encoded: &str, cx: &mut Context<Self>) {
        self.replace_table(range, encoded, cx);
    }

    fn replace_cell_span(
        &mut self,
        range: Range<usize>,
        text: &str,
        selection: Selection,
        cx: &mut Context<Self>,
    ) {
        self.replace_cell_span(range, text, selection, cx);
    }

    fn delete_table_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        self.replace(range, "", cx);
    }

    fn set_caret(&mut self, offset: usize) {
        self.editor.selection = Selection::caret(offset);
    }

    fn set_selection(&mut self, selection: Selection, reveal: bool) {
        self.editor.selection = selection;
        self.editor.caret_on = true;
        if reveal {
            self.editor.reveal(selection.head);
        }
    }

    fn reveal_offset(&mut self, offset: usize) {
        self.editor.reveal(offset);
    }

    fn focus_editor(&self, window: &mut Window) {
        self.editor.focus.focus(window);
    }

    fn start_cell_text_drag(&mut self, pos: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        self.editor.reveal_freeze = self.capture_reveal_snapshot(window);
        self.editor.text_drag = state::TextDrag::Pressed(pos);
        self.editor.expanded_inline = None;
        cx.notify();
    }

    fn cancel_text_drag(&mut self) {
        self.editor.text_drag = state::TextDrag::Idle;
        self.editor.reveal_freeze = None;
    }

    fn word_range_in(&self, span: Range<usize>, offset: usize) -> Range<usize> {
        let clamped = offset.clamp(span.start, span.end);
        let text = self.editor.view().0.slice(span.clone());
        let local = (clamped - span.start).min(text.len());
        let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
        let mut s = local;
        while s > 0 {
            let Some(ch) = text[..s].chars().next_back() else {
                break;
            };
            if !is_word(ch) {
                break;
            }
            s -= ch.len_utf8();
        }
        let mut e = local;
        while e < text.len() {
            let Some(ch) = text[e..].chars().next() else {
                break;
            };
            if !is_word(ch) {
                break;
            }
            e += ch.len_utf8();
        }
        if s == e && e < text.len() {
            e += text[e..].chars().next().map_or(0, char::len_utf8);
        }
        (span.start + s)..(span.start + e)
    }

    fn move_out_of_table(
        &mut self,
        table_range: Range<usize>,
        forward: bool,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let doc_len = self.editor.doc.len();
        let target = if forward {
            if table_range.end < doc_len {
                let line = self.editor.doc.line_at(table_range.end);
                self.editor.doc.line_start(line)
            } else {
                doc_len
            }
        } else if table_range.start > 0 {
            let prev_end = table_range.start.saturating_sub(1);
            let line = self.editor.doc.line_at(prev_end);
            self.editor.doc.line_end(line)
        } else {
            0
        };
        self.editor.selection = if extend {
            Selection {
                anchor: self.editor.selection.anchor,
                head: target,
            }
        } else {
            Selection::caret(target)
        };
        self.editor.caret_on = true;
        self.editor.reveal(target);
        self.editor.focus.focus(window);
        cx.notify();
    }

    fn project_cell_text(
        &self,
        span: Range<usize>,
        syntax: Option<&Markdown>,
        text_color: Rgba,
        is_header: bool,
        doc_sel: Option<&Range<usize>>,
        reveal_for_caret: bool,
        force_rich: bool,
        measure_only: bool,
        theme: &Theme,
        window: &Window,
    ) -> table::ProjectedCell<Self::RichCellProjection> {
        if !measure_only {
            self.math_renderer.set_scale_factor(window.scale_factor());
        }
        let (doc, _) = self.editor.view();
        let raw = doc.slice(span.clone());
        let revealed = if reveal_for_caret && let Some(md) = syntax {
            let focused = self.is_edit_focused(window);
            let ctx = self.reveal_context(md, focused);
            let freeze = self.active_reveal_freeze();
            reveal::resolve_cell_reveals(&ctx, freeze, &span)
        } else {
            Vec::new()
        };
        let marked = self.editor.composition.as_ref().map(|ime| &ime.marked);
        let mut projection = Projection::new(
            &raw,
            span.start,
            syntax,
            &revealed,
            marked,
            layout::RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            theme,
            self.scale,
            &[],
            None,
        );
        self.attach_inline_math_images(
            &mut projection,
            syntax,
            &span,
            px(self.scale.grid_font_size()),
            theme.dark,
            measure_only,
        );
        let selection_display = projection.apply_cell_styling(text_color, is_header, doc_sel, theme);
        if !force_rich && !projection.needs_rich_layout() && selection_display.is_none() {
            table::ProjectedCell {
                display: projection.display,
                runs: projection.runs,
                rich: None,
                pill_pad_x: 0.,
                selection: selection_display,
            }
        } else {
            projection.use_table_typography(self.scale);
            let pill_pad_x = projection.max_pill_pad_x();
            table::ProjectedCell {
                display: projection.display.clone(),
                runs: Vec::new(),
                rich: Some(projection),
                pill_pad_x,
                selection: selection_display,
            }
        }
    }

    fn rich_cell_width(&self, cell: &Projection, window: &Window) -> Pixels {
        projection::shape_rich_row(cell, Pixels::MAX, window)
            .iter()
            .map(projection::RichSubline::width)
            .max()
            .unwrap_or(px(0.))
    }

    fn render_rich_cell(
        &self,
        table_start: usize,
        cell_id: table::Cell,
        _span: Range<usize>,
        cell: &Projection,
        selection: Option<Range<usize>>,
        caret: Option<(usize, bool)>,
        width: Pixels,
        alignment: pumice_core::Alignment,
        record_layout: bool,
        theme: Theme,
        window: &Window,
    ) -> AnyElement {
        let cell_layouts = record_layout.then(|| self.cell_layouts.clone());
        let sel_color = self.selection_paint_color(&theme, window);
        render::render_rich_cell(
            table_start,
            cell_id,
            cell,
            selection,
            sel_color,
            caret,
            width,
            alignment,
            cell_layouts,
            self.render_epoch,
            theme,
            window,
        )
    }

    fn cell_hit_offset(
        &self,
        table_start: usize,
        cell_id: table::Cell,
        pos: Point<Pixels>,
    ) -> Option<usize> {
        let map = self.cell_layouts.borrow();
        let entry = map.get(&(table_start, cell_id))?;
        if self.render_epoch > 0 && entry.render_epoch != self.render_epoch {
            return None;
        }
        Some(geometry::rich_cell_hit_offset(
            &entry.sublines,
            &entry.projection,
            entry.bounds,
            entry.alignment,
            pos,
        ))
    }

    fn cell_caret_bounds(
        &self,
        table_start: usize,
        cell_id: table::Cell,
        offset: usize,
    ) -> Option<Bounds<Pixels>> {
        let map = self.cell_layouts.borrow();
        let entry = map.get(&(table_start, cell_id))?;
        Some(geometry::rich_cell_caret_bounds(
            &entry.sublines,
            &entry.projection,
            entry.bounds,
            entry.alignment,
            offset,
            entry.scale_factor,
        ))
    }

    fn cell_vertical_step(
        &self,
        table_start: usize,
        cell_id: table::Cell,
        offset: usize,
        preferred_x: Option<f32>,
        dir: isize,
    ) -> Option<usize> {
        let map = self.cell_layouts.borrow();
        let entry = map.get(&(table_start, cell_id))?;
        geometry::rich_cell_vertical_step(
            &entry.sublines,
            &entry.projection,
            entry.bounds,
            entry.alignment,
            offset,
            preferred_x,
            dir,
        )
    }

    fn open_table_context_menu(
        &mut self,
        table_range: Range<usize>,
        cell: table::Cell,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_editor_right_click(
            pos,
            Some(context::ExplicitRightClickTarget::TableCell { table_range, cell }),
            window,
            cx,
        );
    }
}

#[cfg(test)]
mod toolbar_snapshot_tests {
    use super::{doc_is_in_literal_or_hr, doc_span_contains_caret};
    use pumice_core::{Document, Markdown, MarkdownOptions};

    #[test]
    fn doc_span_contains_caret_handles_multibyte_utf8_and_trailing_newline() {
        // 含中文末尾无换行符：验证零拷贝字节访问不会在多字节字符边界 panic。
        let text = "# 中文标题";
        let doc = Document::new(text);
        let md = Markdown::parse_with(text, MarkdownOptions::all());
        assert!(doc_span_contains_caret(&doc, &md.headings[0].range, text.len()));

        // 标题/分割线/公式块/表格后紧跟下一行行首不再 off-by-one。
        let multi = "# 中文标题\n正文\n\n---\n下一行\n$$\nx+1\n$$\n公式后";
        let doc = Document::new(multi);
        let md = Markdown::parse_with(multi, MarkdownOptions::all());
        let body_at = multi.find("正文").unwrap();
        let after_rule = multi.find("下一行").unwrap();
        let after_math = multi.find("公式后").unwrap();

        assert!(!doc_span_contains_caret(&doc, &md.headings[0].range, body_at));
        assert!(doc_is_in_literal_or_hr(&doc, &md, multi.find("---").unwrap() + 1));
        assert!(!doc_is_in_literal_or_hr(&doc, &md, after_rule));
        assert!(doc_is_in_literal_or_hr(&doc, &md, multi.find("x+1").unwrap()));
        assert!(!doc_is_in_literal_or_hr(&doc, &md, after_math));
    }

    #[test]
    fn selection_visual_preserves_active_highlight_for_overlays_and_dims_on_blur() {
        let light = crate::ui::theme::light();
        let active_sel: gpui::Hsla = light.states.sel.into();

        // 编辑器聚焦时：Active 全强度
        assert_eq!(
            super::resolve_selection_visual(true, false),
            super::SelectionVisual::Active
        );
        assert_eq!(super::resolve_selection_color(true, false, &light), active_sel);

        // 右键菜单/工具栏菜单等依附浮层打开导致编辑器失焦时：仍保持 Active 全强度
        assert_eq!(
            super::resolve_selection_visual(false, true),
            super::SelectionVisual::Active
        );
        assert_eq!(super::resolve_selection_color(false, true, &light), active_sel);

        // 真正失焦（焦点移至侧边栏/查找栏/其他窗口）时：柔和失焦高亮（可见但透明减半）
        assert_eq!(
            super::resolve_selection_visual(false, false),
            super::SelectionVisual::Inactive
        );
        let inactive = super::resolve_selection_color(false, false, &light);
        assert!(inactive.a > 0.0 && inactive.a < active_sel.a);
    }
}
