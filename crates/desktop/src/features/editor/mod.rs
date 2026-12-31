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
mod hosts;
mod html_edit;
mod html_parse;
mod html_render;
mod image_decode;
mod input;
pub mod layout;
mod lifecycle;
mod lightbox;
mod live_render;
mod math_edit;
mod math_render;
mod offset;
mod parse;
pub mod picture;
mod picture_probe;
mod picture_wrap;
mod preview_state;
pub mod projection;
mod render;
mod reveal;
mod scroll;
mod source_reveal;
mod state;
mod svg_raster;
mod toolbar;

use std::{
    cell::RefCell,
    collections::HashMap,
    ops::Range,
    path::PathBuf,
    rc::Rc,
    time::Instant,
};

use gpui::*;
use pumice_core::{AlertKind, EditOptions, MarkdownOptions};
use pumice_storage::EditorSettings;

use self::{
    code_block::CodeBlockState,
    projection::Projection,
    toolbar::doc_span_contains_caret,
};
use crate::features::{outline::Entry as OutlineEntry, table::{self, TableState}};
use crate::ui::{
    anim::HoverAnimator,
    icons,
    inline_code::CodeTextLayout,
    theme::{ActiveTheme, EditorScale, Theme, metrics},
};

pub use commands::TableContextAction;
pub use context::{
    ContextBlockKind, ContextImage, ContextRawBlockKind, ContextTable, EditorContextMenuRequest,
    EditorContextSnapshot, SaveMediaKind,
};
pub use pumice_core::{DocStats, SelectionStats, count_selection_stats};
pub use state::{EditorState, PrebuiltDocument};
pub use toolbar::{EditorToolbarSnapshot, ToolbarBlockKind, ToolbarListKind};

/// 外部文件拖放悬停或释放时的文档命中目标。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropTarget {
    /// 命中已有图片预览或语法区间（闭合 `)` 末尾除外），释放时替换其 `src` 并选中 `alt`。
    Picture(Range<usize>),
    /// 命中正文/表格/HTML 字节偏移，释放时在该处插入。
    Offset(usize),
}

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

/// `[TOC]` 目录块帧间排版缓存：避免 500+ 标题文档在滚动/重绘时每帧全量重塑形。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct TocCacheKey {
    pub toc_start: usize,
    pub generation: u64,
    pub parsed_revision: u64,
    pub width_bits: u32,
    pub dark: bool,
    pub text_scale_bits: u32,
    pub zoom_scale_bits: u32,
    pub show_br_tags: bool,
    pub ignore_line_break: bool,
    pub tab_size: u8,
}

pub(super) struct CachedTocRow {
    pub offset: usize,
    pub indent: Pixels,
    pub content_w: Pixels,
    pub height: Pixels,
    pub line_height: Pixels,
    pub hovered: bool,
    pub projection: Rc<Projection>,
    pub sublines: Rc<Vec<projection::RichSubline>>,
}

pub(super) struct TocRenderCache {
    pub key: TocCacheKey,
    pub rows: Vec<CachedTocRow>,
}

/// 表格单元格最近一次渲染的富文本排版快照，用于精准点击命中、光标绘制与 IME 定位。
pub(super) struct CachedCellLayout {
    pub bounds: Bounds<Pixels>,
    pub sublines: Rc<Vec<projection::RichSubline>>,
    pub projection: Projection,
    pub alignment: pumice_core::Alignment,
    pub scale_factor: f32,
    pub render_epoch: u64,
}

const MAX_CELL_SHAPE_CACHE: usize = 4096;

#[derive(Clone, Debug)]
pub enum EditorEvent {
    OutlineChanged(Vec<OutlineEntry>),
    TopOffsetChanged(usize),
    DocEdited,
    Interacted,
    PasteImageBytes {
        bytes: Vec<u8>,
        extension: &'static str,
    },
    PasteFiles(Vec<PathBuf>),
    PasteRichHtml {
        html_fragment: String,
        source_url: Option<String>,
        plain: Option<String>,
    },
    WebImagesPasted(Vec<String>),
    SourceToggled,
    ZoomWheelStep(i32),
    Notice(String),
    OpenContextMenu(context::EditorContextMenuRequest),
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

/// 编辑器内链接悬停提示、链接定义 Ctrl 悬停态与脚注预览浮层状态容器。
#[derive(Default)]
struct HoverTipState {
    link_tip: Option<SharedString>,
    hovered_def_url: bool,
    hovered_eq_link: bool,
    ctrl_down: bool,
    footnote_tip: Option<FootnoteTipState>,
    footnote_tip_timer: Option<Task<()>>,
    hovered_toc: Option<(usize, usize)>,
}

impl HoverTipState {
    fn clear_footnote(&mut self) {
        self.footnote_tip_timer.take();
        self.footnote_tip = None;
    }

    /// 切换/重载文档时清空链接提示与脚注浮层（保留硬件修饰键 `ctrl_down`）。
    fn reset_for_document(&mut self) {
        self.link_tip = None;
        self.hovered_def_url = false;
        self.hovered_eq_link = false;
        self.hovered_toc = None;
        self.clear_footnote();
    }
}

/// 专注模式与打字机居中模式相关的视口运行态容器。
struct TypewriterViewState {
    /// 预览 + 专注模式同时开启时的当前高亮目标范围（`None` 表示全部正常显示）。
    preview_focus_range: Option<Range<usize>>,
    /// 打字机 + 专注模式同时开启时，滚轮滚动或拖动滚动条临时解除专注淡化。
    focus_scroll_suspended: bool,
    pending_center: bool,
    last_caret: Option<usize>,
    reveal_budget: u8,
    cached_viewport_h: std::cell::Cell<f32>,
}

impl Default for TypewriterViewState {
    fn default() -> Self {
        Self {
            preview_focus_range: None,
            focus_scroll_suspended: false,
            pending_center: false,
            last_caret: None,
            reveal_budget: 0,
            cached_viewport_h: std::cell::Cell::new(0.0),
        }
    }
}

impl TypewriterViewState {
    fn reset_for_document(&mut self, effective_typewriter: bool) {
        self.preview_focus_range = None;
        self.focus_scroll_suspended = false;
        self.last_caret = None;
        self.reveal_budget = 0;
        self.pending_center = effective_typewriter;
    }

    fn enter_readonly(&mut self) {
        self.pending_center = false;
        self.reveal_budget = 0;
        self.last_caret = None;
    }
}

pub struct EditorView {
    pub editor: EditorState,
    pub table: TableState,
    pub code_block: CodeBlockState,
    code_scroll: code_block::CodeScrollState,
    pub markdown_options: MarkdownOptions,
    pub edit_options: EditOptions,
    pub editor_settings: EditorSettings,
    pub markdown_settings: pumice_storage::MarkdownSettings,
    /// 预览/只读模式（对齐 Typora 1.14.9 `Readonly Mode`；窗口级运行态，不持久化）。
    pub readonly: bool,
    typewriter: TypewriterViewState,
    editing_guard_line: Option<usize>,
    pub doc_path: Option<PathBuf>,
    pub sidebar_reserved_w: f32,
    pane_width_override: Option<f32>,
    pub scale: EditorScale,
    pub zoom_by_mouse: bool,
    pub show_live_line_numbers: bool,
    pub content_width_mode: pumice_storage::ContentWidthMode,
    pub content_width_percent: u8,
    pub bottom_inset: f32,
    pub overlay_blocked: bool,
    /// 依附编辑区的非抢占浮层（右键菜单、浮动工具栏菜单、字数统计、文件/视图菜单）是否打开。
    pub preserve_active_selection: bool,
    /// 右键菜单打开期间，即使菜单接管键盘焦点仍保持该标签页光标可见。
    pub preserve_active_caret: bool,
    hover_tip: HoverTipState,
    math: math_edit::MathFeatureState,
    diagram: diagram_edit::DiagramFeatureState,
    html: html_edit::HtmlFeatureState,
    suggest: emoji_suggest::InlineSuggestState,
    source_reveals: Rc<RefCell<source_reveal::SourceRevealAnimator>>,
    picture: picture::PictureRuntimeState,
    cell_layouts: Rc<RefCell<HashMap<(usize, table::Cell), CachedCellLayout>>>,
    cell_shapes: RefCell<HashMap<projection::RichShapeCacheKey, Rc<Vec<projection::RichSubline>>>>,
    toc_cache: RefCell<Option<TocRenderCache>>,
    caret_slot: crate::ui::caret::CaretSlot,
    caret_overlay: Entity<crate::ui::caret::CaretOverlay>,
    render_epoch: u64,
    last_outline_sync: Option<Option<usize>>,
    hover: HoverAnimator,
    _focus_subs: [Subscription; 2],
}

impl EventEmitter<EditorEvent> for EditorView {}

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
        let caret_slot: crate::ui::caret::CaretSlot = Rc::new(RefCell::new(None));
        let caret_overlay = cx.new(|_| crate::ui::caret::CaretOverlay::new(caret_slot.clone()));
        let focus = editor.focus.clone();
        let on_focus = cx.on_focus(&focus, window, |this, _, cx| this.start_blink(cx));
        let on_blur = cx.on_blur(&focus, window, |this, window, cx| {
            if !window.is_window_active() {
                this.pause_blink_for_inactive_window(cx);
            } else {
                this.stop_blink(cx);
            }
        });
        cx.on_release(|this, cx| {
            for image in this.html.svg_renderer.take_rasters() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        Self {
            editor,
            table: TableState::default(),
            code_block: CodeBlockState::default(),
            code_scroll: code_block::CodeScrollState::default(),
            markdown_options,
            edit_options,
            editor_settings,
            markdown_settings,
            readonly: false,
            typewriter: TypewriterViewState::default(),
            editing_guard_line: None,
            doc_path: None,
            sidebar_reserved_w: 0.0,
            pane_width_override: None,
            scale: EditorScale::default(),
            zoom_by_mouse: false,
            show_live_line_numbers: false,
            content_width_mode: pumice_storage::ContentWidthMode::Comfortable,
            content_width_percent: pumice_storage::DEFAULT_CONTENT_WIDTH_PERCENT,
            bottom_inset: metrics::CONTENT_FOOTER_H + 8.0,
            overlay_blocked: false,
            preserve_active_selection: false,
            preserve_active_caret: false,
            hover_tip: HoverTipState::default(),
            math: math_edit::MathFeatureState::new(),
            diagram: diagram_edit::DiagramFeatureState::new(cx.text_system().clone()),
            html: html_edit::HtmlFeatureState::new(),
            suggest: emoji_suggest::InlineSuggestState::default(),
            source_reveals: Rc::new(RefCell::new(source_reveal::SourceRevealAnimator::default())),
            picture: picture::PictureRuntimeState::new(cx),
            cell_layouts: Rc::new(RefCell::new(HashMap::new())),
            cell_shapes: RefCell::new(HashMap::new()),
            toc_cache: RefCell::new(None),
            caret_slot,
            caret_overlay,
            render_epoch: 0,
            last_outline_sync: None,
            hover: HoverAnimator::default(),
            _focus_subs: [on_focus, on_blur],
        }
    }

    /// 复用单元格富文本 `RichSubline` 塑形缓存，避免表格滚屏/悬停/他格输入重复调用 DirectWrite。
    pub(super) fn shape_cell_cached(
        &self,
        cell: &Projection,
        width: Pixels,
        window: &Window,
    ) -> Rc<Vec<projection::RichSubline>> {
        if let Some(key) = cell.rich_shape_cache_key(width, window.scale_factor()) {
            if let Some(hit) = self.cell_shapes.borrow().get(&key) {
                return Rc::clone(hit);
            }
            let shaped = Rc::new(projection::shape_rich_row(cell, width, window));
            let mut cache = self.cell_shapes.borrow_mut();
            if cache.len() >= MAX_CELL_SHAPE_CACHE {
                cache.clear();
            }
            cache.insert(key, Rc::clone(&shaped));
            return shaped;
        }
        Rc::new(projection::shape_rich_row(cell, width, window))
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

    #[inline]
    pub(super) fn is_edit_focused(&self, window: &Window) -> bool {
        !self.readonly
            && (self.editor.focus.is_focused(window)
                || (self.preserve_active_caret && window.is_window_active()))
    }

    #[inline]
    pub(super) fn should_show_caret(&self, window: &Window) -> bool {
        self.is_edit_focused(window)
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

    /// 供打字机 + 专注模式同时开启时：在滚轮滚动或拖动滚动条时临时解除专注淡化。
    pub(super) fn suspend_focus_on_scroll(&mut self, cx: &mut Context<Self>) {
        if self.editor_settings.focus_mode
            && self.effective_typewriter_mode()
            && !self.typewriter.focus_scroll_suspended
        {
            self.typewriter.focus_scroll_suspended = true;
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

    pub fn set_sidebar_reserved_width(&mut self, width: f32) {
        self.sidebar_reserved_w = width;
    }

    /// 实时模式下当前文档生效的物理行号槽宽度（关闭或源码模式返回 `0.0`）。
    #[inline]
    pub(super) fn live_gutter_width_px(&self) -> f32 {
        if !self.editor.source && self.show_live_line_numbers {
            layout::live_gutter_width(self.editor.doc.line_count(), self.scale)
        } else {
            0.0
        }
    }

    /// 结合编辑区可用宽度、宽度档位/自定义百分比及实时行号槽计算正文列宽（整数像素）。
    pub(super) fn resolve_content_width_for_pane(&self, pane_width: f32) -> f32 {
        metrics::resolve_doc_content_width(
            pane_width,
            self.content_width_mode,
            self.content_width_percent,
            self.live_gutter_width_px(),
        )
    }

    /// 热更新实时模式行号开关与文本展示宽度设置。
    pub fn apply_layout_display_settings(
        &mut self,
        show_live_line_numbers: bool,
        mode: pumice_storage::ContentWidthMode,
        percent: u8,
        cx: &mut Context<Self>,
    ) {
        let clamped_pct = percent.clamp(
            pumice_storage::MIN_CONTENT_WIDTH_PERCENT,
            pumice_storage::MAX_CONTENT_WIDTH_PERCENT,
        );
        if self.show_live_line_numbers == show_live_line_numbers
            && self.content_width_mode == mode
            && self.content_width_percent == clamped_pct
        {
            return;
        }
        self.show_live_line_numbers = show_live_line_numbers;
        self.content_width_mode = mode;
        self.content_width_percent = clamped_pct;
        cx.notify();
    }

    /// 双屏以实际分栏宽度计算正文列宽，单屏沿用窗口宽度。
    pub fn set_pane_width(&mut self, width: Option<f32>, cx: &mut Context<Self>) {
        if self.pane_width_override != width {
            self.pane_width_override = width;
            cx.notify();
        }
    }

    fn pane_content_width(&self) -> Option<f32> {
        self.pane_width_override
            .map(|width| self.resolve_content_width_for_pane(width))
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
        preserve_active_caret: bool,
        cx: &mut Context<Self>,
    ) {
        let was_preserving_caret = self.preserve_active_caret;
        if self.overlay_blocked != blocked
            || self.preserve_active_selection != preserve_active_selection
            || self.preserve_active_caret != preserve_active_caret
        {
            self.overlay_blocked = blocked;
            self.preserve_active_selection = preserve_active_selection;
            self.preserve_active_caret = preserve_active_caret;
            if preserve_active_caret && !was_preserving_caret {
                // 右键菜单打开期间保持光标正常 530ms 闪烁（含未聚焦标签页直接右键场景）。
                self.caret_overlay
                    .update(cx, |overlay, cx| overlay.start_blink(cx));
            } else if !preserve_active_caret && was_preserving_caret {
                // 菜单关闭后先停止任务：若回到编辑器则由 on_focus 重启闪烁，若去侧栏/标题栏则零空转。
                self.caret_overlay
                    .update(cx, |overlay, cx| overlay.stop_blink(cx));
            }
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
        if self
            .hover
            .set_hover_member(key, member, hovered, Instant::now())
        {
            cx.notify();
        }
    }
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.hover.advance(Instant::now()) {
            window.request_animation_frame();
        }
        self.suggest.emoji.scroll.advance(window);
        let vp_w = window.viewport_size().width;
        let width = self.pane_content_width().map(px).unwrap_or_else(|| {
            let pane_w = (f32::from(vp_w) - self.sidebar_reserved_w).max(0.0);
            px(self.resolve_content_width_for_pane(pane_w))
        });
        if self.picture.lightbox.is_some() {
            let dark = cx.theme().dark;
            self.sync_lightbox_theme(dark, cx);
            self.watch_math(cx);
            self.watch_diagrams(cx);
        }
        let lightbox = self.picture.lightbox.clone();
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

#[cfg(test)]
mod tests {
    use super::{
        HoverTipState, SelectionVisual, TypewriterViewState, emoji_suggest, html_edit, math_edit,
        resolve_selection_color, resolve_selection_visual,
    };
    use pumice_core::MathKind;

    #[test]
    fn selection_visual_preserves_active_highlight_for_overlays_and_dims_on_blur() {
        let light = crate::ui::theme::light();
        let active_sel: gpui::Hsla = light.states.sel.into();

        // 编辑器聚焦时：Active 全强度
        assert_eq!(resolve_selection_visual(true, false), SelectionVisual::Active);
        assert_eq!(resolve_selection_color(true, false, &light), active_sel);

        // 右键菜单/工具栏菜单等依附浮层打开导致编辑器失焦时：仍保持 Active 全强度
        assert_eq!(resolve_selection_visual(false, true), SelectionVisual::Active);
        assert_eq!(resolve_selection_color(false, true, &light), active_sel);

        // 真正失焦（焦点移至侧边栏/查找栏/其他窗口）时：柔和失焦高亮（可见但透明减半）
        assert_eq!(
            resolve_selection_visual(false, false),
            SelectionVisual::Inactive
        );
        let inactive = resolve_selection_color(false, false, &light);
        assert!(inactive.a > 0.0 && inactive.a < active_sel.a);
    }

    #[test]
    fn sub_feature_states_shift_and_reset_consistently() {
        // HoverTipState::reset_for_document 保留硬件修饰键 ctrl_down
        let mut tip = HoverTipState {
            link_tip: Some("https://example.com".into()),
            hovered_def_url: true,
            hovered_eq_link: true,
            ctrl_down: true,
            footnote_tip: None,
            footnote_tip_timer: None,
            hovered_toc: Some((0, 12)),
        };
        tip.reset_for_document();
        assert!(tip.link_tip.is_none());
        assert!(!tip.hovered_def_url);
        assert!(!tip.hovered_eq_link);
        assert!(tip.hovered_toc.is_none());
        assert!(tip.ctrl_down);

        // TypewriterViewState 重置与只读进入
        let mut tw = TypewriterViewState::default();
        tw.preview_focus_range = Some(0..10);
        tw.focus_scroll_suspended = true;
        tw.last_caret = Some(42);
        tw.reveal_budget = 2;
        tw.reset_for_document(true);
        assert!(tw.preview_focus_range.is_none());
        assert!(!tw.focus_scroll_suspended);
        assert!(tw.pending_center);
        assert!(tw.last_caret.is_none());
        assert_eq!(tw.reveal_budget, 0);

        tw.last_caret = Some(12);
        tw.reveal_budget = 2;
        tw.enter_readonly();
        assert!(!tw.pending_center);
        assert!(tw.last_caret.is_none());
        assert_eq!(tw.reveal_budget, 0);

        // MathFeatureState StickyLeft 偏移与 reset
        let mut math = math_edit::MathFeatureState::new();
        math.edit = Some((MathKind::Display, 20));
        math.press = Some(20);
        math.on_edit(&(20..20), 4);
        assert_eq!(math.edit, Some((MathKind::Display, 20)));
        math.on_edit(&(10..15), 2);
        assert_eq!(math.edit, Some((MathKind::Display, 17)));
        math.reset_for_document();
        assert!(math.edit.is_none());
        assert!(math.press.is_none());

        // HtmlFeatureState StickyLeft 偏移、clear_edit_session 与 reset
        let mut html = html_edit::HtmlFeatureState::new();
        html.edit = Some(30);
        html.press = Some(html_edit::HtmlPressPending {
            block_start: 30,
            clickable_to_open: true,
            anchor_src: Some(32),
        });
        html.on_edit(&(10..20), 0);
        assert_eq!(html.edit, Some(20));
        html.clear_edit_session(false);
        assert!(html.edit.is_none());
        assert!(html.press.is_some());
        html.clear_edit_session(true);
        assert!(html.press.is_none());

        // InlineSuggestState StickyLeft 偏移与 clear_all
        let mut suggest = emoji_suggest::InlineSuggestState::default();
        suggest.emoji_edit = Some(15);
        suggest.emoji_press = Some(15..22);
        suggest.emoji.dismissed_colon = Some(15);
        suggest.fence.dismissed_line = Some(3);
        suggest.on_edit(&(0..5), 8);
        assert_eq!(suggest.emoji_edit, Some(18));
        suggest.clear_all();
        assert!(suggest.emoji_edit.is_none());
        assert!(suggest.emoji_press.is_none());
        assert!(suggest.emoji.dismissed_colon.is_none());
        assert!(suggest.fence.dismissed_line.is_none());
    }
}
