use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ops::Range,
    rc::Rc,
    time::Duration,
};

use gpui::{prelude::*, *};
use pumice_core::{
    BlockTree, CodeBlock, Continuation, Document, HighlightToken, Markdown, MarkdownOptions,
    Selection, Style as MarkdownStyle, TokenKind, continuation, dedent_line, highlight_block,
    indent_line, indent_step, parse_prefix, prefix_boundary, renumber,
};

/// 同步解析与同步重排的上限：超过后交给后台解析，编辑路径不再做全文扫描。
pub const SYNC_PARSE_LIMIT: usize = 64 * 1024;

use crate::{
    anim, icons, layout,
    layout::RenderMode,
    outline,
    rows::Rows,
    search,
    theme::{Theme, fade, metrics, mix},
    workspace::{Tip, Workspace, hover_handler},
};

actions!(
    editor,
    [
        Left,
        Right,
        Up,
        Down,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        Home,
        End,
        SelectHome,
        SelectEnd,
        Start,
        Finish,
        Backspace,
        Delete,
        Enter,
        SoftBreak,
        ExitCodeBlock,
        Tab,
        BackTab,
        SelectAll,
        Copy,
        Cut,
        Paste,
        Undo,
        Redo,
        ToggleSource,
        ToggleSidebar,
        Save,
        SaveAs,
        Open,
        New,
        InsertPicture,
        Find,
        SearchFiles,
        OpenFolder,
        Bold,
        Italic,
        Underline,
        InlineCode,
        Strike,
        InsertLink,
        ClearFormat,
        Paragraph,
        PromoteHeading,
        DemoteHeading,
        Quote,
        OrderedList,
        UnorderedList,
        InsertTable,
        Heading1,
        Heading2,
        Heading3,
        Heading4,
        Heading5,
        Heading6,
        CopyPlain,
        InsertCodeFence,
        Palette,
        Dismiss
    ]
);

pub fn bindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("left", Left, Some("Editor")),
        KeyBinding::new("right", Right, Some("Editor")),
        KeyBinding::new("up", Up, Some("Editor")),
        KeyBinding::new("down", Down, Some("Editor")),
        KeyBinding::new("shift-left", SelectLeft, Some("Editor")),
        KeyBinding::new("shift-right", SelectRight, Some("Editor")),
        KeyBinding::new("shift-up", SelectUp, Some("Editor")),
        KeyBinding::new("shift-down", SelectDown, Some("Editor")),
        KeyBinding::new("home", Home, Some("Editor")),
        KeyBinding::new("end", End, Some("Editor")),
        KeyBinding::new("shift-home", SelectHome, Some("Editor")),
        KeyBinding::new("shift-end", SelectEnd, Some("Editor")),
        KeyBinding::new("ctrl-home", Start, Some("Editor")),
        KeyBinding::new("ctrl-end", Finish, Some("Editor")),
        KeyBinding::new("backspace", Backspace, Some("Editor")),
        KeyBinding::new("delete", Delete, Some("Editor")),
        KeyBinding::new("enter", Enter, Some("Editor")),
        KeyBinding::new("shift-enter", SoftBreak, Some("Editor")),
        KeyBinding::new("ctrl-enter", ExitCodeBlock, Some("Editor")),
        KeyBinding::new("tab", Tab, Some("Editor")),
        KeyBinding::new("shift-tab", BackTab, Some("Editor")),
        KeyBinding::new("ctrl-a", SelectAll, Some("Editor")),
        KeyBinding::new("ctrl-b", Bold, Some("Editor")),
        KeyBinding::new("ctrl-i", Italic, Some("Editor")),
        KeyBinding::new("ctrl-u", Underline, Some("Editor")),
        KeyBinding::new("ctrl-shift-`", InlineCode, Some("Editor")),
        KeyBinding::new("alt-shift-5", Strike, Some("Editor")),
        KeyBinding::new("ctrl-k", InsertLink, Some("Editor")),
        KeyBinding::new("ctrl-\\", ClearFormat, Some("Editor")),
        KeyBinding::new("ctrl-0", Paragraph, Some("Editor")),
        KeyBinding::new("ctrl-=", PromoteHeading, Some("Editor")),
        KeyBinding::new("ctrl--", DemoteHeading, Some("Editor")),
        KeyBinding::new("ctrl-shift-q", Quote, Some("Editor")),
        KeyBinding::new("ctrl-shift-[", OrderedList, Some("Editor")),
        KeyBinding::new("ctrl-shift-]", UnorderedList, Some("Editor")),
        KeyBinding::new("ctrl-t", InsertTable, Some("Editor")),
        KeyBinding::new("ctrl-1", Heading1, Some("Editor")),
        KeyBinding::new("ctrl-2", Heading2, Some("Editor")),
        KeyBinding::new("ctrl-3", Heading3, Some("Editor")),
        KeyBinding::new("ctrl-4", Heading4, Some("Editor")),
        KeyBinding::new("ctrl-5", Heading5, Some("Editor")),
        KeyBinding::new("ctrl-6", Heading6, Some("Editor")),
        KeyBinding::new("ctrl-shift-c", CopyPlain, Some("Editor")),
        KeyBinding::new("ctrl-shift-k", InsertCodeFence, Some("Editor")),
        KeyBinding::new("ctrl-c", Copy, Some("Editor")),
        KeyBinding::new("ctrl-x", Cut, Some("Editor")),
        KeyBinding::new("ctrl-v", Paste, Some("Editor")),
        KeyBinding::new("ctrl-z", Undo, Some("Editor")),
        KeyBinding::new("ctrl-y", Redo, Some("Editor")),
        KeyBinding::new("ctrl-shift-z", Redo, Some("Editor")),
        KeyBinding::new("ctrl-/", ToggleSource, None),
        KeyBinding::new("ctrl-shift-l", ToggleSidebar, None),
        KeyBinding::new("ctrl-f", Find, None),
        KeyBinding::new("ctrl-shift-f", SearchFiles, None),
        KeyBinding::new("ctrl-shift-o", OpenFolder, None),
        KeyBinding::new("ctrl-shift-p", Palette, None),
        KeyBinding::new("ctrl-shift-i", InsertPicture, None),
        KeyBinding::new("ctrl-s", Save, None),
        KeyBinding::new("ctrl-shift-s", SaveAs, None),
        KeyBinding::new("ctrl-o", Open, None),
        KeyBinding::new("ctrl-n", New, None),
        // Esc 统一交给 Workspace 分层处理：命令面板 → 查找条 → 设置页 → 表格 → 输入法预编辑。
        KeyBinding::new("escape", Dismiss, None),
    ]);
}

struct Composition {
    original: Range<usize>,
    view: Document,
    rows: Rows,
    block_tree: BlockTree,
    marked: Range<usize>,
    selection: Selection,
    /// 与 overlay 文本对齐的解析结果：整篇区间按预编辑量平移，不丢弃任何元素。
    /// 这样组合期间标题、加粗、列表、代码卡片、表格与图片都不需要退回纯文本。
    syntax: Option<Markdown>,
}

#[derive(Default)]
enum TextDrag {
    #[default]
    Idle,
    Pressed(Point<Pixels>),
    Selecting,
}

impl TextDrag {
    fn should_extend(&mut self, position: Point<Pixels>) -> bool {
        match self {
            Self::Idle => false,
            // 标记展开会改变同一屏幕坐标对应的字符，按下后的轻微抖动不能触发二次命中。
            Self::Pressed(origin) if (position - *origin).magnitude() <= 2. => false,
            Self::Pressed(_) | Self::Selecting => {
                *self = Self::Selecting;
                true
            }
        }
    }
}

/// 从鼠标按下到松开之间使用的冻结快照；`Idle`（已松开）返回 `None`，回到实时计算。
fn drag_frozen<'a>(
    text_drag: &TextDrag,
    frozen: Option<&'a [Range<usize>]>,
) -> Option<&'a [Range<usize>]> {
    match text_drag {
        TextDrag::Idle => None,
        TextDrag::Pressed(_) | TextDrag::Selecting => frozen,
    }
}

/// 鼠标按下瞬间要冻结的展开集合：保持「按下之前」的显示不变。
///
/// 行内样式直接取按下前选区的揭示集合：`expanded_inline` 粘性 owner 的判定
/// （[`inline_owner_revealed`]）与揭示集合使用同一命中谓词，必然已被包含。
/// 标题前缀是块级标记、单独揭示，这里按同样的「按下前」条件补进来。
fn frozen_at_press(
    syntax: &Markdown,
    doc: &Document,
    selection: Selection,
    focused: bool,
) -> Vec<Range<usize>> {
    let mut frozen = revealed_inline_at(syntax, doc, selection, None);
    if focused
        && selection.range().is_empty()
        && let Some(prefix) = heading_prefix_at(syntax, doc, selection.head)
        && !frozen.contains(&prefix)
    {
        frozen.push(prefix);
    }
    frozen
}

/// 光标所在行的 ATX 标题前缀范围（`# `、`## ` … `###### `）。
///
/// 取法与 `Editor::live_content_start` 一致：`Document::line_end` 已排除行尾换行符。
fn heading_prefix_at(syntax: &Markdown, doc: &Document, offset: usize) -> Option<Range<usize>> {
    let line = doc.line_at(offset.min(doc.len()));
    let start = doc.line_start(line);
    let text = doc.slice(start..doc.line_end(line));
    syntax.heading_prefix_range(start, &text)
}

/// 行内揭示集合：空选区沿用光标语义（含 `span.end`），非空选区只看首尾字符。
///
/// `frozen` 在鼠标按下到松开之间传入，用于保持按下前的展开态：按下瞬间界面不重排，
/// 松开后才按新选区的首尾字符收敛。冻结优先于选区判断，因此按下后选区为空也不会绕过它。
fn revealed_inline_at(
    syntax: &Markdown,
    doc: &Document,
    selection: Selection,
    frozen: Option<&[Range<usize>]>,
) -> Vec<Range<usize>> {
    if let Some(frozen) = frozen {
        return frozen.to_vec();
    }
    let range = selection.range();
    if range.is_empty() {
        return syntax.inline_owners_at(selection.head);
    }
    syntax.inline_revealed_between(range.start, last_char_start(doc, range.end, range.start))
}

/// 选区末个字符的起点：`end` 回退一个字符边界；异常输入时退回 `first`。
fn last_char_start(doc: &Document, end: usize, first: usize) -> usize {
    let end = doc.floor_boundary(end);
    doc.grapheme(end, false).max(first)
}

/// `owner` 是否被选区**直接**命中（首个或末个字符落在其中）。
///
/// 级联出的嵌套子 span 不在这里判定，由调用方配合 `!revealed.contains(owner)` 兜底。
fn inline_owner_revealed(owner: &Range<usize>, doc: &Document, selection: Selection) -> bool {
    let range = selection.range();
    if range.is_empty() {
        return owner.contains(&selection.head) || owner.end == selection.head;
    }
    let last = last_char_start(doc, range.end, range.start);
    [range.start, last]
        .into_iter()
        .any(|offset| owner.start <= offset && offset < owner.end)
}

pub struct Editor {
    pub doc: Document,
    pub selection: Selection,
    pub source: bool,
    pub focus: FocusHandle,
    pub list: ListState,
    rows: Rows,
    block_tree: BlockTree,
    pub parsed: Markdown,
    pub(crate) open_details: std::collections::BTreeSet<usize>,
    /// 解析时一并构建的大纲，避免每次渲染重新分配标题字符串。
    pub outline: Vec<outline::Entry>,
    /// 非空白字符数，随解析任务更新。
    pub words: usize,
    /// 当前查找命中，渲染时按行取交集着色。
    pub hits: Vec<Range<usize>>,
    pub hit: Option<usize>,
    parsed_revision: u64,
    parsed_generation: u64,
    generation: u64,
    parsing: bool,
    queued: Option<Task<()>>,
    composition: Option<Composition>,
    layouts: Rc<RefCell<BTreeMap<usize, Geometry>>>,
    /// 跨行词法高亮缓存：按「代码块起点 + 修订号」缓存整块 token，
    /// 行渲染只做一次查表，不再每行重扫。
    highlights: RefCell<BTreeMap<usize, CachedHighlight>>,
    /// 行排版缓存（按显示行），滚动时复用 shaping 结果。
    shapes: RefCell<BTreeMap<usize, Rc<ShapeEntry>>>,
    expanded_inline: Option<Range<usize>>,
    /// 按下前的行内展开快照：`Pressed`/`Selecting` 期间沿用，松开后丢弃。
    frozen_inline: Option<Vec<Range<usize>>>,
    preferred_x: Cell<Option<Pixels>>,
    text_drag: TextDrag,
    /// 光标当前是否处于可见相位，由聚焦时的定时任务翻转。
    pub caret_on: bool,
    task_toggle_seq: u64,
    task_anim: Option<(usize, bool, u64)>,
}

impl Editor {
    pub fn new(cx: &mut Context<Workspace>) -> Self {
        Self {
            doc: Document::new(""),
            selection: Selection::default(),
            source: false,
            focus: cx.focus_handle(),
            list: ListState::new(1, ListAlignment::Top, px(160.)),
            rows: Rows::default(),
            block_tree: BlockTree::default(),
            parsed: Markdown::default(),
            open_details: Default::default(),
            outline: Vec::new(),
            words: 0,
            hits: Vec::new(),
            hit: None,
            parsed_revision: 0,
            parsed_generation: u64::MAX,
            generation: 0,
            parsing: false,
            queued: None,
            composition: None,
            layouts: Rc::default(),
            highlights: RefCell::default(),
            shapes: RefCell::default(),
            expanded_inline: None,
            frozen_inline: None,
            preferred_x: Cell::new(None),
            text_drag: TextDrag::Idle,
            caret_on: true,
            task_toggle_seq: 0,
            task_anim: None,
        }
    }

    /// 视口第一行对应的源文偏移，用于大纲滚动联动。
    pub fn top_offset(&self) -> usize {
        let scroll = self.list.logical_scroll_top();
        let row = scroll.item_ix;
        if let Some(bounds) = self.list.bounds_for_item(row) {
            let top = bounds.top() + scroll.offset_in_item;
            if let Some(g) = self
                .layouts
                .borrow()
                .values()
                .find(|g| g.bounds.bottom() > top && g.bounds.top() >= bounds.top())
            {
                return g.byte_at(point(g.bounds.left(), top.max(g.bounds.top())));
            }
        }
        if self.source {
            self.rows
                .range(
                    &self.doc,
                    row.min(self.rows.count(&self.doc).saturating_sub(1)),
                )
                .1
                .start
        } else {
            self.tree().items.get(row).map_or(0, |n| n.range.start)
        }
    }

    pub fn current_hit(&self) -> Option<Range<usize>> {
        self.hit.and_then(|index| self.hits.get(index).cloned())
    }

    pub fn load(&mut self, text: &str, recovered: bool, caret: usize, options: MarkdownOptions) {
        self.expanded_inline = None;
        self.frozen_inline = None;
        self.text_drag = TextDrag::Idle;
        self.open_details.clear();
        self.doc = Document::new(text);
        if recovered {
            self.doc.mark_recovered();
        }
        let mut caret = caret.min(text.len());
        while !text.is_char_boundary(caret) {
            caret -= 1;
        }
        self.selection = Selection::caret(caret);
        self.generation += 1;
        if text.len() <= SYNC_PARSE_LIMIT {
            self.parsed = Markdown::parse_with(text, options);
            self.parsed_generation = self.generation;
        } else {
            // 大文档先解析首屏分片：前缀对齐的解析结果让视口附近立刻有格式，
            // 分片之外仍是纯文本，全文解析由后台任务补齐。
            let cut = prefix_boundary(text, SYNC_PARSE_LIMIT);
            if cut > 0 {
                self.parsed = Markdown::parse_with(&text[..cut], options);
                self.parsed_generation = self.generation;
            } else {
                self.parsed = Markdown::default();
                self.parsed_generation = u64::MAX;
            }
        }
        self.highlights.borrow_mut().clear();
        self.shapes.borrow_mut().clear();
        self.outline.clear();
        self.hits.clear();
        self.hit = None;
        self.words = 0;
        self.parsed_revision = u64::MAX;
        self.composition = None;
        self.task_anim = None;
        self.rows = Rows::new(&self.doc);
        self.block_tree = BlockTree::build(text, &self.parsed);
        self.reset_items();
        self.reveal(caret);
    }

    /// 主题切换时清空行排版缓存，避免继续复用旧主题色的 `TextRun`。
    pub fn clear_shape_cache(&self) {
        self.shapes.borrow_mut().clear();
    }

    /// 取得代码块整块的高亮 token（按行），带修订号缓存。
    pub fn code_highlight(&self, block: &CodeBlock) -> Rc<Vec<Vec<HighlightToken>>> {
        // 组合态代码块的区间属于临时文档，不能复用正式文档的切片或缓存。
        if let Some(ime) = &self.composition {
            let content = ime.view.slice(block.content.clone());
            return Rc::new(highlight_block(block.language.as_deref(), &content));
        }
        let revision = self.doc.revision();
        if let Some(cached) = self.highlights.borrow().get(&block.range.start)
            && cached.revision == revision
        {
            return cached.lines.clone();
        }
        let content = self.doc.slice(block.content.clone());
        let lines = Rc::new(highlight_block(block.language.as_deref(), &content));
        let mut cache = self.highlights.borrow_mut();
        // 编辑后旧修订号的缓存整体失效，避免长会话里无限增长。
        cache.retain(|_, entry| entry.revision == revision);
        cache.insert(
            block.range.start,
            CachedHighlight {
                revision,
                lines: lines.clone(),
            },
        );
        lines
    }

    pub fn analysis(&self) -> Option<&Markdown> {
        (self.parsed_generation == self.generation).then_some(&self.parsed)
    }

    /// 当前渲染模式。`source` 仍是唯一状态，模式只是它的语义化视图。
    pub fn mode(&self) -> RenderMode {
        if self.source {
            RenderMode::Source
        } else {
            RenderMode::Live
        }
    }

    /// 当前显示所用文档对应的解析结果。
    ///
    /// 输入法组合期间返回随 overlay 平移过的副本，其余情况返回缓存解析；
    /// 渲染层不再需要为了组合态整篇退回纯文本。
    pub fn view_syntax(&self) -> Option<&Markdown> {
        match self.composition.as_ref() {
            Some(ime) => ime.syntax.as_ref().or_else(|| self.analysis()),
            None => self.analysis(),
        }
    }

    pub(crate) fn view(&self) -> (&Document, Selection) {
        self.composition
            .as_ref()
            .map_or((&self.doc, self.selection), |ime| {
                (&ime.view, ime.selection)
            })
    }

    pub(crate) fn view_rows(&self) -> &Rows {
        self.composition
            .as_ref()
            .map_or(&self.rows, |ime| &ime.rows)
    }

    fn tree(&self) -> &BlockTree {
        self.composition
            .as_ref()
            .map_or(&self.block_tree, |ime| &ime.block_tree)
    }
    fn item_at(&self, offset: usize) -> usize {
        if self.source {
            self.view_rows().row(self.view().0, offset)
        } else {
            self.tree().item_for_offset(offset)
        }
    }
    fn reset_items(&self) {
        self.list.reset(if self.source {
            self.view_rows().count(self.view().0)
        } else {
            self.tree().items.len()
        });
    }
    pub fn reveal(&self, offset: usize) {
        let item = self.item_at(offset);
        match reveal_scroll(&self.list, item) {
            Some(top) => self.list.scroll_to(top),
            None => self.list.scroll_to_reveal_item(item),
        }
    }

    /// 把偏移所在块的顶部对齐视口顶部。
    ///
    /// 不依赖该块是否已被渲染测量，因此跳转到视口下方很远的块也不会失效。
    pub fn scroll_top_to(&self, offset: usize) {
        self.list.scroll_to(top_aligned(self.item_at(offset)));
    }

    fn move_to(&mut self, offset: usize, extend: bool) {
        self.place_caret(offset, extend);
        self.reveal(offset);
    }

    /// 移动光标并把所在块顶部对齐视口，用于大纲、目录与页内锚点跳转。
    fn move_to_top(&mut self, offset: usize) {
        self.place_caret(offset, false);
        self.scroll_top_to(offset);
    }

    fn place_caret(&mut self, offset: usize, extend: bool) {
        self.expanded_inline = None;
        self.frozen_inline = None;
        self.selection.head = offset;
        if !extend {
            self.selection.anchor = offset;
        }
        // 移动光标后立刻可见，闪烁从下一次计时重新开始。
        self.caret_on = true;
    }
}

/// 顶部对齐的列表定位：`scroll_to` 只记录目标，渲染时从该条目开始，未测量的条目也能正确定位。
fn top_aligned(item: usize) -> ListOffset {
    ListOffset {
        item_ix: item,
        offset_in_item: px(0.),
    }
}

/// 未测量的条目在列表求和树里高度为 0，`scroll_to_reveal_item` 会据此算出无效目标并静默丢弃
/// 滚动请求（表现为向下的跳转完全不动）。此时退回顶部对齐保证可达；
/// 已测量（含当前可见）的条目仍走最小滚动，保持光标移动的既有手感。
fn reveal_scroll(list: &ListState, item: usize) -> Option<ListOffset> {
    list.bounds_for_item(item)
        .is_none()
        .then(|| top_aligned(item))
}

impl Workspace {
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
                        this.markdown_options(),
                    )
                })
                .ok();
            let Some((snapshot, revision, generation, options)) = snapshot else {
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
                        .map(|heading| outline::Entry {
                            level: heading.level,
                            title: heading.title.clone(),
                            start: heading.range.start,
                        })
                        .collect::<Vec<_>>();
                    let words = count_words(&text, markdown.front_matter.as_ref());
                    {
                        let tree = BlockTree::build(&text, &markdown);
                        (markdown, outline, words, tree)
                    }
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
                    this.editor.outline = parsed.1;
                    this.editor.words = parsed.2;
                    this.editor.parsed_revision = revision;
                    this.editor.parsed_generation = generation;
                    // 新文档的大纲就绪后执行一次默认全折叠，之后的编辑重解析保留用户手动展开态。
                    this.outline_state.sync(&this.editor.outline);
                    cx.notify();
                } else {
                    this.schedule_parse(cx);
                }
            });
        }));
    }

    /// 切换 Markdown 偏好开关后立即清理缓存并重解析当前文档，无需重启。
    pub(crate) fn apply_markdown_settings(&mut self, cx: &mut Context<Self>) {
        self.editor.clear_shape_cache();
        let options = self.markdown_options();
        let len = self.editor.doc.len();
        if len <= SYNC_PARSE_LIMIT {
            let text = self.editor.doc.snapshot().to_string();
            let markdown = Markdown::parse_with(&text, options);
            self.editor.outline = markdown
                .headings
                .iter()
                .map(|heading| outline::Entry {
                    level: heading.level,
                    title: heading.title.clone(),
                    start: heading.range.start,
                })
                .collect();
            self.editor.words = count_words(&text, markdown.front_matter.as_ref());
            let top = self.editor.top_offset();
            let mut scroll = self.editor.list.logical_scroll_top();
            self.editor.block_tree = BlockTree::build(&text, &markdown);
            self.editor.reset_items();
            scroll.item_ix = self.editor.item_at(top);
            self.editor.list.scroll_to(scroll);
            self.editor.parsed = markdown;
            self.editor.parsed_revision = self.editor.doc.revision();
            self.editor.parsed_generation = self.editor.generation;
            self.outline_state.sync(&self.editor.outline);
        } else {
            self.editor.parsed_revision = u64::MAX;
            self.schedule_parse(cx);
        }
        cx.notify();
    }

    /// 编辑后的同步解析：小文档整篇、大文档只解析光标所在的块。
    fn sync_parse_after_edit(&mut self) {
        if self.editor.parsed_generation != self.editor.generation {
            return;
        }
        let options = self.markdown_options();
        let len = self.editor.doc.len();
        if len <= SYNC_PARSE_LIMIT {
            let text = self.editor.doc.snapshot().to_string();
            let markdown = Markdown::parse_with(&text, options);
            self.editor.outline = markdown
                .headings
                .iter()
                .map(|heading| outline::Entry {
                    level: heading.level,
                    title: heading.title.clone(),
                    start: heading.range.start,
                })
                .collect();
            self.editor.words = count_words(&text, markdown.front_matter.as_ref());
            self.editor.parsed = markdown;
            self.editor.parsed_revision = self.editor.doc.revision();
            self.outline_state.sync(&self.editor.outline);
            return;
        }
        // 大文档：取包含光标的最外层块，按整行扩展后局部重解析。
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

    /// 块间距/字号变化导致光标行整体位移时，反向调整滚动位置。
    ///
    /// 渲染在下一帧才发生，这里只做同步修正：光标在行内的纵向位置由段前折叠间距决定，
    /// 行高变化只会推走后面的行，因此补偿量取「编辑前后段前间距之差」。
    fn anchor_scroll_after_edit(&mut self, before_pad: f32, cx: &mut Context<Self>) {
        if self.editor.source {
            return;
        }
        let tree = self.editor.tree();
        let after_pad = tree.items.get(tree.item_for_offset(self.editor.selection.head))
            .map_or(0., |block| block.gap_before);
        let delta = after_pad - before_pad;
        if delta.abs() < 0.5 {
            return;
        }
        let scroll = self.editor.list.logical_scroll_top();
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

    pub fn replace(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        self.editor.task_anim = None;
        self.replace_with_selection(
            range.clone(),
            text,
            Selection::caret(range.start + text.len()),
            cx,
        );
    }

    pub fn replace_with_selection(
        &mut self,
        range: Range<usize>,
        text: &str,
        selection: Selection,
        cx: &mut Context<Self>,
    ) {
        self.editor.task_anim = None;
        self.replace_with(range, text, None, Some(selection), true, cx);
    }

    pub(crate) fn replace_table(
        &mut self,
        range: Range<usize>,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let mut scroll = self.editor.list.logical_scroll_top();
        let next_range = range.start..range.start + text.len();
        self.replace_with(range, text, Some(next_range), None, false, cx);
        let max_row = self.editor.rows.count(&self.editor.doc).saturating_sub(1);
        if scroll.item_ix > max_row {
            scroll.item_ix = max_row;
            scroll.offset_in_item = px(0.);
        }
        self.editor.list.scroll_to(scroll);
    }

    fn replace_with(
        &mut self,
        range: Range<usize>,
        text: &str,
        updated_table: Option<Range<usize>>,
        selection_override: Option<Selection>,
        reveal_after: bool,
        cx: &mut Context<Self>,
    ) {
        self.clear_composition(cx);
        // 一旦开始编辑，大纲高亮回到跟随视口，而不是停在点击项。
        self.outline_state.clear_selection();
        self.editor.caret_on = true;
        let before = self.editor.selection;
        let after =
            selection_override.unwrap_or_else(|| Selection::caret(range.start + text.len()));
        // 记录编辑前光标行的段前折叠间距：块间距变化会让光标上下移动，
        // 事后据此补偿滚动位置（见 anchor_scroll_after_edit）。
        let before_pad = if self.editor.source {
            0.
        } else {
            self.editor.tree().items.get(self.editor.item_at(range.start))
                .map_or(0., |block| block.gap_before)
        };
        let first = self.editor.doc.line_at(range.start);
        let last = self.editor.doc.line_at(range.end);
        let same_line = first == last && !text.contains(['\r', '\n']);
        let old_count = self.editor.doc.line_count();
        let first_row = self.editor.rows.first(first);
        let last_row = self.editor.rows.first(last + 1);
        self.editor.open_details = self.editor.open_details.iter().filter_map(|&start| {
            if start < range.start { Some(start) } else if start >= range.end {
                Some(start - range.len() + text.len())
            } else { None }
        }).collect();
        self.editor.doc.edit(range.clone(), text, before, after);
        if self.editor.parsed_generation == self.editor.generation {
            let line_delta = self.editor.doc.line_count() as isize - old_count as isize;
            self.editor.parsed.patch(
                range.clone(),
                text.len(),
                same_line,
                line_delta,
                updated_table,
            );
        }
        self.editor.expanded_inline = None;
        // 编辑后旧快照的字节偏移已失效，必须丢弃，避免拖选期间命中无关区间。
        self.editor.frozen_inline = None;
        self.editor.selection = after;
        let new_count = self.editor.doc.line_count();
        let added = new_count + last + 1 - first - old_count;
        self.editor
            .rows
            .update(first, last + 1 - first, added, &self.editor.doc);
        if self.editor.source {
            self.editor.list.splice(
                first_row..last_row,
                self.editor.rows.first(first + added) - first_row,
            );
        }
        if reveal_after && self.editor.source {
            self.editor.reveal(after.head);
        }
        self.editor.shapes.borrow_mut().clear();
        // 逐键解析策略：小文档编辑后同步全文解析（同时更新大纲与字数），
        // 大文档只同步解析光标所在的块，全文解析仍交给后台任务。
        self.sync_parse_after_edit();
        if self.editor.doc.len() > SYNC_PARSE_LIMIT && same_line {
            self.editor
                .block_tree
                .shift_edit(range, text.len(), first, last, 0);
        } else {
            self.editor.block_tree =
                BlockTree::build(&self.editor.doc.snapshot().to_string(), &self.editor.parsed);
        }
        if !self.editor.source {
            let scroll = self.editor.list.logical_scroll_top();
            self.editor.reset_items();
            self.editor.list.scroll_to(scroll);
            if reveal_after {
                self.editor.reveal(after.head);
            }
        }
        self.anchor_scroll_after_edit(before_pad, cx);
        self.schedule_parse(cx);
        self.schedule_draft(cx);
        self.refresh_find(cx);
        cx.notify();
    }

    pub fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        let range = self.editor.selection.range();
        // 零行空代码块（` ```\n``` `）中在闭围栏行首输入时，补换行以防字符粘连 ` ``` `。
        if !self.editor.source
            && range.is_empty()
            && !text.ends_with('\n')
            && !text.ends_with('\r')
            && let Some(block) = self
                .editor
                .analysis()
                .and_then(|syntax| syntax.code_block_at(range.start))
            && block.fenced
            && block.content.is_empty()
            && block
                .close_line
                .as_ref()
                .is_some_and(|close| range.start == close.start)
        {
            let nl = self.newline();
            let inserted = format!("{text}{nl}");
            self.replace_with_selection(
                range.clone(),
                &inserted,
                Selection::caret(range.start + text.len()),
                cx,
            );
            return;
        }
        if !self.editor.source && text.chars().count() == 1 {
            let raw = self.editor.doc.slice(range.clone());
            let mut local = pumice_core::Selection {
                anchor: self.editor.selection.anchor - range.start,
                head: self.editor.selection.head - range.start,
            };
            let mut context = raw;
            if range.end < self.editor.doc.len() {
                context.push_str(
                    &self
                        .editor
                        .doc
                        .slice(range.end..self.editor.doc.grapheme(range.end, true)),
                );
            }
            let mut plan = pumice_core::plan_text_input(&context, local, text);
            plan.range = range;
            local.anchor = plan.selection.anchor + plan.range.start;
            local.head = plan.selection.head + plan.range.start;
            plan.selection = local;
            self.apply_plan(plan, cx);
        } else {
            self.replace(range, text, cx);
        }
    }

    /// 从任意段落创建文档头，重复调用时定位到已有元数据。
    pub fn insert_front_matter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_leave(window, cx);
        self.clear_composition(cx);
        let nl = self.newline();
        // 异步解析尚未完成时也以当前文档判断，避免重复插入。
        let options = self.markdown_options();
        let parsed;
        let syntax = if let Some(syntax) = self.editor.analysis() {
            syntax
        } else {
            parsed = Markdown::parse_with(&self.editor.doc.snapshot().to_string(), options);
            &parsed
        };
        if syntax.front_matter.is_some() {
            let at = self.editor.doc.line_start(1);
            if syntax.front_matter_fence(at) {
                self.replace_with_selection(at..at, nl, Selection::caret(at), cx);
            } else {
                self.jump(at, window, cx);
            }
        } else {
            self.replace_with_selection(0..0, &format!("---{nl}{nl}---{nl}"), Selection::caret(3 + nl.len()), cx);
        }
        self.editor.focus.focus(window);
    }

    pub fn insert_code_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_leave(window, cx);
        self.clear_composition(cx);
        let range = self.editor.selection.range();
        let nl = self.newline();
        let line = self.editor.doc.line_at(range.start);
        let at_line_start = range.start == self.editor.doc.line_start(line);
        let prefix = if at_line_start { "" } else { nl };
        let snippet = format!("{prefix}```{nl}{nl}```{nl}");
        let caret = range.start + prefix.len() + 3 + nl.len();
        self.replace_with_selection(range, &snippet, Selection::caret(caret), cx);
        self.editor.focus.focus(window);
    }

    /// 行内方框勾选：同步更新文档与解析树，保持当前选区并触发单次复选框过渡动画。
    fn toggle_task(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let checked = self.editor.doc.slice(range.clone()).contains(['x', 'X']);
        let next_checked = !checked;
        let selection = self.editor.selection;
        self.editor.task_toggle_seq = self.editor.task_toggle_seq.wrapping_add(1);
        self.editor.task_anim = Some((range.start, next_checked, self.editor.task_toggle_seq));
        self.replace_with(
            range.clone(),
            if next_checked { "[x]" } else { "[ ]" },
            None,
            Some(selection),
            false,
            cx,
        );
        if self.editor.parsed_generation == self.editor.generation {
            self.editor.parsed.set_task_checked(&range, next_checked);
        }
    }

    /// 跳转到源文偏移，仅保证目标进入视口（脚注、搜索命中、保存后光标恢复）。
    pub fn jump(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.jump_with(offset, false, window, cx);
    }

    /// 跳转到源文偏移，并把所在块顶部对齐视口（大纲、文内目录与页内锚点）。
    pub fn jump_top(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.jump_with(offset, true, window, cx);
    }

    fn jump_with(
        &mut self,
        offset: usize,
        top: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.grid_leave(window, cx);
        let offset = self.editor.doc.floor_boundary(offset);
        if top {
            self.editor.move_to_top(offset);
        } else {
            self.editor.move_to(offset, false);
        }
        self.editor.focus.focus(window);
        cx.notify();
    }

    /// 实时模式下某一行隐藏所有块级前缀（`> `、`- ` / `1. `、`- [ ] `、`# `）后的正文起点。
    fn live_content_start(&self, line: usize) -> usize {
        let start = self.editor.doc.line_start(line);
        if self.editor.source {
            return start;
        }
        let Some(syntax) = self.editor.analysis() else {
            return start;
        };
        let end = self.editor.doc.line_end(line);
        let text = self.editor.doc.slice(start..end);
        // 标题前缀可编辑，Home 和方向键也应能到达井号。
        if let Some(prefix) = syntax.heading_prefix_range(start, &text) {
            return prefix.start;
        }
        syntax.live_content_start(start, &text)
    }

    fn is_live_hidden_line(&self, line: usize) -> bool {
        if self.editor.source {
            return false;
        }
        layout::is_live_hidden_line(self.editor.analysis(), &self.editor.doc, line)
    }

    fn next_visible_line(&self, mut line: usize, forward: bool) -> Option<usize> {
        let total = self.editor.doc.line_count();
        loop {
            if forward {
                line += 1;
                if line >= total {
                    return None;
                }
            } else {
                line = line.checked_sub(1)?;
            }
            if !self.is_live_hidden_line(line) {
                return Some(line);
            }
        }
    }

    fn normalize_live_caret(&mut self) {
        if self.editor.source {
            return;
        }
        let Some(syntax) = self.editor.analysis() else {
            return;
        };
        let doc = &self.editor.doc;
        let head = self.editor.selection.head;
        let line = doc.line_at(head);
        // 从源码模式切回时，把围栏上的光标定位到可见正文。
        if syntax.front_matter_fence(doc.line_start(line))
            && let Some(body) = syntax.front_matter_body()
            && !body.is_empty() && self.editor.selection.range().is_empty()
        {
            let next = if line == 0 { body.start } else { doc.line_end(line - 1) };
            self.editor.move_to(next, false);
            return;
        }
        if let Some(block) = syntax.code_block_at(head)
            && block.fenced
            && is_hidden_fence_line(doc, block, line)
        {
            let open_line = doc.line_at(block.open_line.start);
            let next = if line == open_line {
                if !block.content.is_empty() {
                    block.content.start
                } else {
                    block.close_line.as_ref().map_or(head, |c| c.start)
                }
            } else {
                let (_, last) = code_block_body_lines(doc, block);
                doc.line_end(last)
            };
            if self.editor.selection.range().is_empty() {
                self.editor.selection = Selection::caret(next);
            } else {
                self.editor.selection.head = next;
            }
        }

        if self.editor.selection.range().is_empty() {
            let cur = self.editor.doc.line_at(self.editor.selection.head);
            if self.is_live_hidden_line(cur) {
                if let Some(target) = self
                    .next_visible_line(cur, true)
                    .or_else(|| self.next_visible_line(cur, false))
                {
                    let next = self.live_content_start(target);
                    self.editor.selection = Selection::caret(next);
                    return;
                }
            }
            let min_col = self.live_content_start(cur);
            if self.editor.selection.head < min_col {
                self.editor.selection = Selection::caret(min_col);
            }
        }
    }

    fn handle_soft_break(&mut self, cx: &mut Context<Self>) {
        self.clear_composition(cx);
        let nl = self.newline();
        if self.editor.source {
            self.insert(nl, cx);
            return;
        }
        let text = self.editor.doc.snapshot().to_string();
        let plan = pumice_core::plan_enter(&text, self.editor.selection, &self.editor.parsed, true);
        self.apply_plan(plan, cx);
    }

    fn handle_enter(&mut self, cx: &mut Context<Self>) {
        self.clear_composition(cx);
        let nl = self.newline();
        if self.editor.source {
            self.insert(nl, cx);
            return;
        }
        let current = self
            .editor
            .doc
            .line(self.editor.doc.line_at(self.editor.selection.head))
            .1;
        let in_code = self
            .editor
            .parsed
            .code_block_at(self.editor.selection.head.saturating_sub(1))
            .is_some();
        let fence =
            current.trim_start().starts_with("```") || current.trim_start().starts_with("~~~");
        if !in_code || fence {
            let text = self.editor.doc.snapshot().to_string();
            let plan =
                pumice_core::plan_enter(&text, self.editor.selection, &self.editor.parsed, false);
            self.apply_plan(plan, cx);
            return;
        }
        let selection = self.editor.selection;
        let range = selection.range();
        let head = selection.head;
        if range.is_empty()
            && let Some(syntax) = self.editor.analysis()
        {
            if let Some(block) = syntax.code_block_at(head)
                && block.fenced
            {
                let doc = &self.editor.doc;
                let line = doc.line_at(head);
                let line_start = doc.line_start(line);
                if block.content.is_empty()
                    && block.close_line.as_ref().is_some_and(|c| head == c.start)
                {
                    self.replace_with_selection(head..head, nl, Selection::caret(head), cx);
                    return;
                }
                let prefix = doc.slice(line_start..head);
                let indent: String = prefix
                    .chars()
                    .take_while(|ch| *ch == ' ' || *ch == '\t')
                    .collect();
                self.insert(&format!("{nl}{indent}"), cx);
                return;
            }
            if syntax.code_block_at(head).is_none() {
                let doc = &self.editor.doc;
                let line = doc.line_at(head);
                let line_start = doc.line_start(line);
                let line_end = doc.line_end(line);
                let task = syntax
                    .tasks
                    .get(syntax.tasks.partition_point(|t| t.range.end <= line_start))
                    .filter(|t| t.range.start < line_end)
                    .cloned();
                if let Some(task) = task {
                    let raw_line = doc.slice(line_start..line_end);
                    let rel_task_start = task.range.start.saturating_sub(line_start);
                    let rel_task_end = task
                        .range
                        .end
                        .saturating_sub(line_start)
                        .min(raw_line.len());
                    let trailing_space = raw_line[rel_task_end..]
                        .chars()
                        .next()
                        .is_some_and(|ch| ch == ' ' || ch == '\t');
                    let content_start = task.range.end + usize::from(trailing_space);
                    if head >= content_start {
                        let before_box = &raw_line[..rel_task_start];
                        let bullet_rel =
                            syntax
                                .styles_in(line_start..task.range.start)
                                .find_map(|s| {
                                    matches!(s.style, MarkdownStyle::Bullet)
                                        .then_some(s.range.start - line_start)
                                });
                        let body = &raw_line[(content_start - line_start)..];
                        if body.trim().is_empty() {
                            let keep = bullet_rel
                                .map(|b| &raw_line[..b])
                                .filter(|s| s.contains('>'))
                                .unwrap_or("");
                            let next_caret = line_start + keep.len();
                            let keep = keep.to_owned();
                            self.replace_with_selection(
                                line_start..line_end,
                                &keep,
                                Selection::caret(next_caret),
                                cx,
                            );
                            return;
                        }
                        let prefix = format!("{before_box}[ ] ");
                        let snippet = format!("{nl}{prefix}");
                        let caret = head + snippet.len();
                        let new_line_start = head + nl.len();
                        let new_bullet = bullet_rel.map(|b| new_line_start + b);
                        let new_box_start = new_line_start + before_box.len();
                        let new_box_range = new_box_start..(new_box_start + 3);
                        self.replace_with_selection(
                            head..head,
                            &snippet,
                            Selection::caret(caret),
                            cx,
                        );
                        if self.editor.parsed_generation == self.editor.generation {
                            self.editor
                                .parsed
                                .insert_task(new_bullet, &new_box_range, false);
                        }
                        return;
                    }
                }
                if head == line_end {
                    let raw_line = doc.slice(line_start..line_end);
                    let trimmed = raw_line.trim_start_matches(' ');
                    let lead = raw_line.len() - trimmed.len();
                    if lead <= 3
                        && let Some(fence_ch) = trimmed.as_bytes().first().copied()
                        && matches!(fence_ch, b'`' | b'~')
                    {
                        let fence_len = trimmed.bytes().take_while(|ch| *ch == fence_ch).count();
                        let info = &trimmed[fence_len..];
                        if fence_len >= 3 && (fence_ch == b'~' || !info.contains('`')) {
                            let indent = &raw_line[..lead];
                            let fence = &trimmed[..fence_len];
                            let snippet = format!("{nl}{indent}{nl}{indent}{fence}");
                            let caret = head + nl.len() + lead;
                            let language = info
                                .split_whitespace()
                                .next()
                                .map(|w| w.trim_start_matches('{').trim_end_matches('}'))
                                .filter(|w| !w.is_empty())
                                .map(str::to_owned);
                            let open_end = head;
                            let info_start = line_start + lead + fence_len;
                            let content_start = head + nl.len();
                            let close_start = content_start + lead + nl.len();
                            let close_end = close_start + lead + fence_len;
                            self.replace_with_selection(
                                head..head,
                                &snippet,
                                Selection::caret(caret),
                                cx,
                            );
                            if self.editor.parsed_generation == self.editor.generation {
                                self.editor
                                    .parsed
                                    .code_blocks
                                    .retain(|b| b.range.start != line_start);
                                let new_block = CodeBlock {
                                    range: line_start..close_end,
                                    fenced: true,
                                    language,
                                    open_line: line_start..open_end,
                                    info_span: info_start..open_end,
                                    content: content_start..close_start,
                                    close_line: Some(close_start..close_end),
                                };
                                let pos = self
                                    .editor
                                    .parsed
                                    .code_blocks
                                    .partition_point(|b| b.range.start < new_block.range.start);
                                self.editor.parsed.code_blocks.insert(pos, new_block);
                            }
                            return;
                        }
                    }
                }
            }
        }
        // 列表与引用的续写：Enter 续标记，空项 Enter 退出块。
        if range.is_empty() && !self.editor.source {
            let doc = &self.editor.doc;
            let line = doc.line_at(head);
            let line_start = doc.line_start(line);
            let line_end = doc.line_end(line);
            let raw_line = doc.slice(line_start..line_end);
            match continuation(&raw_line) {
                Some(Continuation::Prefix(prefix)) => {
                    let ordered = parse_prefix(&raw_line).is_some_and(|p| p.ordered);
                    let snippet = format!("{nl}{prefix}");
                    let caret = head + snippet.len();
                    self.insert(&snippet, cx);
                    // 有序列表：新项之后同级的编号顺延。大文档不做全文重排。
                    if ordered && self.editor.doc.len() <= SYNC_PARSE_LIMIT {
                        let text = self.editor.doc.snapshot().to_string();
                        if let Some((span, rebuilt)) = renumber(&text, caret) {
                            self.replace_with_selection(
                                span,
                                &rebuilt,
                                Selection::caret(caret),
                                cx,
                            );
                        }
                    }
                    return;
                }
                Some(Continuation::Exit(keep)) => {
                    let caret = line_start + keep.len();
                    self.replace_with_selection(
                        line_start..line_end,
                        &keep,
                        Selection::caret(caret),
                        cx,
                    );
                    return;
                }
                None => {}
            }
        }
        // 普通段落与标题：Typora 习惯 Enter 另起一段（写入 `\n\n`），
        // 已处在多空行中的空段上则只追加单换行以免一次跳出两行。
        let cur_line = self.editor.doc.line_at(head);
        if range.is_empty()
            && layout::is_blank_line(&self.editor.doc, cur_line)
            && self.editor.doc.len() > 0
        {
            self.insert(nl, cx);
        } else {
            self.insert(&format!("{nl}{nl}"), cx);
        }
    }

    /// Tab / Shift+Tab：列表调层级；代码块内保持原有缩进行为；
    /// 其余情况 Tab 只插两个空格（不足 4 个，不会把段落变成缩进代码块）。
    fn indent_list(&mut self, dedent: bool, cx: &mut Context<Self>) {
        if self.editor.source {
            return;
        }
        if !dedent && self.indent_code_block(false, cx) {
            return;
        }
        let selection = self.editor.selection;
        let range = selection.range();
        let doc = &self.editor.doc;
        let first = doc.line_at(range.start);
        let mut last = doc.line_at(range.end);
        if last > first && range.end == doc.line_start(last) {
            last -= 1;
        }
        let nl = self.newline();
        let edit_start = doc.line_start(first);
        let edit_end = doc.line_end(last);
        let mut replaced = String::with_capacity(edit_end - edit_start + 8);
        let mut delta_anchor: isize = 0;
        let mut delta_head: isize = 0;
        let mut touched = false;
        for line in first..=last {
            if line > first {
                replaced.push_str(&nl);
            }
            let start = doc.line_start(line);
            let text = doc.slice(start..doc.line_end(line));
            let step = indent_step(&text);
            if dedent {
                if let Some((at, len)) = dedent_line(&text, start, step) {
                    let rel = at - start;
                    replaced.push_str(&text[..rel]);
                    replaced.push_str(&text[rel + len..]);
                    touched = true;
                    if selection.anchor > at {
                        delta_anchor -= (selection.anchor - at).min(len) as isize;
                    }
                    if selection.head > at {
                        delta_head -= (selection.head - at).min(len) as isize;
                    }
                    continue;
                }
            } else if let Some((at, insert)) = indent_line(&text, start, step) {
                let rel = at - start;
                replaced.push_str(&text[..rel]);
                replaced.push_str(&insert);
                replaced.push_str(&text[rel..]);
                touched = true;
                if selection.anchor >= at {
                    delta_anchor += insert.len() as isize;
                }
                if selection.head >= at {
                    delta_head += insert.len() as isize;
                }
                continue;
            }
            replaced.push_str(&text);
        }
        if !touched {
            // 不是列表行：Tab 插两个空格，Shift+Tab 什么都不做。
            if !dedent {
                self.insert("  ", cx);
            }
            return;
        }
        let anchor = (selection.anchor as isize + delta_anchor).max(edit_start as isize) as usize;
        let head = (selection.head as isize + delta_head).max(edit_start as isize) as usize;
        if replaced == doc.slice(edit_start..edit_end) {
            return;
        }
        self.replace_with_selection(
            edit_start..edit_end,
            &replaced,
            Selection { anchor, head },
            cx,
        );
    }

    fn indent_code_block(&mut self, dedent: bool, cx: &mut Context<Self>) -> bool {
        if self.editor.source {
            return false;
        }
        let selection = self.editor.selection;
        let sel_range = selection.range();
        let doc = &self.editor.doc;
        let Some(syntax) = self.editor.analysis() else { return false };
        let (first_body, last_body, spaces) = if let Some(body) = syntax.front_matter_body()
            && body.contains(&sel_range.start) && sel_range.end <= body.end {
            // YAML 使用空格，每一级缩进两个字符。
            (doc.line_at(body.start), doc.line_at(body.end.saturating_sub(1)), "  ")
        } else if let Some(block) = syntax.code_block_at(selection.head).filter(|b| b.fenced) {
            let (first, last) = code_block_body_lines(doc, block);
            (first, last, "    ")
        } else {
            return false;
        };
        if !dedent && sel_range.is_empty() {
            self.insert(spaces, cx);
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

        let edit_start = doc.line_start(start_line);
        let edit_end = doc.line_end(end_line);
        let nl = self.newline();
        let mut replaced =
            String::with_capacity(edit_end - edit_start + (end_line - start_line + 1) * 4);
        let mut new_anchor = selection.anchor;
        let mut new_head = selection.head;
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
                    line_str.bytes().take(spaces.len()).take_while(|b| *b == b' ').count()
                };
                replaced.push_str(&line_str[removed..]);
                -(removed as isize)
            } else {
                replaced.push_str(spaces);
                replaced.push_str(&line_str);
                spaces.len() as isize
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

        new_anchor = (new_anchor as isize + delta_anchor).max(edit_start as isize) as usize;
        new_head = (new_head as isize + delta_head).max(edit_start as isize) as usize;
        if replaced == doc.slice(edit_start..edit_end) {
            return true;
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
        true
    }

    fn exit_code_block(&mut self, cx: &mut Context<Self>) {
        if self.editor.source {
            self.insert(self.newline(), cx);
            return;
        }
        let head = self.editor.selection.head;
        // 跳过闭围栏，文档结束于围栏时创建可输入的正文行。
        if let Some(block) = self.editor.parsed.front_matter.as_ref().filter(|r| r.contains(&head)) {
            let end = block.end;
            if end == self.editor.doc.len() && self.editor.doc.line_start(self.editor.doc.line_at(end)) != end {
                let nl = self.newline();
                self.replace_with_selection(end..end, nl, Selection::caret(end + nl.len()), cx);
            } else {
                self.editor.move_to(end, false);
                cx.notify();
            }
            return;
        }
        let Some(block) = self
            .editor
            .analysis()
            .and_then(|syntax| syntax.code_block_at(head))
            .filter(|block| block.fenced)
            .cloned()
        else {
            self.insert(self.newline(), cx);
            return;
        };
        let doc = &self.editor.doc;
        let close_end = block.close_line.as_ref().map_or(block.range.end, |c| c.end);
        let close_line = doc.line_at(close_end);
        if close_line + 1 < doc.line_count() {
            let next_start = doc.line_start(close_line + 1);
            let next_end = doc.line_end(close_line + 1);
            if next_start == next_end {
                self.editor.move_to(next_start, false);
                cx.notify();
            } else {
                let nl = self.newline();
                self.replace_with_selection(
                    next_start..next_start,
                    nl,
                    Selection::caret(next_start),
                    cx,
                );
            }
        } else {
            let nl = self.newline();
            let end = doc.len();
            self.replace_with_selection(end..end, nl, Selection::caret(end + nl.len()), cx);
        }
    }

    fn select_all_smart(&mut self, cx: &mut Context<Self>) {
        // 非拖拽的选区变更：丢弃拖选快照，回到按选区首尾实时计算。
        self.editor.frozen_inline = None;
        // 第一次全选选中块内文字，再次全选扩展至整篇。
        if !self.editor.source && let Some(body) = self.editor.parsed.front_matter_body()
            && body.contains(&self.editor.selection.head)
        {
            let last = self.editor.doc.line_at(body.end.saturating_sub(1));
            let end = self.editor.doc.line_end(last);
            if body.start < end && self.editor.selection.range() != (body.start..end) {
                self.editor.selection = Selection { anchor: body.start, head: end };
                cx.notify();
                return;
            }
        }
        if !self.editor.source
            && let Some(block) = self
                .editor
                .analysis()
                .and_then(|syntax| syntax.code_block_at(self.editor.selection.head))
                .filter(|block| block.fenced)
        {
            let body = code_block_copy_range(&self.editor.doc, block);
            if !body.is_empty() && self.editor.selection.range() != body {
                self.editor.selection = Selection {
                    anchor: body.start,
                    head: body.end,
                };
                self.editor.caret_on = true;
                cx.notify();
                return;
            }
        }
        self.clear_grid_selection();
        self.editor.selection = Selection {
            anchor: 0,
            head: self.editor.doc.len(),
        };
        cx.notify();
    }

    fn navigate(&mut self, kind: &str, select: bool, cx: &mut Context<Self>) {
        self.clear_composition(cx);
        let head = self.editor.selection.head;
        let range = self.editor.selection.range();
        let line = self.editor.doc.line_at(head);
        let start = self.editor.doc.line_start(line);
        let live_min = self.live_content_start(line);
        if !matches!(kind, "up" | "down") {
            self.editor.preferred_x.set(None);
        }
        let endpoint = match kind {
            "left" if !select && !range.is_empty() => range.start,
            "right" if !select && !range.is_empty() => range.end,
            "left" => {
                if !self.editor.source && head <= live_min {
                    self.next_visible_line(line, false)
                        .map_or(head, |prev| self.editor.doc.line_end(prev))
                } else {
                    self.editor.doc.grapheme(head, false).max(live_min)
                }
            }
            "right" => {
                if !self.editor.source && head >= self.editor.doc.line_end(line) {
                    self.next_visible_line(line, true)
                        .map_or(head, |next| self.live_content_start(next))
                } else {
                    self.editor.doc.grapheme(head, true)
                }
            }
            "home" => {
                if !self.editor.source {
                    live_min
                } else {
                    start
                }
            }
            "end" => {
                if !self.editor.source
                    && let Some(block) = self
                        .editor
                        .analysis()
                        .and_then(|syntax| syntax.code_block_at(head))
                    && block.fenced
                    && block.content.is_empty()
                    && block.close_line.as_ref().is_some_and(|c| head == c.start)
                {
                    start
                } else {
                    self.editor.doc.line_end(line)
                }
            }
            "start" => {
                if !self.editor.source && self.is_live_hidden_line(0) {
                    self.next_visible_line(0, true)
                        .map_or(0, |first| self.live_content_start(first))
                } else {
                    self.live_content_start(0)
                }
            }
            "finish" => {
                let end = self.editor.doc.len();
                if !self.editor.source {
                    let last = self.editor.doc.line_at(end);
                    if self.is_live_hidden_line(last) {
                        self.next_visible_line(last, false)
                            .map_or(end, |prev| self.editor.doc.line_end(prev))
                    } else {
                        end
                    }
                } else {
                    end
                }
            }
            "up" | "down" => {
                let offset = self
                    .editor
                    .layouts
                    .borrow()
                    .range(..=head)
                    .next_back()
                    .map(|(_, g)| g)
                    .and_then(|geometry| {
                        let mut position = geometry.position(head)?;
                        position.x = self.editor.preferred_x.get().unwrap_or(position.x);
                        self.editor.preferred_x.set(Some(position.x));
                        let forward = kind == "down";
                        position.y += geometry.line_height * if forward { 1.5 } else { -0.5 };
                        hit(&self.editor.layouts.borrow(), position, false)
                    });
                offset.filter(|offset| *offset != head).unwrap_or_else(|| {
                    let Some(target) = self.next_visible_line(line, kind == "down") else {
                        return head;
                    };
                    let offset = self.editor.doc.line_start(target);
                    let col = head.saturating_sub(live_min);
                    let target_min = self.live_content_start(target);
                    self.editor
                        .doc
                        .floor_boundary((target_min + col).min(self.editor.doc.line_end(target)))
                        .max(offset)
                })
            }
            _ => head,
        };
        let endpoint = if !self.editor.source
            && let Some(syntax) = self.editor.analysis()
        {
            let doc = &self.editor.doc;
            let landed_line = doc.line_at(endpoint);
            if let Some(block) = syntax.code_block_at(endpoint)
                && is_hidden_fence_line(doc, block, landed_line)
            {
                let open_line = doc.line_at(block.open_line.start);
                let close_line = block.close_line.as_ref().map(|c| doc.line_at(c.start));
                let (first_body, last_body) = code_block_body_lines(doc, block);
                let col = head.saturating_sub(start);
                match kind {
                    "left" => {
                        if landed_line == open_line {
                            self.next_visible_line(open_line, false)
                                .map_or(head, |prev| doc.line_end(prev))
                        } else {
                            doc.line_end(last_body)
                        }
                    }
                    "right" => {
                        if Some(landed_line) == close_line {
                            let c_line = close_line.unwrap();
                            self.next_visible_line(c_line, true)
                                .map_or(head, |next| self.live_content_start(next))
                        } else if !block.content.is_empty() {
                            block.content.start
                        } else {
                            close_line.map_or(head, |c| doc.line_start(c))
                        }
                    }
                    "up" => {
                        if landed_line == open_line {
                            self.next_visible_line(open_line, false).map_or(head, |t| {
                                doc.floor_boundary((doc.line_start(t) + col).min(doc.line_end(t)))
                                    .max(self.live_content_start(t))
                            })
                        } else {
                            doc.floor_boundary(
                                (doc.line_start(last_body) + col).min(doc.line_end(last_body)),
                            )
                        }
                    }
                    "down" => {
                        if landed_line == open_line {
                            if !block.content.is_empty() {
                                doc.floor_boundary(
                                    (doc.line_start(first_body) + col)
                                        .min(doc.line_end(first_body)),
                                )
                            } else {
                                close_line.map_or(head, |c| doc.line_start(c))
                            }
                        } else if let Some(c_line) = close_line {
                            self.next_visible_line(c_line, true).map_or(head, |t| {
                                doc.floor_boundary((doc.line_start(t) + col).min(doc.line_end(t)))
                                    .max(self.live_content_start(t))
                            })
                        } else {
                            head
                        }
                    }
                    _ => endpoint,
                }
            } else if self.is_live_hidden_line(landed_line) {
                let forward = matches!(kind, "right" | "down" | "start");
                self.next_visible_line(landed_line, forward)
                    .or_else(|| self.next_visible_line(landed_line, !forward))
                    .map_or(head, |target| {
                        if matches!(kind, "left" | "finish") {
                            doc.line_end(target)
                        } else {
                            self.live_content_start(target)
                        }
                    })
            } else if !select || kind == "home" {
                endpoint.max(self.live_content_start(landed_line))
            } else {
                endpoint
            }
        } else {
            endpoint
        };
        self.editor.move_to(endpoint, select);
        cx.notify();
    }

    fn erase(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.clear_composition(cx);
        let range = self.editor.selection.range();
        if !self.editor.source && range.is_empty() {
            let text = self.editor.doc.snapshot().to_string();
            if let Some(plan) =
                pumice_core::plan_erase(&text, self.editor.selection, &self.editor.parsed, forward)
            {
                let ordinary = self.editor.doc.grapheme(range.start, forward);
                let normal = ordinary.min(range.start)..ordinary.max(range.start);
                if plan.range != normal || plan.expand_owner.is_some() {
                    self.apply_plan(plan, cx);
                    return;
                }
            }
        }
        if range.is_empty() {
            if !forward
                && !self.editor.source
                && let Some(block) = self
                    .editor
                    .analysis()
                    .and_then(|syntax| syntax.code_block_at(range.start))
                && block.fenced
            {
                let doc = &self.editor.doc;
                let (first_body, last_body) = code_block_body_lines(doc, block);
                let cur_line = doc.line_at(range.start);
                let body_empty = block.content.is_empty()
                    || (first_body == last_body
                        && doc.line_start(first_body) == doc.line_end(first_body)
                        && cur_line == first_body
                        && range.start == doc.line_start(cur_line));
                if body_empty {
                    let full_start = block.open_line.start;
                    let full_end = block.close_line.as_ref().map_or(block.range.end, |c| c.end);
                    self.replace_with_selection(
                        full_start..full_end,
                        "",
                        Selection::caret(full_start),
                        cx,
                    );
                    return;
                }
            }
            if !forward && !self.editor.source {
                // 视觉行首按退格：先剥离当前行块前缀（任务框 → 列表/引用/标题），再按才合并上一段。
                let doc = &self.editor.doc;
                let line = doc.line_at(range.start);
                let line_start = doc.line_start(line);
                let line_end = doc.line_end(line);
                let raw_line = doc.slice(line_start..line_end);
                let content_start = self.live_content_start(line);
                if range.start == content_start && content_start > line_start {
                    if let Some(syntax) = self.editor.analysis() {
                        let task_idx = syntax.tasks.partition_point(|t| t.range.end <= line_start);
                        if let Some(task) = syntax
                            .tasks
                            .get(task_idx)
                            .filter(|t| t.range.start >= line_start && t.range.end <= line_end)
                        {
                            let rel_end = task.range.end - line_start;
                            let trailing = raw_line[rel_end..]
                                .chars()
                                .next()
                                .is_some_and(|ch| ch == ' ' || ch == '\t');
                            let task_end = (task.range.end + usize::from(trailing)).min(line_end);
                            if range.start == task_end {
                                let start = task.range.start;
                                self.replace_with_selection(
                                    start..task_end,
                                    "",
                                    Selection::caret(start),
                                    cx,
                                );
                                return;
                            }
                        }
                        if let Some(mark) = syntax
                            .item_mark_at(range.start)
                            .filter(|mark| mark.content == range.start)
                        {
                            let start = mark.marker.start;
                            self.replace_with_selection(
                                start..range.start,
                                "",
                                Selection::caret(start),
                                cx,
                            );
                            return;
                        }
                        if let Some(heading_prefix) =
                            syntax.heading_prefix_range(line_start, &raw_line)
                            && heading_prefix.end == range.start
                        {
                            let start = heading_prefix.start;
                            self.replace_with_selection(
                                start..heading_prefix.end,
                                "",
                                Selection::caret(start),
                                cx,
                            );
                            return;
                        }
                    }
                    if let Some(prefix) = parse_prefix(&raw_line)
                        && !prefix.quote.is_empty()
                        && range.start == line_start + prefix.quote.len()
                    {
                        let rel_gt = raw_line[..prefix.quote.len()].rfind('>').unwrap_or(0);
                        let strip_from = line_start + rel_gt;
                        self.replace_with_selection(
                            strip_from..range.start,
                            "",
                            Selection::caret(strip_from),
                            cx,
                        );
                        return;
                    }
                }
                if range.start == line_start
                    && line >= 2
                    && self.is_live_hidden_line(line - 1)
                    && layout::is_blank_line(doc, line - 1)
                    && !self.is_live_hidden_line(line - 2)
                {
                    let prev_end = doc.line_end(line - 2);
                    self.replace_with_selection(
                        prev_end..line_start,
                        "",
                        Selection::caret(prev_end),
                        cx,
                    );
                    return;
                }
            }
            if forward
                && !self.editor.source
                && let doc = &self.editor.doc
                && let line = doc.line_at(range.start)
                && range.start == doc.line_end(line)
                && line + 2 < doc.line_count()
                && self.is_live_hidden_line(line + 1)
                && layout::is_blank_line(doc, line + 1)
                && !self.is_live_hidden_line(line + 2)
            {
                let next_start = doc.line_start(line + 2);
                self.replace_with_selection(
                    range.start..next_start,
                    "",
                    Selection::caret(range.start),
                    cx,
                );
                return;
            }
            let next = self.editor.doc.grapheme(range.start, forward);
            self.replace(next.min(range.start)..next.max(range.start), "", cx);
        } else {
            self.replace(range, "", cx);
        }
    }

    fn edit_history(&mut self, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_composition(cx);
        let mut scroll = self.editor.list.logical_scroll_top();
        // 保存条目起点和条目内像素偏移，避免折行或长代码块被滚到块首。
        let start = if self.editor.source {
            let row = scroll.item_ix.min(self.editor.rows.count(&self.editor.doc).saturating_sub(1));
            self.editor.rows.range(&self.editor.doc, row).1.start
        } else {
            self.editor.tree().items.get(scroll.item_ix)
                .map_or(self.editor.doc.len(), |block| block.range.start)
        };
        let anchor = self.editor.doc.history_anchor(start, redo);
        let detail_positions = self.editor.open_details.iter().map(|&pos| self.editor.doc.history_anchor(pos, redo)).collect();
        let result = if redo {
            self.editor.doc.redo()
        } else {
            self.editor.doc.undo()
        };
        if let Some(selection) = result {
            self.editor.open_details = detail_positions;
            self.clear_grid_selection();
            self.editor.task_anim = None;
            self.editor.focus.focus(window);
            self.editor.selection = selection;
            self.editor.caret_on = true;
            self.editor.rows = Rows::new(&self.editor.doc);
            if self.editor.doc.len() <= 64 * 1024 {
                let text = self.editor.doc.snapshot().to_string();
                self.editor.parsed = Markdown::parse_with(&text, self.markdown_options());
                self.editor.parsed_revision = self.editor.doc.revision();
                self.editor.parsed_generation = self.editor.generation;
            }
            self.editor.block_tree =
                BlockTree::build(&self.editor.doc.snapshot().to_string(), &self.editor.parsed);
            self.normalize_live_caret();
            self.editor.reset_items();
            scroll.item_ix = self.editor.item_at(anchor);
            self.editor.list.scroll_to(scroll);
            self.schedule_parse(cx);
            self.schedule_draft(cx);
            cx.notify();
        }
    }

    fn clipboard_copy(&mut self, cut: bool, cx: &mut Context<Self>) {
        let range = self.editor.selection.range();
        if !range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.editor.doc.slice(range.clone()),
            ));
            if cut {
                self.replace(range, "", cx);
            }
        }
    }

    fn apply_plan(&mut self, plan: pumice_core::EditPlan, cx: &mut Context<Self>) {
        if plan.range.is_empty() && plan.replacement.is_empty() {
            self.editor.selection = plan.selection;
            self.editor.reveal(plan.selection.head);
            cx.notify();
        } else {
            self.replace_with_selection(plan.range, &plan.replacement, plan.selection, cx);
            self.editor.expanded_inline = plan.expand_owner;
        }
    }
    pub(crate) fn apply_format(&mut self, cmd: pumice_core::FormatCmd, cx: &mut Context<Self>) {
        let text = self.editor.doc.snapshot().to_string();
        self.apply_plan(
            pumice_core::plan_format(&text, self.editor.selection, &self.editor.parsed, cmd),
            cx,
        );
    }
    pub(crate) fn copy_plain(&self, cx: &mut Context<Self>) {
        let r = self.editor.selection.range();
        if !r.is_empty() {
            let text = self.editor.doc.snapshot().to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(pumice_core::plain_text_slice(
                &text,
                &self.editor.parsed,
                r,
            )));
        }
    }
    fn clipboard_paste(&mut self, cx: &mut Context<Self>) {
        if let Some(data) = cx.read_from_clipboard() {
            if let Some(ClipboardEntry::Image(image)) = data
                .entries()
                .iter()
                .find(|entry| matches!(entry, ClipboardEntry::Image(_)))
            {
                self.paste_image(image.bytes().to_vec(), cx);
            } else if let Some(text) = data.text() {
                if self.editor.parsed.front_matter.as_ref().is_some_and(|span| span.contains(&self.editor.selection.head)) {
                    // 粘贴到 YAML 选区时保留原文，避免网址被转换为 Markdown 链接。
                    self.replace(self.editor.selection.range(), &text, cx);
                    return;
                }
                let doc = self.editor.doc.snapshot().to_string();
                self.apply_plan(
                    pumice_core::plan_paste(&doc, self.editor.selection, &text),
                    cx,
                );
            }
        }
    }

    pub fn toggle_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_leave(window, cx);
        self.cancel_lang_edit(window, cx);
        self.clear_composition(cx);
        let top = self.editor.top_offset();
        let anchor_y = self
            .editor
            .layouts
            .borrow()
            .range(..=top)
            .next_back()
            .and_then(|(_, g)| g.position(top))
            .map(|p| p.y);
        let mut scroll = self.editor.list.logical_scroll_top();
        self.editor.source = !self.editor.source;
        self.normalize_live_caret();
        self.editor.reset_items();
        scroll.item_ix = self.editor.item_at(top);
        scroll.offset_in_item = px(0.);
        self.editor.list.scroll_to(scroll);
        if let Some(y) = anchor_y {
            cx.on_next_frame(window, move |this, _, cx| {
                if let Some(pos) = this
                    .editor
                    .layouts
                    .borrow()
                    .range(..=top)
                    .next_back()
                    .and_then(|(_, g)| g.position(top))
                {
                    this.editor.list.scroll_by(pos.y - y);
                    cx.notify();
                }
            });
        }
        self.editor.focus.focus(window);
        cx.notify();
    }

    pub fn clear_composition(&mut self, cx: &mut Context<Self>) {
        if let Some(old) = self.editor.composition.take() {
            let scroll = self.editor.list.logical_scroll_top();
            if !self.editor.source
                || old.rows.count(&old.view) != self.editor.rows.count(&self.editor.doc)
            {
                self.editor.reset_items();
                self.editor.list.scroll_to(scroll);
            }
            cx.notify();
        }
    }

    pub fn editor_view(
        &self,
        width: Pixels,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let weak = cx.weak_entity();
        let input = cx.entity();
        let focus = self.editor.focus.clone();
        self.editor.layouts.borrow_mut().clear();
        div()
            .id("editor")
            .key_context("Editor")
            .track_focus(&self.editor.focus)
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .bg(theme.window_bg)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(|this, _: &Left, _, cx| this.navigate("left", false, cx)))
            .on_action(cx.listener(|this, _: &Right, _, cx| this.navigate("right", false, cx)))
            .on_action(cx.listener(|this, _: &Up, _, cx| this.navigate("up", false, cx)))
            .on_action(cx.listener(|this, _: &Down, _, cx| this.navigate("down", false, cx)))
            .on_action(cx.listener(|this, _: &SelectLeft, _, cx| this.navigate("left", true, cx)))
            .on_action(cx.listener(|this, _: &SelectRight, _, cx| this.navigate("right", true, cx)))
            .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.navigate("up", true, cx)))
            .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.navigate("down", true, cx)))
            .on_action(cx.listener(|this, _: &Home, _, cx| this.navigate("home", false, cx)))
            .on_action(cx.listener(|this, _: &End, _, cx| this.navigate("end", false, cx)))
            .on_action(cx.listener(|this, _: &SelectHome, _, cx| this.navigate("home", true, cx)))
            .on_action(cx.listener(|this, _: &SelectEnd, _, cx| this.navigate("end", true, cx)))
            .on_action(cx.listener(|this, _: &Start, _, cx| this.navigate("start", false, cx)))
            .on_action(cx.listener(|this, _: &Finish, _, cx| this.navigate("finish", false, cx)))
            .on_action(cx.listener(|this, _: &Backspace, _, cx| this.erase(false, cx)))
            .on_action(cx.listener(|this, _: &Delete, _, cx| this.erase(true, cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.select_all_smart(cx)))
            .on_action(cx.listener(|this, _: &Enter, _, cx| this.handle_enter(cx)))
            .on_action(cx.listener(|this, _: &SoftBreak, _, cx| this.handle_soft_break(cx)))
            .on_action(cx.listener(|this, _: &ExitCodeBlock, _, cx| this.exit_code_block(cx)))
            .on_action(cx.listener(|this, _: &Tab, _, cx| this.indent_list(false, cx)))
            .on_action(cx.listener(|this, _: &BackTab, _, cx| {
                if !this.indent_code_block(true, cx) {
                    this.indent_list(true, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Bold, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Bold, cx)
            }))
            .on_action(cx.listener(|this, _: &Italic, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Italic, cx)
            }))
            .on_action(cx.listener(|this, _: &Underline, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Underline, cx)
            }))
            .on_action(cx.listener(|this, _: &InlineCode, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Code, cx)
            }))
            .on_action(cx.listener(|this, _: &Strike, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Strike, cx)
            }))
            .on_action(cx.listener(|this, _: &InsertLink, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Link, cx)
            }))
            .on_action(cx.listener(|this, _: &ClearFormat, _, cx| {
                this.apply_format(pumice_core::FormatCmd::ClearFormat, cx)
            }))
            .on_action(cx.listener(|this, _: &Paragraph, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Paragraph, cx)
            }))
            .on_action(cx.listener(|this, _: &PromoteHeading, _, cx| {
                this.apply_format(pumice_core::FormatCmd::PromoteHeading, cx)
            }))
            .on_action(cx.listener(|this, _: &DemoteHeading, _, cx| {
                this.apply_format(pumice_core::FormatCmd::DemoteHeading, cx)
            }))
            .on_action(cx.listener(|this, _: &Quote, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Quote, cx)
            }))
            .on_action(cx.listener(|this, _: &OrderedList, _, cx| {
                this.apply_format(pumice_core::FormatCmd::OrderedList, cx)
            }))
            .on_action(cx.listener(|this, _: &UnorderedList, _, cx| {
                this.apply_format(pumice_core::FormatCmd::UnorderedList, cx)
            }))
            .on_action(cx.listener(|this, _: &InsertTable, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Table, cx)
            }))
            .on_action(cx.listener(|this, _: &Heading1, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(1), cx)
            }))
            .on_action(cx.listener(|this, _: &Heading2, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(2), cx)
            }))
            .on_action(cx.listener(|this, _: &Heading3, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(3), cx)
            }))
            .on_action(cx.listener(|this, _: &Heading4, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(4), cx)
            }))
            .on_action(cx.listener(|this, _: &Heading5, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(5), cx)
            }))
            .on_action(cx.listener(|this, _: &Heading6, _, cx| {
                this.apply_format(pumice_core::FormatCmd::Heading(6), cx)
            }))
            .on_action(cx.listener(|this, _: &CopyPlain, _, cx| this.copy_plain(cx)))
            .on_action(cx.listener(|this, _: &InsertCodeFence, window, cx| {
                this.insert_code_block(window, cx)
            }))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.clipboard_copy(false, cx)))
            .on_action(cx.listener(|this, _: &Cut, _, cx| this.clipboard_copy(true, cx)))
            .on_action(cx.listener(|this, _: &Paste, _, cx| this.clipboard_paste(cx)))
            .on_action(
                cx.listener(|this, _: &Undo, window, cx| this.edit_history(false, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Redo, window, cx| this.edit_history(true, window, cx)),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    // 先冻结「按下之前」的展开态：按下瞬间界面保持不动，不会因为光标
                    // 移到按下点而重排；松开鼠标后才按新选区的首尾字符收敛。
                    let focused = this.editor.focus.is_focused(window);
                    let frozen = if this.editor.composition.is_some() {
                        // 组合态的 `view()` 是 overlay 文档，`clear_composition` 之后偏移失效。
                        None
                    } else {
                        let (doc, selection) = this.editor.view();
                        this.editor
                            .view_syntax()
                            .map(|syntax| frozen_at_press(syntax, doc, selection, focused))
                    };
                    this.editor.frozen_inline = frozen;
                    // 点击正文说明注意力回到文档，清除大纲的点击选中态。
                    this.outline_state.clear_selection();
                    this.editor.caret_on = true;
                    // 点正文等于离开图片，清除图片选中态。
                    this.editor.expanded_inline = None;
                    this.selected_picture = None;
                    let offset = hit(&this.editor.layouts.borrow(), event.position, true);
                    this.grid_leave(window, cx);
                    this.commit_lang_edit(None, window, cx);
                    this.editor.preferred_x.set(None);
                    if event.modifiers.platform || event.modifiers.control {
                        let target = offset.and_then(|at| {
                            let reference = this.editor.parsed.styles_in(at..at + 1).find(|s| {
                                s.style == MarkdownStyle::Footnote && s.range.contains(&at)
                            })?;
                            let label = this.editor.doc.slice(reference.range.clone()) + ":";
                            this.editor
                                .parsed
                                .blocks
                                .iter()
                                .find(|b| {
                                    this.editor.doc.slice(
                                        b.range.start
                                            ..this.editor.doc.floor_boundary(
                                                (b.range.start + label.len()).min(b.range.end),
                                            ),
                                    ) == label
                                })
                                .map(|def| def.range.start)
                        });
                        if let Some(target) = target {
                            this.jump(target, window, cx);
                            return;
                        }
                    }
                    // Ctrl+点击链接：打开默认浏览器，不移动光标。
                    if (event.modifiers.platform || event.modifiers.control)
                        && let Some(target) = offset
                            .and_then(|offset| {
                                this.editor
                                    .view_syntax()
                                    .and_then(|syntax| syntax.link_at(offset))
                            })
                            .map(|link| link.target.clone())
                    {
                        if let Some(fragment) = target.strip_prefix('#') {
                            if let Some(position) = this.editor.parsed.heading_anchor(fragment) {
                                this.jump_top(position, window, cx);
                            }
                        } else {
                            cx.open_url(&target);
                        }
                        this.editor.focus.focus(window);
                        return;
                    }
                    if let Some(offset) = offset.filter(|offset| *offset <= this.editor.doc.len()) {
                        let offset = this.editor.doc.floor_boundary(offset);
                        if !event.modifiers.shift {
                            this.editor.selection.anchor = offset;
                        }
                        this.editor.selection.head = offset;
                        this.normalize_live_caret();
                    }
                    this.clear_composition(cx);
                    this.editor.text_drag = TextDrag::Pressed(event.position);
                    this.editor.focus.focus(window);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                // 窗口外松开或失焦会丢掉 mouse_up：未按住左键却仍在拖选状态时立即复位，
                // 否则冻结快照会一直生效，后续无按键的移动也会继续扩选。
                if event.pressed_button.is_none()
                    && !matches!(this.editor.text_drag, TextDrag::Idle)
                {
                    this.editor.text_drag = TextDrag::Idle;
                    if this.editor.frozen_inline.take().is_some() {
                        cx.notify();
                    }
                }
                if this.editor.text_drag.should_extend(event.position) {
                    let anchor = this.editor.selection.anchor;
                    let offset = this
                        .hit_table_offset(event.position, anchor)
                        .or_else(|| hit(&this.editor.layouts.borrow(), event.position, true));
                    if let Some(offset) = offset {
                        let (doc, _) = this.editor.view();
                        this.editor.selection.head = doc.floor_boundary(offset);
                        this.editor.caret_on = true;
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.editor.text_drag = TextDrag::Idle;
                    // 拖选结束：解除冻结并按首尾字符重算，需要重绘才能收敛。
                    if this.editor.frozen_inline.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.editor.text_drag = TextDrag::Idle;
                    if this.editor.frozen_inline.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(
                list(self.editor.list.clone(), move |row, window, cx| {
                    let Some(entity) = weak.upgrade() else {
                        return div().into_any_element();
                    };
                    let w = entity.read(cx);
                    if w.editor.source {
                        return w.editor_row(row, width, theme, &entity, window, cx);
                    }
                    let tree = w.editor.tree();
                    let Some(block) = tree.items.get(row) else {
                        return div().into_any_element();
                    };
                    // 段落分隔行通常不入块树，光标落在其中时临时排出该行。
                    let (doc, selection) = w.editor.view();
                    let line = doc.line_at(selection.head);
                    let editing_gap = selection.range().is_empty()
                        && row == tree.item_for_offset(selection.head)
                        && doc.is_blank_line(line);
                    let gap_row = |window: &mut Window| w.editor_row(
                        w.editor.view_rows().first(line), width, theme, &entity, window, cx,
                    );
                    div()
                        // 虚拟列表单独测量每一项，外层须占满视口才能居中正文列。
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .when(row == 0, |el| el.pt(px(metrics::DOC_PAD_TOP)))
                        .when(editing_gap && line < block.first_line, |el| el.child(gap_row(window)))
                        .when(row + 1 == tree.items.len(), |el| el.pb(px(100.)))
                        .child(w.render_block(block, width, theme, &entity, window, cx))
                        .when(editing_gap && line > block.last_line, |el| el.child(gap_row(window)))
                        .into_any_element()
                })
                .size_full(),
            )
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        window.handle_input(&focus, ElementInputHandler::new(bounds, input), cx);
                    },
                )
                .absolute()
                .size_0(),
            )
    }

    pub(crate) fn editor_row(
        &self,
        row: usize,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let (doc, selection) = self.editor.view();
        if !self.editor.source
            && let Some(md) = self.editor.view_syntax()
        {
            let (_, r) = self.editor.view_rows().range(doc, row);
            let mut cursor = r.start;
            let mut flow = div().flex().flex_wrap().items_center().w(width);
            let mut mixed = false;
            for pic in md.pictures[md.pictures.partition_point(|p| p.range.start < r.start)..]
                .iter()
                .take_while(|p| p.range.start < r.end)
                .filter(|p| !p.block && p.range.end <= r.end)
            {
                if selection.range().is_empty()
                    && pic.range.start <= selection.head
                    && selection.head <= pic.range.end
                {
                    continue;
                }
                mixed = true;
                if cursor < pic.range.start {
                    flow = flow.child(self.render_segment(
                        row,
                        width,
                        theme,
                        entity,
                        window,
                        cx,
                        Some(cursor..pic.range.start),
                    ));
                }
                let frame = self.decorations(
                    div().flex_shrink_0(),
                    pic.range.clone(),
                    &[],
                    width,
                    &theme,
                    md,
                    entity,
                );
                flow = flow.child(frame);
                cursor = pic.range.end;
            }
            if mixed {
                if cursor < r.end {
                    flow = flow.child(self.render_segment(
                        row,
                        width,
                        theme,
                        entity,
                        window,
                        cx,
                        Some(cursor..r.end),
                    ));
                }
                return flow.into_any_element();
            }
        }
        self.render_segment(row, width, theme, entity, window, cx, None)
    }
    fn render_segment(
        &self,
        row: usize,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        window: &mut Window,
        cx: &App,
        segment: Option<Range<usize>>,
    ) -> AnyElement {
        let (doc, selection) = self.editor.view();
        let rows = self.editor.view_rows();
        if row >= rows.count(doc) {
            return div().into_any_element();
        }
        let (line, mut span) = rows.range(doc, row);
        let segmented = segment.is_some();
        if let Some(range) = segment {
            span = range;
        }
        let start = span.start;
        let mut raw = doc.slice(span.clone());
        let grid_end = if row == rows.first(line) {
            doc.line_start(line + 1)
        } else {
            span.end
        };
        if let Some(table) = self.grid_for_row(line, start..grid_end, width, entity) {
            return table;
        }
        let active = rows.row(doc, selection.head) == row
            && (!segmented || (span.start <= selection.head && selection.head <= span.end));
        let caret_on = self.editor.caret_on;
        let mode = self.editor.mode();
        // 两种模式都要解析结果：实时模式用它隐藏标记，源码模式用它给标记、代码与链接着色。
        // 组合态也走同一份平移过的解析，因此这里不再对组合做特殊处理。
        let syntax = self.editor.view_syntax();
        // 块级装饰（零高度行、代码卡片、网格、图片）只在实时模式生效。
        let syntax_live = (!mode.is_source()).then_some(syntax).flatten();
        let line_start = doc.line_start(line);

        // 实时模式零高度行：单个段落分隔空行、Setext 下划线、FrontMatter 围栏、隐藏代码围栏。
        // 它们统一折叠为 0px 高度，由导航跳过且不因光标停留而弹高。
        if syntax_live.is_some() && layout::is_live_hidden_line(syntax_live, doc, line)
            && !(active && selection.range().is_empty() && doc.is_blank_line(line))
        {
            return div().h_0().into_any_element();
        }

        // 代码块元数据在两种模式下都要：源码模式要用语言着色并保留围栏文本。
        let code_meta = syntax.and_then(|syntax| syntax.code_block_at(line_start));
        let raw_code_block = syntax_live
            .and_then(|syntax| syntax.code_block_at(line_start))
            .filter(|block| {
                !block.fenced || !block.content.is_empty() || block.close_line.is_some()
            });

        let mut empty_placeholder = false;
        let code_info = raw_code_block.map(|block| {
            let (first_body, last_body) = code_block_body_lines(doc, block);
            if block.fenced && block.content.is_empty() && block.close_line.is_some() {
                empty_placeholder = true;
            }
            let first_body_row = rows.first(first_body);
            let last_body_row = rows.first(last_body + 1).saturating_sub(1);
            let total_lines = last_body.saturating_sub(first_body) + 1;
            let digits = ((total_lines.max(1).ilog10() + 1).max(2)) as f32;
            let gutter_w = px(digits * 8. + metrics::CODE_GUTTER_PAD + 10.);
            let line_number =
                (row == rows.first(line)).then(|| line.saturating_sub(first_body) + 1);
            let caret_inside = block.range.contains(&selection.head);
            CodeRowInfo {
                block_start: block.range.start,
                fenced: block.fenced,
                language: block.language.clone(),
                info_span: block.info_span.clone(),
                copy_range: code_block_copy_range(doc, block),
                first_of_code: row == first_body_row,
                last_of_code: row == last_body_row,
                gutter_w,
                line_number,
                caret_inside,
            }
        });
        if empty_placeholder {
            raw.clear();
            span = start..start;
        }

        // 混合模式揭示规则：
        // 1. 光标停留在行内元素内部或末尾（`offset == span.end`）时展开其及祖先定界符；
        // 2. 非空选区只看首尾两个字符：命中哪处就展开哪处（含嵌套层），末端紧贴样式之后
        //    不展开该样式，被完整包住但不接触首尾的样式保持隐藏；
        // 3. 鼠标按下到松开之间沿用「按下前」的展开集合：按下瞬间界面不重排，拖动时
        //    末端移动也不改变展开，松开后才按新选区的首尾字符收敛；
        // 4. 输入法组合期间固定用组合起点计算，避免组合期间整行跳动。
        let selection_range = selection.range();
        let reveal_head = match self.editor.composition.as_ref() {
            Some(ime) => ime.original.start,
            None => selection.head,
        };
        let frozen = if self.editor.composition.is_some() {
            None
        } else {
            drag_frozen(&self.editor.text_drag, self.editor.frozen_inline.as_deref())
        };
        let mut revealed: Vec<Range<usize>> = if self.editor.composition.is_some() {
            syntax_live.map_or_else(Vec::new, |syntax| syntax.inline_owners_at(reveal_head))
        } else {
            syntax_live.map_or_else(Vec::new, |syntax| {
                revealed_inline_at(syntax, doc, selection, frozen)
            })
        };
        // 仅揭示当前标题的开头，行内标记仍按光标位置独立处理。
        // 按下到松开之间完全以冻结快照为准，标题前缀同样延后到松开后再判定。
        let editor_focused = self.editor.focus.is_focused(window);
        if editor_focused
            && frozen.is_none()
            && selection_range.is_empty()
            && start == line_start
            && doc.line_at(reveal_head) == line
            && let Some(prefix) = syntax_live.and_then(|md| md.heading_prefix_range(start, &raw))
        {
            revealed.push(prefix);
        }
        if let Some(owner) = &self.editor.expanded_inline
            && inline_owner_revealed(owner, doc, selection)
            && !revealed.contains(owner)
        {
            revealed.push(owner.clone());
        }
        let picture_edit = syntax_live.and_then(|m| {
            m.pictures.iter().find(|p| {
                p.block
                    && p.range.start >= start
                    && p.range.start < span.end
                    && ((active && selection_range.is_empty())
                        || (self.selected_picture == Some(p.range.start)
                            && selection_range.start >= p.range.start
                            && selection_range.end <= p.range.end))
            })
        });
        if let Some(p) = picture_edit {
            revealed.push(p.range.clone());
        }
        let marked = self.editor.composition.as_ref().map(|ime| &ime.marked);

        let mut heading = None;
        let mut rule = false;
        if let Some(syntax) = syntax_live {
            for style in syntax.styles_in(span.clone()) {
                match style.style {
                    MarkdownStyle::Heading(level) => heading = Some(level),
                    MarkdownStyle::Rule if !revealed.contains(&style.range) => rule = true,
                    _ => {}
                }
            }
        }

        // 块级信息来自 core 的解析结果：引用/列表给出缩进，代码块给出卡片边界。
        let (_quote_depth, item_depth) = syntax_live.map_or((0, 0), |syntax| {
            (
                syntax.quote_depth(line_start),
                syntax.item_depth(line_start),
            )
        });
        let line_end = doc.line_end(line);
        let line_task = syntax_live.and_then(|syntax| {
            let index = syntax
                .tasks
                .partition_point(|task| task.range.end <= line_start);
            syntax
                .tasks
                .get(index)
                .filter(|task| task.range.start < line_end)
        });
        let task =
            line_task.filter(|task| task.range.start >= start && task.range.start < span.end);
        let task_info = task.map(|task| {
            let bullet_start = syntax
                .into_iter()
                .flat_map(|s| s.styles_in(start..task.range.start))
                .find_map(|s| matches!(s.style, MarkdownStyle::Bullet).then_some(s.range.start));
            let prefix_start = bullet_start.unwrap_or(task.range.start);
            let rel_end = task.range.end.saturating_sub(start).min(raw.len());
            let trailing_space = raw[rel_end..]
                .chars()
                .next()
                .is_some_and(|ch| ch == ' ' || ch == '\t');
            let content_start = task.range.end + usize::from(trailing_space);
            (
                bullet_start,
                prefix_start,
                content_start,
                task.range.clone(),
                task.checked,
            )
        });
        // 块级前缀（`- [ ] ` / `- ` / `1. `）在实时模式下由固定槽位承担，永不因光标或选区退回源码。
        let checkbox = task_info.is_some();
        let task_hide = if checkbox {
            task_info
                .as_ref()
                .map(|(_, prefix_start, content_start, _, _)| *prefix_start..*content_start)
        } else {
            None
        };
        let task_strike_from = line_task.filter(|t| t.checked).map(|_| {
            task_info
                .as_ref()
                .map_or(start, |(_, _, content_start, _, _)| *content_start)
        });

        let item_mark = syntax_live
            .and_then(|syntax| syntax.item_mark_at(line_start))
            .filter(|mark| mark.marker.start >= start && mark.marker.start < span.end);
        let slot = if checkbox {
            0.
        } else if item_mark.is_some() {
            layout::LIST_SLOT_W
        } else {
            0.
        };
        let indent = px(item_depth as f32 * layout::LIST_INDENT)
            .min((width - px(80.)).max(px(0.)));
        // 源码模式把行号槽放在正文左侧，与代码块行号槽同一套度量。
        let gutter_w = if mode.is_source() {
            px(layout::source_gutter_width(doc.line_count()))
        } else {
            code_info.as_ref().map_or(px(0.), |info| info.gutter_w)
        };
        let mut text_width = (width - indent - gutter_w).max(px(1.));

        // 块间外边距由外层容器 `gap_before` 按 CSS 折叠一次承担；
        // 内层 `pad_top`/`pad_bottom` 只承载代码卡片与引用块自身的视觉内边距。
        let last_row_of_line = row == rows.first(line + 1).saturating_sub(1);
        let first_row_of_line = row == rows.first(line);
        let gap_before = if mode.is_source() && first_row_of_line {
            layout::collapsed_gap_before(syntax_live, doc, line)
        } else {
            0.
        };
        let (pad_top, pad_bottom) = if let Some(info) = &code_info {
            (
                if info.first_of_code {
                    px(metrics::CODE_PAD_TOP)
                } else {
                    px(0.)
                },
                if info.last_of_code {
                    px(if info.fenced {
                        metrics::CODE_PAD_BOTTOM
                    } else {
                        10.
                    })
                } else {
                    px(0.)
                },
            )
        } else {
            (px(0.), px(0.))
        };

        let row_hits: Vec<Range<usize>> = search::hits_in_row(&self.editor.hits, span.clone())
            .cloned()
            .collect();
        let current = self.editor.current_hit();
        // 源码模式下围栏行不折成卡片，但仍属于代码块：保留等宽字体与语言着色。
        let in_code = code_info.is_some() || (mode.is_source() && code_meta.is_some());
        let code_tokens = if in_code && !raw.is_empty() {
            code_meta
                .map(|block| {
                    let lines = self.editor.code_highlight(block);
                    // 整块 token 相对代码行行首，换算到本显示行（超长行会被拆段）。
                    let first = doc.line_at(block.content.start);
                    let shift = line_start as isize - start as isize;
                    lines
                        .get(line.saturating_sub(first))
                        .map(|tokens| {
                            tokens
                                .iter()
                                .filter_map(|token| {
                                    let from = (token.range.start as isize + shift)
                                        .clamp(0, raw.len() as isize)
                                        as usize;
                                    let to = (token.range.end as isize + shift)
                                        .clamp(0, raw.len() as isize)
                                        as usize;
                                    (to > from).then(|| HighlightToken {
                                        range: from..to,
                                        kind: token.kind,
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        // 分段路径（行内图片）依赖分段尾随空格提供图文间距，保持原样；
        // 整行则让行尾空白悬挂，不参与整形宽度。
        let projection_raw = if segmented {
            raw.as_str()
        } else {
            hanging_tail(&raw)
        };
        let mut projection = Projection::new(
            projection_raw,
            start,
            syntax,
            &revealed,
            marked,
            mode,
            in_code,
            &code_tokens,
            task_hide.as_ref(),
            task_strike_from,
            &theme,
            &row_hits,
            current.as_ref(),
        );
        // 行排版缓存：纯滚动时 revision、选区、宽度都没变，直接复用上一帧的
        // shaping 结果，避免每帧重复排版（shaping 是行渲染里最贵的一步）。
        let width = if segmented {
            let natural = if projection.has_scaled_runs() {
                shape_rich_row(&projection, px(100_000.), window)
                    .iter()
                    .flat_map(|sub| sub.chunks.iter())
                    .map(|c| c.x_end)
                    .max()
                    .unwrap_or(px(0.))
            } else {
                window
                    .text_system()
                    .shape_line(
                        projection.display.clone(),
                        projection.font_size,
                        &projection.runs,
                        None,
                    )
                    .width
            };
            text_width = text_width.min(natural.ceil().max(px(1.)));
            text_width + indent + gutter_w
        } else {
            width
        };
        let shape_key = ShapeKey {
            revision: doc.revision(),
            generation: self.editor.generation,
            width: f32::from(text_width).to_bits(),
            anchor: selection.anchor,
            head: selection.head,
            source: mode.is_source(),
            hits: self.editor.hits.len(),
            hit: self.editor.hit,
            editor_focused,
            composing: self.editor.composition.is_some(),
            dark: theme.dark,
        };
        let cached = self
            .editor
            .shapes
            .borrow()
            .get(&start)
            .filter(|entry| !shape_key.composing && entry.key == shape_key
                && entry.projection.display == projection.display)
            .cloned();
        let (layout, mut projection, bg_spans) = match cached {
            Some(entry) => (
                entry.layout.clone(),
                entry.projection.clone(),
                entry.bg_spans.clone(),
            ),
            None => {
                // 把高亮/自定义背景/查找命中的底色抽到底层画布，确保选区叠在上面始终可见。
                let bg_spans = extract_bg_spans(&mut projection);
                let layout = if projection.has_scaled_runs() {
                    RowLayout::Rich(shape_rich_row(&projection, text_width, window))
                } else {
                    let lines = window
                        .text_system()
                        .shape_text(
                            projection.display.clone(),
                            projection.font_size,
                            &projection.runs,
                            Some(text_width),
                            None,
                        )
                        .map(|lines| lines.into_iter().collect::<Vec<_>>())
                        .unwrap_or_default();
                    RowLayout::Wrapped(lines)
                };
                if self.editor.shapes.borrow().len() > 1024 {
                    self.editor.shapes.borrow_mut().clear();
                }
                self.editor.shapes.borrow_mut().insert(
                    start,
                    Rc::new(ShapeEntry {
                        key: shape_key,
                        layout: layout.clone(),
                        projection: projection.clone(),
                        bg_spans: bg_spans.clone(),
                    }),
                );
                (layout, projection, bg_spans)
            }
        };
        // 块级图片独占一行时，隐藏语法后行内无文本，不保留 27.2px 空行高度。
        let block_picture_line =
            syntax_live.is_some_and(|syntax| syntax.is_block_picture_line(line_start, line_end));
        let block_picture_line = block_picture_line && picture_edit.is_none();
        let height = if block_picture_line {
            px(0.)
        } else {
            layout.height(projection.line_height)
        };
        let line_height = projection.line_height;
        let font_size = projection.font_size;
        let rich_sublines = match &layout {
            RowLayout::Rich(sublines) => Some(sublines.clone()),
            RowLayout::Wrapped(_) => None,
        };
        let runs_for_text = if rich_sublines.is_some() {
            Vec::new()
        } else {
            std::mem::take(&mut projection.runs)
        };
        let text_el = if let Some(sublines) = rich_sublines {
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    for (sub_ix, sub) in sublines.iter().enumerate() {
                        let sub_y = bounds.top() + line_height * sub_ix as f32;
                        for chunk in &sub.chunks {
                            _ = chunk.shaped.paint(
                                point(bounds.left() + chunk.x_start, sub_y + chunk.y_offset),
                                line_height,
                                window,
                                cx,
                            );
                        }
                    }
                },
            )
            .size_full()
            .into_any_element()
        } else {
            StyledText::new(projection.display.clone())
                .with_runs(runs_for_text)
                .into_any_element()
        };
        let layouts = self.editor.layouts.clone();
        let focus = self.editor.focus.clone();
        let first_of_code = code_info.as_ref().is_some_and(|item| item.first_of_code);
        let last_of_code = code_info.as_ref().is_some_and(|item| item.last_of_code);
        let setext_line = syntax_live.is_some_and(|s| s.setext_underline(line_start));
        let heading_underline =
            should_draw_heading_underline(heading, last_row_of_line, setext_line);
        let pad_outer = px(metrics::CODE_PAD_OUTER);
        let caret_pos = Rc::new(Cell::new(None));
        let caret_pos_writer = caret_pos.clone();
        let bg_canvas = canvas(
            move |bounds, _, _| Geometry {
                bounds,
                layout,
                projection,
                line_height,
                selection: theme.sel,
                bg_spans,
            },
            move |bounds, geometry, window, _| {
                // 源码模式的当前行淡底：先于文字绘制，避免盖住选区与光标。
                // 向左扩出 gutter_w，让底色覆盖行号槽，形成整行高亮。
                if mode.is_source() && active {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left() - gutter_w, bounds.top()),
                            size(bounds.size.width + gutter_w, bounds.size.height),
                        ),
                        theme.hover,
                    ));
                }
                geometry.paint_code_pills(&theme, window);
                geometry.paint_bg_spans(window);
                if focus.is_focused(window) {
                    geometry.paint_selection(selection, window);
                }
                if rule {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left(), bounds.top() + line_height * 0.5),
                            size(bounds.size.width, px(2.)),
                        ),
                        theme.rule,
                    ));
                }
                if heading_underline {
                    let color = if heading == Some(1) {
                        theme.heading_rule
                    } else {
                        theme.rule
                    };
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left(), bounds.bottom() - px(1.)),
                            size(bounds.size.width, px(1.)),
                        ),
                        color,
                    ));
                }
                if active
                    && !block_picture_line
                    && caret_on
                    && selection.range().is_empty()
                    && focus.is_focused(window)
                {
                    caret_pos_writer.set(geometry.position(selection.head));
                }
                layouts
                    .borrow_mut()
                    .insert(geometry.projection.source_start, geometry);
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .w(text_width)
        .h(height);
        let caret_canvas = canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                if let Some(caret) = caret_pos.get() {
                    window.paint_quad(fill(
                        Bounds::new(caret, size(px(1.5), line_height)),
                        theme.accent,
                    ));
                }
            },
        )
        .absolute()
        .inset_0();
        // 三层绘制顺序：底层胶囊背景与选区 → 中层文本字形 → 顶层光标，避免行内代码遮挡选区或光标。
        // 列表标记槽：圆点或编号右对齐在槽内，与任务复选框同一套绝对定位。
        let bullet = (slot > 0.).then(|| {
            let label = match item_mark {
                Some(mark) if mark.ordered => {
                    format!("{}{}", mark.number.unwrap_or(1), mark.delimiter)
                }
                _ => ["•", "◦", "▪"][item_depth.saturating_sub(1) % 3].to_owned(),
            };
            let ordered = item_mark.is_some_and(|mark| mark.ordered);
            div()
                .absolute()
                .left(px(-slot))
                .top_0()
                .w(px(slot))
                .h(line_height)
                .flex()
                .items_center()
                .justify_end()
                .pr(px(if ordered { 7. } else { 10. }))
                .text_size(font_size)
                .text_color(theme.text_2)
                .child(label)
        });
        let inner = div()
            .id(("row", span.start))
            .relative()
            .w(text_width)
            .h(height)
            .text_size(font_size)
            .line_height(line_height)
            .child(bg_canvas)
            .child(text_el)
            .when_some(bullet, |el, bullet| el.child(bullet))
            .child(caret_canvas);
        let stack = if let Some(info) = code_info {
            let hover_key: SharedString = format!("code:{}", info.block_start).into();
            let hovered = self.is_hovered(&hover_key);
            let is_copied = self.code_block.is_copied(info.block_start);
            // 卡片背景与行号分隔线必须在行号槽与正文之前绘制，避免遮盖左侧行号数字。
            let card_bg = canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let mut radii = Corners::<Pixels>::default();
                    if first_of_code {
                        radii.top_left = px(8.);
                        radii.top_right = px(8.);
                    }
                    if last_of_code {
                        radii.bottom_left = px(8.);
                        radii.bottom_right = px(8.);
                    }
                    let card = Bounds::new(
                        point(bounds.left() - pad_outer, bounds.top()),
                        size(bounds.size.width + pad_outer * 2., bounds.size.height),
                    );
                    window.paint_quad(quad(
                        card,
                        radii,
                        theme.code_bg,
                        Edges {
                            top: if first_of_code { px(1.) } else { px(0.) },
                            right: px(1.),
                            bottom: if last_of_code { px(1.) } else { px(0.) },
                            left: px(1.),
                        },
                        theme.border,
                        BorderStyle::default(),
                    ));
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left() + gutter_w - px(8.), bounds.top()),
                            size(px(1.), bounds.size.height),
                        ),
                        theme.border,
                    ));
                },
            )
            .absolute()
            .inset_0();
            let gutter = div()
                .w(info.gutter_w)
                .h(line_height)
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_end()
                .pr(px(16.))
                .text_size(px(11.5))
                .font_family(theme.mono())
                .text_color(fade(theme.text_3, 0.7))
                .when_some(info.line_number, |el, num| el.child(num.to_string()));
            let mut card_row = div()
                .id(("code-row", row))
                .relative()
                .w(gutter_w + text_width)
                .pt(pad_top)
                .pb(pad_bottom)
                .on_hover(hover_handler(entity.clone(), self.hover_state(), hover_key))
                .child(card_bg)
                .child(
                    div()
                        .flex()
                        .items_start()
                        .w_full()
                        .child(gutter)
                        .child(inner),
                );
            if info.first_of_code {
                let owner = entity.clone();
                let copy_range = info.copy_range.clone();
                let block_start = info.block_start;
                card_row = card_row.child(
                    div()
                        .id(("copy-block", block_start))
                        .absolute()
                        .right(px(0.))
                        .top(px(5.))
                        .px(px(7.))
                        .py(px(2.))
                        .rounded(px(4.))
                        .bg(theme.code_bg)
                        .text_size(px(11.5))
                        .text_color(if is_copied {
                            theme.accent
                        } else {
                            theme.text_3
                        })
                        .cursor_pointer()
                        .when(hovered || is_copied, |el| el.opacity(1.))
                        .when(!hovered && !is_copied, |el| el.opacity(0.))
                        .hover(|el| el.bg(theme.hover).text_color(theme.text))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, _, cx| {
                            let text = copy_range.clone();
                            owner.update(cx, |this, cx| {
                                this.copy_code_block(block_start, text, cx);
                            })
                        })
                        .child(if is_copied { "已复制" } else { "复制" }),
                );
            }
            if info.last_of_code && info.fenced {
                card_row = card_row.child(div().absolute().right(px(0.)).bottom(px(4.)).child(
                    self.render_lang_control(
                        info.block_start,
                        info.info_span,
                        info.language.as_deref(),
                        hovered,
                        info.caret_inside,
                        entity,
                        cx,
                    ),
                ));
            }
            card_row.into_any_element()
        } else if mode.is_source() {
            // 源码模式：行号槽 + 正文，行号只挂在源文行的首个显示行上。
            let number = (row == rows.first(line)).then_some(line + 1);
            let gutter = div()
                .w(gutter_w)
                .h(line_height)
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_end()
                .pr(px(12.))
                .text_size(px(11.5))
                .font_family(theme.mono())
                .text_color(fade(theme.text_3, 0.85))
                .when_some(number, |el, num| el.child(num.to_string()));
            div()
                .flex()
                .items_start()
                .w_full()
                .pt(pad_top)
                .pb(pad_bottom)
                .child(gutter)
                .child(inner)
                .into_any_element()
        } else {
            let task_box = if checkbox && let Some((_, _, _, task_range, checked)) = task_info {
                let hover_key: SharedString = format!("task:{}", task_range.start).into();
                let hovered = self.is_hovered(&hover_key);
                let anim_seq = self
                    .editor
                    .task_anim
                    .and_then(|(start, _, seq)| (start == task_range.start).then_some(seq));
                let anim_t = Rc::new(Cell::new(if anim_seq.is_some() {
                    0.0_f32
                } else {
                    1.0_f32
                }));
                let anim_t_paint = anim_t.clone();
                let box_canvas = canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        let t = anim_t_paint.get();
                        let (fill_t, check_opacity, check_scale, box_scale) = if checked {
                            (t, t, 0.6 + 0.4 * t, 0.92 + 0.08 * t)
                        } else if anim_seq.is_some() {
                            (1.0 - t, 1.0 - t, 1.0 - 0.35 * t, 0.96 + 0.04 * t)
                        } else {
                            (0.0, 0.0, 0.6, 1.0)
                        };
                        let center = bounds.center();
                        let box_size = px(15.) * box_scale;
                        let square = Bounds::new(
                            point(center.x - box_size * 0.5, center.y - box_size * 0.5),
                            size(box_size, box_size),
                        );
                        let rest_border = if hovered {
                            theme.accent
                        } else {
                            theme.border_strong
                        };
                        if fill_t < 0.999 {
                            let border_color = mix(rest_border, theme.accent, fill_t);
                            window.paint_quad(quad(
                                square,
                                Corners::all(px(4.)),
                                transparent_black(),
                                px(1.4),
                                border_color,
                                BorderStyle::default(),
                            ));
                        }
                        if fill_t > 0.001 {
                            window.paint_quad(
                                fill(square, fade(theme.accent, fill_t))
                                    .corner_radii(Corners::all(px(4.))),
                            );
                        }
                        if check_opacity > 0.01 {
                            let icon = px(9.) * check_scale;
                            _ = window.paint_svg(
                                Bounds::new(
                                    point(center.x - icon * 0.5, center.y - icon * 0.5),
                                    size(icon, icon),
                                ),
                                icons::CHECK.into(),
                                TransformationMatrix::default(),
                                fade(rgb(0xffffff), check_opacity),
                                cx,
                            );
                        }
                    },
                )
                .size_full();
                let owner = entity.clone();
                let click_range = task_range.clone();
                let box_el = div()
                    .id(("task-box", task_range.start))
                    .absolute()
                    .left(px(-28.5))
                    .top(pad_top + (line_height - px(22.)) * 0.5)
                    .w(px(22.))
                    .h(px(22.))
                    .cursor_pointer()
                    .on_hover(hover_handler(entity.clone(), self.hover_state(), hover_key))
                    .active(|el| el.opacity(0.82))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        owner.update(cx, |this, cx| {
                            this.editor.caret_on = true;
                            this.grid_leave(window, cx);
                            this.toggle_task(click_range.clone(), cx);
                            this.editor.focus.focus(window);
                        });
                    })
                    .child(box_canvas);
                let box_el = if let Some(seq) = anim_seq {
                    let anim_writer = anim_t.clone();
                    box_el
                        .with_animation(
                            ("task-check", seq),
                            anim::eased(anim::CHECK),
                            move |element, delta| {
                                anim_writer.set(delta);
                                element
                            },
                        )
                        .into_any_element()
                } else {
                    box_el.into_any_element()
                };
                Some(box_el)
            } else {
                None
            };
            div()
                .relative()
                .w(text_width)
                .pt(pad_top)
                .pb(pad_bottom)
                .when_some(task_box, |el, bx| el.child(bx))
                .child(inner)
                .into_any_element()
        };
        let line_row = div()
            .flex()
            .w(width)
            .child(div().w(indent).flex_shrink_0())
            .child(stack);
        let top_pad = if mode.is_source() && row == 0 && !segmented {
            metrics::DOC_PAD_TOP + gap_before
        } else {
            gap_before
        };
        let mut content = div()
            .flex()
            .flex_col()
            .items_center()
            .w_full()
            .when(top_pad > 0., |el| el.pt(px(top_pad)))
            .child(line_row);
        if !segmented && let Some(syntax) = syntax_live {
            content = self.decorations(
                content,
                span.clone(),
                &revealed,
                width,
                &theme,
                syntax,
                entity,
            );
        }
        // 悬停显示 URL：行内链接不是独立元素，只能把 tooltip 挂在行上，
        // 再用鼠标位置反查当前链接，命中时才挂，避免整行都弹提示。
        // `tooltip` 属于 Stateful 的交互 API，所以行容器先取一个 id。
        let row_links: Vec<(Range<usize>, SharedString)> =
            syntax_live.map_or_else(Vec::new, |syntax| {
                syntax
                    .links
                    .iter()
                    .filter(|link| link.range.start < span.end && span.start < link.range.end)
                    .map(|link| (link.range.clone(), SharedString::from(link.target.clone())))
                    .collect()
            });
        let mut content = content.id(("row-wrap", start));
        if !row_links.is_empty() {
            let links = row_links;
            let layouts = self.editor.layouts.clone();
            let owner = entity.clone();
            content = content.on_mouse_move(move |event, _, cx| {
                let offset = hit(&layouts.borrow(), event.position, false);
                let target = offset.and_then(|offset| {
                    links
                        .iter()
                        .find(|(range, _)| range.contains(&offset))
                        .map(|(_, target)| target.clone())
                });
                owner.update(cx, |this, cx| {
                    if this.link_tip != target {
                        this.link_tip = target;
                        cx.notify();
                    }
                });
            });
            if let Some(tip) = self.link_tip.clone() {
                content =
                    content.tooltip(move |_, cx| cx.new(|_| Tip::new(tip.clone(), theme)).into());
            }
        }
        content.into_any_element()
    }
}

struct CodeRowInfo {
    block_start: usize,
    fenced: bool,
    language: Option<String>,
    info_span: Range<usize>,
    copy_range: Range<usize>,
    first_of_code: bool,
    last_of_code: bool,
    gutter_w: Pixels,
    line_number: Option<usize>,
    caret_inside: bool,
}

fn code_block_body_lines(doc: &Document, block: &CodeBlock) -> (usize, usize) {
    if !block.fenced {
        return (
            doc.line_at(block.range.start),
            doc.line_at(block.range.end.saturating_sub(1).max(block.range.start)),
        );
    }
    if !block.content.is_empty() {
        let first = doc.line_at(block.content.start);
        let last = if let Some(close) = &block.close_line {
            doc.line_at(close.start).saturating_sub(1).max(first)
        } else {
            doc.line_at(block.content.end.saturating_sub(1).max(block.content.start))
        };
        return (first, last);
    }
    if let Some(close) = &block.close_line {
        let line = doc.line_at(close.start);
        return (line, line);
    }
    let line = doc.line_at(block.open_line.start);
    (line, line)
}

fn code_block_copy_range(doc: &Document, block: &CodeBlock) -> Range<usize> {
    if !block.fenced {
        return block.range.clone();
    }
    if block.content.is_empty() {
        return block.content.clone();
    }
    let (_, last) = code_block_body_lines(doc, block);
    block.content.start..doc.line_end(last).max(block.content.start)
}

/// 非空白字符数；front matter 不计入字数。
fn count_words(text: &str, front_matter: Option<&Range<usize>>) -> usize {
    front_matter
        .and_then(|front| text.get(front.end..))
        .unwrap_or(text)
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .count()
}

fn is_hidden_fence_line(doc: &Document, block: &CodeBlock, line: usize) -> bool {
    if !block.fenced {
        return false;
    }
    let open = doc.line_at(block.open_line.start);
    if !block.content.is_empty() {
        return line == open
            || block
                .close_line
                .as_ref()
                .is_some_and(|close| line == doc.line_at(close.start));
    }
    block.close_line.is_some() && line == open
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct RunScale {
    scale: f32,
    y_shift: f32,
}

impl RunScale {
    const NORMAL: Self = Self {
        scale: 1.0,
        y_shift: 0.0,
    };
}

#[derive(Clone)]
pub(crate) struct Projection {
    source_start: usize,
    source_end: usize,
    ranges: Vec<(Range<usize>, Range<usize>)>,
    code_spans: Vec<Range<usize>>,
    key_spans: Vec<Range<usize>>,
    pub(crate) display: SharedString,
    pub(crate) runs: Vec<TextRun>,
    run_scales: Vec<RunScale>,
    font_size: Pixels,
    line_height: Pixels,
}

impl Projection {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        raw: &str,
        start: usize,
        syntax: Option<&Markdown>,
        revealed: &[Range<usize>],
        marked: Option<&Range<usize>>,
        mode: RenderMode,
        in_code: bool,
        code_tokens: &[HighlightToken],
        task_hide: Option<&Range<usize>>,
        task_strike_from: Option<usize>,
        theme: &Theme,
        hits: &[Range<usize>],
        current: Option<&Range<usize>>,
    ) -> Self {
        let source = mode.is_source();
        let span = start..start + raw.len();
        let styles: Vec<_> = syntax
            .into_iter()
            .flat_map(|syntax| syntax.styles_in(span.clone()))
            .filter(|style| style.range.end > start)
            .collect();
        // 本行的全部标记 token：实时模式下未揭示的要隐藏，源码模式下要保留并弱化着色。
        let marks: Vec<_> = syntax
            .into_iter()
            .flat_map(|syntax| syntax.markers_in(span.clone()))
            .filter(|mark| mark.token.end > start)
            .collect();
        let hidden: Vec<_> = marks
            .iter()
            .copied()
            .filter(|mark| {
                mode.show_markers()
                    && !syntax.is_some_and(|m| {
                        m.empty_pairs
                            .iter()
                            .any(|r| r.start <= mark.token.start && mark.token.end <= r.end)
                    })
                    && !revealed.contains(&mark.owner)
                    && !(mark.block && revealed.contains(&mark.token))
            })
            .collect();
        // 链接 URL 属于标记：实时模式把它揭示出来时也要弱化，不能整段套链接色与下划线。
        let link_owners: Vec<Range<usize>> = syntax
            .into_iter()
            .flat_map(|syntax| syntax.links.iter())
            .filter(|link| link.range.start < span.end && span.start < link.range.end)
            .map(|link| link.range.clone())
            .collect();
        let link_marks: Vec<_> = marks
            .iter()
            .copied()
            .filter(|mark| link_owners.contains(&mark.owner))
            .collect();
        // 转义与实体的显示替换：按起点查找，渲染时用解码文本替换源文切片。
        let replacements: Vec<&pumice_core::Replacement> = syntax
            .into_iter()
            .flat_map(|syntax| syntax.replacements.iter())
            .filter(|item| item.range.end > start && item.range.start < span.end)
            .collect();
        // 围栏行（含语言信息）在源码模式整行弱化，与代码正文拉开层次。
        let fence_line = syntax.is_some_and(|syntax| {
            syntax.code_blocks.iter().any(|block| {
                block.open_line.start == start
                    || block.close_line.as_ref().is_some_and(|c| c.start == start)
            })
        });
        let mut points = vec![span.start, span.end];
        for range in styles
            .iter()
            .map(|style| &style.range)
            .chain(hidden.iter().map(|mark| &mark.token))
            .chain(hits.iter())
            .chain(marked)
            .chain(task_hide)
        {
            points.push(range.start.clamp(span.start, span.end));
            points.push(range.end.clamp(span.start, span.end));
        }
        {
            // 源码模式不隐藏标记，但要按标记边界切分 run 才能单独着色。
            for mark in &marks {
                points.push(mark.token.start.clamp(span.start, span.end));
                points.push(mark.token.end.clamp(span.start, span.end));
            }
        }
        // 链接标记（`](url)`）无论是否揭示都要单独成段：揭示态用弱化色显示 URL。
        for mark in &link_marks {
            points.push(mark.token.start.clamp(span.start, span.end));
            points.push(mark.token.end.clamp(span.start, span.end));
        }
        // 转义/实体的替换必须整段对齐，否则显示映射会错位。
        for item in &replacements {
            points.push(item.range.start.clamp(span.start, span.end));
            points.push(item.range.end.clamp(span.start, span.end));
        }
        if let Some(strike_from) = task_strike_from {
            points.push(strike_from.clamp(span.start, span.end));
        }
        for token in code_tokens {
            points.push((start + token.range.start).clamp(span.start, span.end));
            points.push((start + token.range.end).clamp(span.start, span.end));
        }
        points.sort_unstable();
        points.dedup();
        let mut result = Self {
            source_start: start,
            source_end: span.end,
            ranges: Vec::new(),
            code_spans: Vec::new(),
            key_spans: Vec::new(),
            display: "".into(),
            runs: Vec::new(),
            run_scales: Vec::new(),
            font_size: px(metrics::BODY_SIZE),
            line_height: px(metrics::BODY_LINE),
        };
        let header = styles.iter().find_map(|style| match style.style {
            MarkdownStyle::Heading(level) => Some(level),
            _ => None,
        });
        if let Some(level) = header {
            let (size, line) = theme.heading(level);
            result.font_size = size;
            result.line_height = line;
        }
        if in_code {
            result.font_size = px(metrics::CODE_FONT_SIZE);
            result.line_height = px(metrics::CODE_LINE_HEIGHT);
        }
        // YAML front matter 按紧凑元数据块渲染：等宽、次级文字色、更小的行高。
        let front_matter = styles
            .iter()
            .any(|style| matches!(style.style, MarkdownStyle::FrontMatter));
        if front_matter {
            result.font_size = px(13.6);
            result.line_height = px(13.6 * 1.45);
        }
        let mut display = String::new();
        let mut last_code_source: Option<Range<usize>> = None;
        for pair in points.windows(2) {
            let range = pair[0]..pair[1];
            // 未展开的行内公式使用开标记的位置承载徽标，命中仍映射回源文。
            let math_badge = hidden.iter().any(|mark| {
                mark.token == range
                    && mark.token.len() == 1
                    && mark.token.start == mark.owner.start
                    && styles.iter().any(|style| {
                        style.style == MarkdownStyle::Math && style.range == mark.owner
                    })
            });
            if !math_badge && hidden.iter().any(|mark| mark.token.contains(&range.start)) {
                continue;
            }
            let Some(text) = raw.get(range.start - start..range.end - start) else {
                continue;
            };
            let task_done_content = task_strike_from.is_some_and(|from| range.start >= from);
            let base_color = if task_done_content {
                theme.text_3
            } else {
                theme.text
            };
            let mut run = TextRun {
                len: text.len(),
                font: font(if source || in_code {
                    theme.mono()
                } else {
                    theme.font()
                }),
                color: base_color.into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let mut display_text = if math_badge { "Math " } else { text };
            // 源码模式显示原始源文，替换只作用于实时模式。
            if !source
                && let Some(replacement) = replacements.iter().find(|item| item.range == range)
            {
                display_text = replacement.text.as_str();
            }
            if let Some(level) = header {
                run.font.weight = theme.heading_weight(level);
                if level >= 6 {
                    run.color = theme.heading_color(level).into();
                }
            }
            let mut inline_code_source: Option<Range<usize>> = None;
            let mut explicit_color = false;
            let mut explicit_bg = false;
            let mut run_scale = RunScale::NORMAL;
            for style in styles
                .iter()
                .filter(|style| style.range.contains(&range.start))
            {
                match style.style {
                    MarkdownStyle::Underline => {
                        run.underline = Some(UnderlineStyle {
                            thickness: px(1.),
                            color: None,
                            wavy: false,
                        })
                    }
                    MarkdownStyle::HtmlTextColor(color) => {
                        explicit_color = true;
                        run.color = rgb(color).into();
                    }
                    MarkdownStyle::HtmlBackground(color) => {
                        explicit_bg = true;
                        run.background_color = Some(rgb(color).into());
                    }
                    MarkdownStyle::Keyboard => {
                        run.font.family = theme.mono().into();
                        if !source {
                            run.color = theme.kbd_fg.into();
                            run_scale.scale = metrics::KBD_SCALE;
                        }
                    }
                    MarkdownStyle::Math => {
                        run.font.family = theme.mono().into();
                        run.background_color = Some(theme.inline_code_bg.into());
                    }
                    MarkdownStyle::Strong => run.font.weight = FontWeight::BOLD,
                    MarkdownStyle::Emphasis => run.font.style = FontStyle::Italic,
                    MarkdownStyle::Code => {
                        run.font.family = theme.mono().into();
                        // 行内代码胶囊改由底层画布绘制，不设置 run.background_color 以免遮挡选区与光标。
                        // 源码模式不画胶囊，改用弱底色标记这段代码。
                        if source {
                            run.background_color = Some(theme.inline_code_bg.into());
                        } else if !in_code {
                            inline_code_source = Some(style.range.clone());
                            if header.is_none() {
                                run_scale.scale = metrics::INLINE_CODE_SCALE;
                            }
                        }
                    }
                    MarkdownStyle::Link => {
                        if !task_done_content {
                            run.color = theme.accent.into();
                        }
                        // 源码模式里 URL 紧跟正文，下划线会让整行显得杂乱，只保留蓝色。
                        if !source {
                            run.underline = Some(UnderlineStyle {
                                color: None,
                                thickness: px(1.),
                                wavy: false,
                            });
                        }
                    }
                    MarkdownStyle::Strike => {
                        // 对齐 Typora：删除线仅绘制横线，保留正文原本前景色。
                        run.strikethrough = Some(StrikethroughStyle {
                            color: None,
                            thickness: px(1.),
                        })
                    }
                    MarkdownStyle::Quote | MarkdownStyle::Rule if !task_done_content => {
                        run.color = theme.text_2.into();
                    }
                    // 列表符号改由固定宽度的标记槽绘制：标记本身是可隐藏 token，
                    // 隐藏时整段跳过，揭示时显示原文，这里不再替换成 `•`。
                    MarkdownStyle::Bullet => {}
                    MarkdownStyle::FrontMatter => {
                        run.font.family = theme.mono().into();
                        run.color = theme.metadata_text.into();
                    }
                    MarkdownStyle::Highlight => {
                        if !explicit_bg {
                            run.background_color = Some(theme.mark_bg.into());
                        }
                        if !explicit_color && !task_done_content {
                            run.color = theme.mark_fg.into();
                        }
                    }
                    MarkdownStyle::Footnote => {
                        if !source && !task_done_content {
                            run.color = theme.accent.into();
                        }
                    }
                    MarkdownStyle::Superscript => {
                        if !source && !in_code {
                            run_scale = RunScale {
                                scale: metrics::SUP_SUB_SCALE,
                                y_shift: -0.35,
                            };
                        }
                    }
                    MarkdownStyle::Subscript => {
                        if !source && !in_code {
                            run_scale = RunScale {
                                scale: metrics::SUP_SUB_SCALE,
                                y_shift: 0.22,
                            };
                        }
                    }
                    MarkdownStyle::Quote | MarkdownStyle::Rule | MarkdownStyle::Task(_) => {}
                    MarkdownStyle::Heading(_) => {}
                }
            }
            let in_link_marker = link_marks
                .iter()
                .any(|mark| mark.token.contains(&range.start));
            if !source
                && (in_link_marker
                    || marks
                        .iter()
                        .any(|m| !m.block && m.token.contains(&range.start)))
            {
                run.strikethrough = None;
                // 编辑态显示 `](url)` 时只弱化 URL，链接文字仍是蓝字；斜体定界符保持正体。
                run.color = theme.text_3.into();
                run.font.style = FontStyle::Normal;
                run.underline = None;
                run.background_color = None;
                run_scale = RunScale::NORMAL;
            }
            if let Some(underline) = &mut run.underline
                && underline.color.is_none()
            {
                underline.color = Some(run.color);
            }
            // 源码模式的分层着色：定界符、围栏与链接 URL 都是标记，统一弱化到次级文字色，
            // 这样「语法」与「内容」在纯文本视图里一眼可分。
            if source && (fence_line || marks.iter().any(|mark| mark.token.contains(&range.start)))
            {
                run.color = theme.text_3.into();
                run.font.style = FontStyle::Normal;
                run.underline = None;
                run.strikethrough = None;
            }
            if task_hide.is_some_and(|hide| hide.contains(&range.start)) {
                display_text = "";
            }
            if task_done_content && !display_text.is_empty() {
                run.strikethrough = Some(StrikethroughStyle {
                    color: Some(theme.text_3.into()),
                    thickness: px(1.),
                });
            }
            if in_code
                && let Some(token) = code_tokens.iter().find(|token| {
                    start + token.range.start <= range.start && range.end <= start + token.range.end
                })
            {
                match token.kind {
                    TokenKind::Keyword => run.color = theme.accent.into(),
                    TokenKind::String => run.color = theme.syn_string.into(),
                    TokenKind::Comment => {
                        run.color = theme.text_3.into();
                        run.font.style = FontStyle::Italic;
                    }
                    TokenKind::Number => run.color = theme.syn_number.into(),
                    TokenKind::Type => run.color = theme.syn_type.into(),
                    TokenKind::Function => run.color = theme.syn_function.into(),
                    TokenKind::Property => run.color = theme.syn_property.into(),
                    TokenKind::Punctuation => run.color = theme.syn_punct.into(),
                    TokenKind::Attribute => run.color = theme.syn_attribute.into(),
                    TokenKind::Addition => run.color = theme.syn_added.into(),
                    TokenKind::Deletion => run.color = theme.syn_removed.into(),
                    TokenKind::Tag => run.color = theme.syn_tag.into(),
                }
            }
            if let Some(hit) = hits.iter().find(|hit| hit.contains(&range.start)) {
                let color = if current == Some(hit) {
                    theme.find_current
                } else {
                    theme.find
                };
                run.background_color = Some(color.into());
            }
            if marked.is_some_and(|marked| marked.contains(&range.start)) {
                run.underline = Some(UnderlineStyle {
                    color: None,
                    thickness: px(1.),
                    wavy: false,
                });
            }
            run.len = display_text.len();
            let d_start = display.len();
            let d_end = d_start + run.len;
            // 行内代码胶囊：相邻分段合并成一段显示区间，间距由胶囊内边距提供，
            // 不再往显示文本里插空格（那会污染显示与源文的映射）。
            if run.len > 0
                && let Some(src) = inline_code_source
            {
                if last_code_source.as_ref() == Some(&src)
                    && let Some(last) = result.code_spans.last_mut()
                {
                    last.end = d_end;
                } else {
                    result.code_spans.push(d_start..d_end);
                }
                last_code_source = Some(src);
            } else if run.len > 0 {
                last_code_source = None;
            }
            if !source
                && d_start < d_end
                && styles
                    .iter()
                    .any(|s| s.style == MarkdownStyle::Keyboard && s.range.contains(&range.start))
                && !marks.iter().any(|m| m.token.contains(&range.start))
            {
                if let Some(last) = result.key_spans.last_mut()
                    && last.end == d_start
                {
                    last.end = d_end;
                } else {
                    result.key_spans.push(d_start..d_end);
                }
            }
            result.ranges.push((range, d_start..d_end));
            display.push_str(display_text);
            result.runs.push(run);
            result.run_scales.push(run_scale);
        }
        result.display = display.into();
        result
    }

    fn has_scaled_runs(&self) -> bool {
        self.run_scales.iter().any(|s| *s != RunScale::NORMAL)
    }

    /// 为表格单元格应用基础前景色、表头字重、行内代码底色以及文档选区高亮。
    pub(crate) fn apply_cell_styling(
        &mut self,
        base_color: Rgba,
        is_header: bool,
        doc_sel: Option<&Range<usize>>,
        theme: &Theme,
    ) {
        let default_text: Hsla = theme.text.into();
        let muted_text: Hsla = theme.text_2.into();
        let sel_display = doc_sel
            .filter(|sel| {
                !sel.is_empty() && sel.end > self.source_start && sel.start < self.source_end
            })
            .and_then(|sel| {
                let d_start = if sel.start <= self.source_start {
                    0
                } else {
                    self.display_index(sel.start)
                };
                let d_end = if sel.end >= self.source_end {
                    self.display.len()
                } else {
                    self.display_index(sel.end)
                };
                (d_start < d_end).then_some(d_start..d_end)
            });

        let mut styled_runs = Vec::with_capacity(self.runs.len());
        let mut offset = 0;
        for mut run in std::mem::take(&mut self.runs) {
            let r_start = offset;
            let r_end = offset + run.len;
            offset = r_end;
            if run.len == 0 {
                continue;
            }
            if run.color == default_text && base_color != theme.text {
                run.color = base_color.into();
            }
            if is_header && run.font.weight == FontWeight::NORMAL {
                run.font.weight = FontWeight::SEMIBOLD;
            }

            let mut pts = vec![r_start, r_end];
            if let Some(sel) = &sel_display {
                if r_start < sel.start && sel.start < r_end {
                    pts.push(sel.start);
                }
                if r_start < sel.end && sel.end < r_end {
                    pts.push(sel.end);
                }
            }
            for code in &self.code_spans {
                if r_start < code.start && code.start < r_end {
                    pts.push(code.start);
                }
                if r_start < code.end && code.end < r_end {
                    pts.push(code.end);
                }
            }
            pts.sort_unstable();
            pts.dedup();

            for pair in pts.windows(2) {
                let p0 = pair[0];
                let p1 = pair[1];
                let mut sub = run.clone();
                sub.len = p1 - p0;
                let is_code = self
                    .code_spans
                    .iter()
                    .any(|code| code.start <= p0 && p1 <= code.end);
                let is_sel = sel_display
                    .as_ref()
                    .is_some_and(|sel| sel.start <= p0 && p1 <= sel.end);
                match (is_code, is_sel) {
                    (true, false) => {
                        sub.background_color = Some(theme.inline_code_bg.into());
                    }
                    (true, true) => {
                        sub.background_color =
                            Some(mix(theme.inline_code_bg, theme.sel, 0.55).into());
                    }
                    (false, true) => {
                        sub.background_color = Some(theme.sel.into());
                        if sub.color == muted_text {
                            sub.color = default_text;
                        }
                    }
                    (false, false) => {}
                }
                styled_runs.push(sub);
            }
        }
        self.runs = styled_runs;
    }

    pub(crate) fn display_index(&self, source: usize) -> usize {
        for (range, display) in &self.ranges {
            if source <= range.start {
                return display.start;
            }
            if source <= range.end {
                if range.len() == display.len()
                    && self
                        .display
                        .is_char_boundary(display.start + source - range.start)
                {
                    return display.start + source - range.start;
                }
                return if source == range.end {
                    display.end
                } else {
                    display.start
                };
            }
        }
        self.display.len()
    }

    fn source_index(&self, display: usize) -> usize {
        for (range, visible) in &self.ranges {
            if display < visible.end {
                return if range.len() == visible.len() && self.display.is_char_boundary(display) {
                    range.start + display.saturating_sub(visible.start)
                } else {
                    range.start
                };
            }
        }
        self.source_end
    }
}

/// 行尾空白在换行点对外悬挂（对齐浏览器 `white-space: pre-wrap` 的处理）：它不进入显示文本，
/// 也就不参与整形宽度。否则行尾空格会把可见内容挤出列宽，而换行断点只落在非空白汉字上，
/// `# 吴鸿荣` 这类标题在窄窗口下会被折成「吴鸿」/「荣」两行。
fn hanging_tail(raw: &str) -> &str {
    raw.trim_end_matches([' ', '\t'])
}

/// 一、二级标题在末尾显示行下绘制 1px 底边线（对齐 Typora GitHub 主题）；跳过 Setext 的 `===` 标记行。
fn should_draw_heading_underline(
    heading: Option<u8>,
    last_row_of_line: bool,
    setext_line: bool,
) -> bool {
    matches!(heading, Some(1 | 2)) && last_row_of_line && !setext_line
}

/// 行排版缓存键：任一维度变化都会重新 shaping。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShapeKey {
    revision: u64,
    generation: u64,
    /// 正文列宽（按位比较，避免浮点比较）。
    width: u32,
    anchor: usize,
    head: usize,
    source: bool,
    hits: usize,
    hit: Option<usize>,
    editor_focused: bool,
    composing: bool,
    dark: bool,
}

#[derive(Clone)]
struct RichChunk {
    display_range: Range<usize>,
    x_start: Pixels,
    x_end: Pixels,
    y_offset: Pixels,
    shaped: ShapedLine,
}

#[derive(Clone)]
struct RichSubline {
    display_range: Range<usize>,
    chunks: Vec<RichChunk>,
}

#[derive(Clone)]
enum RowLayout {
    Wrapped(Vec<WrappedLine>),
    Rich(Vec<RichSubline>),
}

impl RowLayout {
    fn height(&self, line_height: Pixels) -> Pixels {
        match self {
            Self::Wrapped(lines) => {
                if lines.is_empty() {
                    line_height
                } else {
                    lines
                        .iter()
                        .fold(px(0.), |sum, line| sum + line.size(line_height).height)
                }
            }
            Self::Rich(sublines) => line_height * sublines.len().max(1) as f32,
        }
    }
}

fn extract_bg_spans(projection: &mut Projection) -> Vec<(Range<usize>, Hsla)> {
    let mut bg_spans = Vec::new();
    let mut d_pos = 0;
    for run in &mut projection.runs {
        let d_end = d_pos + run.len;
        if let Some(bg) = run.background_color.take()
            && !projection
                .code_spans
                .iter()
                .any(|c| c.start <= d_pos && d_end <= c.end)
            && !projection
                .key_spans
                .iter()
                .any(|k| k.start <= d_pos && d_end <= k.end)
        {
            bg_spans.push((d_pos..d_end, bg));
        }
        d_pos = d_end;
    }
    bg_spans
}

fn slice_runs(run_offsets: &[(Range<usize>, &TextRun)], from: usize, to: usize) -> Vec<TextRun> {
    let mut out = Vec::new();
    for (range, run) in run_offsets {
        if range.end <= from || range.start >= to {
            continue;
        }
        let s = range.start.max(from);
        let e = range.end.min(to);
        if s < e {
            let mut sub = (*run).clone();
            sub.len = e - s;
            out.push(sub);
        }
    }
    out
}

fn shape_rich_row(projection: &Projection, text_width: Pixels, window: &Window) -> Vec<RichSubline> {
    let display = projection.display.as_ref();
    if display.is_empty() {
        return Vec::new();
    }
    let mut run_offsets = Vec::with_capacity(projection.runs.len());
    let mut pos = 0;
    for run in &projection.runs {
        let end = pos + run.len;
        if run.len > 0 {
            run_offsets.push((pos..end, run));
        }
        pos = end;
    }
    let ref_font = projection
        .runs
        .first()
        .map(|r| r.font.clone())
        .unwrap_or_else(|| font(crate::theme::UI_FONT));
    let ref_run = [TextRun {
        len: 2,
        font: ref_font,
        color: black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    }];
    let ref_line = window
        .text_system()
        .shape_line("Ag".into(), projection.font_size, &ref_run, None);
    let norm_baseline = (projection.line_height - ref_line.ascent - ref_line.descent) / 2. + ref_line.ascent;

    // 合并具有相同缩放与垂直偏移的相邻 run，以减少整形调用与切分边界。
    let mut groups: Vec<(Range<usize>, RunScale)> = Vec::new();
    let mut g_pos = 0;
    for (run, &scale) in projection.runs.iter().zip(&projection.run_scales) {
        let g_end = g_pos + run.len;
        if run.len > 0 {
            if let Some(last) = groups.last_mut()
                && last.1 == scale
                && last.0.end == g_pos
            {
                last.0.end = g_end;
            } else {
                groups.push((g_pos..g_end, scale));
            }
        }
        g_pos = g_end;
    }

    let mut sublines = Vec::new();
    let mut cur_chunks: Vec<RichChunk> = Vec::new();
    let mut cur_x = px(0.);

    let flush_subline = |sublines: &mut Vec<RichSubline>, chunks: &mut Vec<RichChunk>| {
        if let (Some(first), Some(last)) = (chunks.first(), chunks.last()) {
            let range = first.display_range.start..last.display_range.end;
            sublines.push(RichSubline {
                display_range: range,
                chunks: std::mem::take(chunks),
            });
        }
    };

    for (group_range, rs) in groups {
        let chunk_font_size = projection.font_size * rs.scale;
        let mut rem_start = group_range.start;
        let group_end = group_range.end;
        while rem_start < group_end {
            let rem_runs = slice_runs(&run_offsets, rem_start, group_end);
            let slice = &display[rem_start..group_end];
            let shaped = window.text_system().shape_line(
                SharedString::from(slice.to_owned()),
                chunk_font_size,
                &rem_runs,
                None,
            );
            let chunk_baseline =
                (projection.line_height - shaped.ascent - shaped.descent) / 2. + shaped.ascent;
            let y_offset = norm_baseline - chunk_baseline + projection.font_size * rs.y_shift;
            if cur_x + shaped.width <= text_width {
                let x_end = cur_x + shaped.width;
                cur_chunks.push(RichChunk {
                    display_range: rem_start..group_end,
                    x_start: cur_x,
                    x_end,
                    y_offset,
                    shaped,
                });
                cur_x = x_end;
                break;
            }
            let avail = (text_width - cur_x).max(px(0.));
            let mut best_fit = 0;
            let mut word_fit = 0;
            let mut prev_space = false;
            for (idx, ch) in slice.char_indices() {
                let next_idx = idx + ch.len_utf8();
                if shaped.x_for_index(next_idx) > avail {
                    break;
                }
                best_fit = next_idx;
                if ch.is_whitespace() {
                    word_fit = next_idx;
                    prev_space = true;
                } else if prev_space {
                    word_fit = idx;
                    prev_space = false;
                }
            }
            let mut split = if word_fit > 0 { word_fit } else { best_fit };
            if split == 0 && !cur_chunks.is_empty() {
                flush_subline(&mut sublines, &mut cur_chunks);
                cur_x = px(0.);
                continue;
            }
            if split == 0 {
                split = slice.chars().next().map_or(0, char::len_utf8);
            }
            let piece_end = rem_start + split;
            let piece_runs = slice_runs(&run_offsets, rem_start, piece_end);
            let piece_shaped = window.text_system().shape_line(
                SharedString::from(display[rem_start..piece_end].to_owned()),
                chunk_font_size,
                &piece_runs,
                None,
            );
            let piece_baseline = (projection.line_height - piece_shaped.ascent - piece_shaped.descent)
                / 2.
                + piece_shaped.ascent;
            let piece_y = norm_baseline - piece_baseline + projection.font_size * rs.y_shift;
            let x_end = cur_x + piece_shaped.width;
            cur_chunks.push(RichChunk {
                display_range: rem_start..piece_end,
                x_start: cur_x,
                x_end,
                y_offset: piece_y,
                shaped: piece_shaped,
            });
            flush_subline(&mut sublines, &mut cur_chunks);
            cur_x = px(0.);
            rem_start = piece_end;
        }
    }
    flush_subline(&mut sublines, &mut cur_chunks);
    sublines
}

/// 单行的 shaping 结果与投影，按行缓存。
struct ShapeEntry {
    key: ShapeKey,
    layout: RowLayout,
    projection: Projection,
    bg_spans: Vec<(Range<usize>, Hsla)>,
}

/// 整块代码高亮缓存条目。
struct CachedHighlight {
    revision: u64,
    lines: Rc<Vec<Vec<HighlightToken>>>,
}

struct Geometry {
    bounds: Bounds<Pixels>,
    layout: RowLayout,
    projection: Projection,
    line_height: Pixels,
    selection: Rgba,
    bg_spans: Vec<(Range<usize>, Hsla)>,
}

impl Geometry {
    fn rich_x_in_subline(sub: &RichSubline, display_pos: usize) -> Pixels {
        for chunk in &sub.chunks {
            if display_pos <= chunk.display_range.start {
                return chunk.x_start;
            }
            if display_pos <= chunk.display_range.end {
                let local = display_pos - chunk.display_range.start;
                return chunk.x_start + chunk.shaped.x_for_index(local);
            }
        }
        sub.chunks.last().map_or(px(0.), |c| c.x_end)
    }

    fn for_each_display_span(&self, span: &Range<usize>, mut f: impl FnMut(Bounds<Pixels>)) {
        match &self.layout {
            RowLayout::Wrapped(lines) => {
                if lines.is_empty() {
                    return;
                }
                let mut line_display_start = 0;
                let mut y = self.bounds.top();
                for line in lines {
                    let unwrapped = &line.unwrapped_layout;
                    let line_len = line.len();
                    let line_display_end = line_display_start + line_len;
                    let wraps = line.wrap_boundaries();
                    let subline_count = wraps.len() + 1;

                    if span.end > line_display_start && span.start < line_display_end {
                        let local_start = span.start.saturating_sub(line_display_start);
                        let local_end = (span.end - line_display_start).min(line_len);
                        for sub_ix in 0..subline_count {
                            let (sub_start_ix, sub_start_x) = if sub_ix == 0 {
                                (0, px(0.))
                            } else {
                                let b = wraps[sub_ix - 1];
                                let g = &unwrapped.runs[b.run_ix].glyphs[b.glyph_ix];
                                (g.index, g.position.x)
                            };
                            let (sub_end_ix, sub_end_x) = if sub_ix < wraps.len() {
                                let b = wraps[sub_ix];
                                let g = &unwrapped.runs[b.run_ix].glyphs[b.glyph_ix];
                                (g.index, g.position.x)
                            } else {
                                (unwrapped.len, unwrapped.width)
                            };
                            let seg_start = local_start.max(sub_start_ix);
                            let seg_end = local_end.min(sub_end_ix);
                            if seg_start >= seg_end {
                                continue;
                            }
                            let sub_y = y + self.line_height * sub_ix as f32;
                            let x0 = self.bounds.left()
                                + (unwrapped.x_for_index(seg_start) - sub_start_x);
                            let x1 = self.bounds.left()
                                + if seg_end == sub_end_ix {
                                    sub_end_x - sub_start_x
                                } else {
                                    unwrapped.x_for_index(seg_end) - sub_start_x
                                };
                            f(Bounds::new(
                                point(x0, sub_y),
                                size((x1 - x0).max(px(0.)), self.line_height),
                            ));
                        }
                    }

                    y += line.size(self.line_height).height;
                    line_display_start = line_display_end;
                }
            }
            RowLayout::Rich(sublines) => {
                for (sub_ix, sub) in sublines.iter().enumerate() {
                    if span.end <= sub.display_range.start || span.start >= sub.display_range.end {
                        continue;
                    }
                    let seg_start = span.start.max(sub.display_range.start);
                    let seg_end = span.end.min(sub.display_range.end);
                    if seg_start >= seg_end {
                        continue;
                    }
                    let sub_y = self.bounds.top() + self.line_height * sub_ix as f32;
                    let x0 = self.bounds.left() + Self::rich_x_in_subline(sub, seg_start);
                    let x1 = self.bounds.left() + Self::rich_x_in_subline(sub, seg_end);
                    f(Bounds::new(
                        point(x0, sub_y),
                        size((x1 - x0).max(px(0.)), self.line_height),
                    ));
                }
            }
        }
    }

    fn paint_code_pills(&self, theme: &Theme, window: &mut Window) {
        if self.projection.code_spans.is_empty() && self.projection.key_spans.is_empty() {
            return;
        }
        let v_pad = (self.line_height * 0.12).clamp(px(2.5), px(4.));
        let h_pad = px(metrics::INLINE_CODE_PAD_X);
        let radius = Corners::all(px(3.));

        for span in &self.projection.code_spans {
            self.for_each_display_span(span, |rect| {
                let pill = Bounds::new(
                    point(rect.left() - h_pad, rect.top() + v_pad),
                    size(
                        (rect.size.width + h_pad * 2.).max(px(6.)),
                        (self.line_height - v_pad * 2.).max(px(4.)),
                    ),
                );
                window.paint_quad(quad(
                    pill,
                    radius,
                    theme.inline_code_bg,
                    Edges::all(px(1.)),
                    fade(theme.inline_code_border, 0.5),
                    BorderStyle::default(),
                ));
            });
        }
        for span in &self.projection.key_spans {
            self.for_each_display_span(span, |rect| {
                let kbd_pad_x = px(4.5);
                let kbd_v_pad = (self.line_height * 0.14).clamp(px(3.), px(4.5));
                let pill = Bounds::new(
                    point(rect.left() - kbd_pad_x, rect.top() + kbd_v_pad),
                    size(
                        (rect.size.width + kbd_pad_x * 2.).max(px(8.)),
                        (self.line_height - kbd_v_pad * 2.).max(px(4.)),
                    ),
                );
                window.paint_quad(quad(
                    pill,
                    radius,
                    theme.kbd_bg,
                    Edges {
                        bottom: px(2.5),
                        ..Edges::all(px(1.))
                    },
                    theme.kbd_border,
                    BorderStyle::default(),
                ));
            });
        }
    }

    fn paint_bg_spans(&self, window: &mut Window) {
        if self.bg_spans.is_empty() {
            return;
        }
        let v_pad = (self.line_height * 0.1).clamp(px(2.), px(3.));
        for (span, color) in &self.bg_spans {
            self.for_each_display_span(span, |rect| {
                window.paint_quad(fill(
                    Bounds::new(
                        point(rect.left(), rect.top() + v_pad),
                        size(rect.size.width.max(px(1.)), (self.line_height - v_pad * 2.).max(px(4.))),
                    ),
                    *color,
                ));
            });
        }
    }

    /// 定位显示偏移所在的折行：行下标、行内偏移与该行顶端的绝对 y。
    fn wrapped_line_at(lines: &[WrappedLine], bounds_top: Pixels, line_height: Pixels, display: usize) -> Option<(usize, usize, Pixels)> {
        let mut start = 0;
        let mut y = bounds_top;
        let last = lines.len().checked_sub(1)?;
        for (index, line) in lines.iter().enumerate() {
            let len = line.len();
            if display < start + len || index == last {
                return Some((index, display.clamp(start, start + len) - start, y));
            }
            y += line.size(line_height).height;
            start += len;
        }
        None
    }

    fn position(&self, source: usize) -> Option<Point<Pixels>> {
        // 空行及只含隐藏标记的行没有字形，插入点在正文起点。
        if self.projection.display.is_empty() {
            return Some(self.bounds.origin);
        }
        let display = self.projection.display_index(source);
        match &self.layout {
            RowLayout::Wrapped(lines) => {
                let (index, within, top) =
                    Self::wrapped_line_at(lines, self.bounds.top(), self.line_height, display)?;
                let caret = lines
                    .get(index)?
                    .position_for_index(within, self.line_height)?;
                // `position_for_index` 的 y 是折行顶端相对整段的高度偏移（首折行为 0），
                // 加上行顶才能让光标与选区落在正确的折行上。
                Some(point(caret.x + self.bounds.left(), top + caret.y))
            }
            RowLayout::Rich(sublines) => {
                let last = sublines.len().checked_sub(1)?;
                for (sub_ix, sub) in sublines.iter().enumerate() {
                    if display < sub.display_range.end || sub_ix == last {
                        let x = Self::rich_x_in_subline(sub, display);
                        let y = self.bounds.top() + self.line_height * sub_ix as f32;
                        return Some(point(self.bounds.left() + x, y));
                    }
                }
                None
            }
        }
    }

    fn byte_at(&self, position: Point<Pixels>) -> usize {
        let local = position - self.bounds.origin;
        // 命中行可能是“最近行”，纵向略超出当前行，这里夹到行内再求索引。
        let max_y = (self.bounds.size.height - px(1.)).max(px(0.));
        let local = point(local.x, local.y.clamp(px(0.), max_y));
        match &self.layout {
            RowLayout::Wrapped(lines) => {
                let mut start = 0;
                let mut y = px(0.);
                let last = match lines.len().checked_sub(1) {
                    Some(last) => last,
                    None => return self.projection.source_end,
                };
                for (index, line) in lines.iter().enumerate() {
                    let height = line.size(self.line_height).height;
                    if local.y < y + height || index == last {
                        let within = line
                            .closest_index_for_position(point(local.x, local.y - y), self.line_height)
                            .unwrap_or_else(|index| index);
                        return self.projection.source_index(start + within);
                    }
                    y += height;
                    start += line.len();
                }
                self.projection.source_end
            }
            RowLayout::Rich(sublines) => {
                if sublines.is_empty() {
                    return self.projection.source_end;
                }
                let lh = f32::from(self.line_height).max(1.);
                let sub_ix = ((f32::from(local.y) / lh).floor() as usize)
                    .min(sublines.len().saturating_sub(1));
                let sub = &sublines[sub_ix];
                let Some(last_chunk) = sub.chunks.last() else {
                    return self.projection.source_end;
                };
                let target_chunk = sub
                    .chunks
                    .iter()
                    .find(|c| local.x <= c.x_end)
                    .unwrap_or(last_chunk);
                let within = target_chunk
                    .shaped
                    .closest_index_for_x((local.x - target_chunk.x_start).max(px(0.)));
                self.projection
                    .source_index(target_chunk.display_range.start + within)
            }
        }
    }

    fn paint_selection(&self, selection: Selection, window: &mut Window) {
        let range = selection.range();
        if range.is_empty()
            || range.end <= self.projection.source_start
            || range.start > self.projection.source_end
        {
            return;
        }
        let (Some(start), Some(end)) = (self.position(range.start), self.position(range.end))
        else {
            return;
        };
        let mut y = start.y;
        while y <= end.y {
            let x = if y == start.y {
                start.x
            } else {
                self.bounds.left()
            };
            let right = if y == end.y {
                end.x
            } else {
                self.bounds.right()
            };
            window.paint_quad(fill(
                Bounds::new(point(x, y), size((right - x).max(px(1.)), self.line_height)),
                self.selection,
            ));
            y += self.line_height;
        }
    }
}

fn hit(layouts: &BTreeMap<usize, Geometry>, point: Point<Pixels>, nearest: bool) -> Option<usize> {
    if let Some(row) = layouts.values().find(|g| g.bounds.contains(&point)) {
        return Some(row.byte_at(point));
    }
    if let Some(row) = layouts
        .values()
        .find(|row| row.bounds.top() <= point.y && point.y < row.bounds.bottom())
    {
        return Some(row.byte_at(point));
    }
    if !nearest {
        return None;
    }
    let first = layouts.values().next()?;
    let last = layouts.values().next_back()?;
    if point.y >= last.bounds.bottom() {
        // 文档末尾下方的留白：落到最后一行行尾。
        return Some(last.projection.source_end);
    }
    if point.y < first.bounds.top() {
        return Some(first.projection.source_start);
    }
    // 行与行之间的空隙（标题上下内边距等）：取垂直距离最近的一行再按 x 定位。
    let row = layouts.values().min_by_key(|row| {
        if point.y < row.bounds.top() {
            row.bounds.top() - point.y
        } else {
            point.y - row.bounds.bottom()
        }
    })?;
    Some(row.byte_at(point))
}

impl EntityInputHandler for Workspace {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let (doc, _) = self.editor.view();
        let range = doc.from_utf16(range.start)..doc.from_utf16(range.end);
        *actual = Some(doc.to_utf16(range.start)..doc.to_utf16(range.end));
        Some(doc.slice(range))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let (doc, selection) = self.editor.view();
        let range = selection.range();
        Some(UTF16Selection {
            range: doc.to_utf16(range.start)..doc.to_utf16(range.end),
            reversed: selection.head < selection.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let ime = self.editor.composition.as_ref()?;
        Some(ime.view.to_utf16(ime.marked.start)..ime.view.to_utf16(ime.marked.end))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.clear_composition(cx);
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if range.is_none() && text.is_empty() && self.editor.composition.is_some() {
            self.clear_composition(cx);
            return;
        }
        if range.is_none() && self.editor.composition.is_none() {
            self.insert(text, cx);
            return;
        }
        let original = self
            .editor
            .composition
            .as_ref()
            .map(|ime| ime.original.clone());
        let range = original
            .or_else(|| {
                range.map(|range| {
                    self.editor.doc.from_utf16(range.start)..self.editor.doc.from_utf16(range.end)
                })
            })
            .unwrap_or_else(|| self.editor.selection.range());
        self.clear_composition(cx);
        self.replace(range, text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if text.is_empty() {
            self.clear_composition(cx);
            return;
        }
        let original = self
            .editor
            .composition
            .as_ref()
            .map(|ime| ime.original.clone())
            .or_else(|| {
                range.map(|range| {
                    self.editor.doc.from_utf16(range.start)..self.editor.doc.from_utf16(range.end)
                })
            })
            .unwrap_or_else(|| self.editor.selection.range());
        // 拼音预编辑只修改 Rope 的临时副本，确认后才产生撤销记录。
        let start = original.start;
        let view = self.editor.doc.overlay(original.clone(), text);
        let selection = selected.map_or(Selection::caret(start + text.len()), |selected| {
            let base = view.to_utf16(start);
            let end = start + text.len();
            Selection {
                anchor: view.from_utf16(base + selected.start).min(end),
                head: view.from_utf16(base + selected.end).min(end),
            }
        });
        // 组合期间沿用整篇解析：只把被替换的源文区间按 overlay 长度平移，
        // 除正在组合的词以外，其余元素的样式、标记与块结构保持不变。
        let syntax = match self
            .editor
            .composition
            .as_ref()
            .and_then(|ime| ime.syntax.clone())
        {
            Some(mut previous) => {
                let marked = self
                    .editor
                    .composition
                    .as_ref()
                    .map_or(0, |ime| ime.marked.len());
                previous.shift_for_composition(start, marked, text.len());
                Some(previous)
            }
            None => {
                let mut fresh = self.editor.analysis().cloned().unwrap_or_default();
                fresh.shift_for_composition(original.start, original.len(), text.len());
                Some(fresh)
            }
        };
        let scroll = self.editor.list.logical_scroll_top();
        let rows = Rows::new(&view);
        let mut block_tree = self.editor.block_tree.clone();
        let first = self.editor.doc.line_at(original.start);
        let last = self.editor.doc.line_at(original.end);
        block_tree.shift_edit(
            original.clone(),
            text.len(),
            first,
            last,
            view.line_at(original.start + text.len()) - first,
        );
        self.editor.composition = Some(Composition {
            block_tree,
            original,
            view,
            rows,
            marked: start..start + text.len(),
            selection,
            syntax,
        });
        self.editor.reset_items();
        self.editor.list.scroll_to(scroll);
        self.editor.reveal(selection.head);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (doc, _) = self.editor.view();
        let start = doc.from_utf16(range.start);
        let layouts = self.editor.layouts.borrow();
        let row = layouts.range(..=start).next_back()?.1;
        Some(Bounds::new(
            row.position(start)?,
            size(px(1.), row.line_height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let index = hit(&self.editor.layouts.borrow(), point, false)?;
        Some(self.editor.view().0.to_utf16(index))
    }
}

#[cfg(test)]
mod tests {
    // 注意：不能 `use super::*`。editor 模块顶部 `use gpui::*` 引入了 gpui 的
    // `test` 属性宏，glob 到本模块会让 `#[test]` 自我展开直到触及递归上限。
    use std::ops::Range;

    use gpui::{Hsla, point, px};

    use super::{
        Projection, RenderMode, TextDrag, drag_frozen, frozen_at_press, hanging_tail,
        inline_owner_revealed, last_char_start, revealed_inline_at,
    };
    use crate::theme;
    use crate::theme::metrics;
    use pumice_core::{Document, Markdown, Selection};

    #[test]
    fn marker_reflow_does_not_start_a_text_drag() {
        use super::TextDrag;
        use gpui::point;
        let origin = point(px(20.), px(40.));
        let mut drag = TextDrag::Pressed(origin);
        assert!(!drag.should_extend(origin));
        assert!(!drag.should_extend(point(px(21.), px(41.))));
        assert!(drag.should_extend(point(px(24.), px(40.))));
        // 真正的拖选即使回到起点，也应继续更新选区。
        assert!(drag.should_extend(origin));
        assert!(!TextDrag::Idle.should_extend(origin));
    }

    /// 大纲、目录与锚点跳转依赖 `scroll_to` 的顶部对齐：即使目标块尚未测量
    /// （求和树里高度为 0）也必须能定位，而 `scroll_to_reveal_item` 在这种情况下
    /// 会算出无效目标并静默丢弃滚动请求。
    #[test]
    fn top_aligned_scroll_reaches_unmeasured_blocks() {
        use super::{reveal_scroll, top_aligned};
        use gpui::{ListAlignment, ListState};

        let list = ListState::new(8, ListAlignment::Top, px(160.));
        list.scroll_to(top_aligned(2));
        let scroll = list.logical_scroll_top();
        assert_eq!(scroll.item_ix, 2);
        assert_eq!(scroll.offset_in_item, px(0.));

        // 未测量块上 reveal 不会移动滚动位置，因此不能作为跳转手段。
        list.scroll_to_reveal_item(6);
        assert_eq!(list.logical_scroll_top().item_ix, 2);
        // 兜底分支把它改判为顶部对齐。
        assert_eq!(reveal_scroll(&list, 6).map(|top| top.item_ix), Some(6));

        list.scroll_to(top_aligned(6));
        let scroll = list.logical_scroll_top();
        assert_eq!(scroll.item_ix, 6);
        assert_eq!(scroll.offset_in_item, px(0.));
    }

    fn project_with(
        text: &str,
        mode: RenderMode,
        revealed: &[Range<usize>],
        options: pumice_core::MarkdownOptions,
    ) -> Projection {
        let theme = theme::light();
        let parsed = Markdown::parse_with(text, options);
        Projection::new(
            text,
            0,
            Some(&parsed),
            revealed,
            None,
            mode,
            false,
            &[],
            None,
            None,
            &theme,
            &[],
            None,
        )
    }

    fn project(text: &str, mode: RenderMode, revealed: &[Range<usize>]) -> Projection {
        project_with(text, mode, revealed, pumice_core::MarkdownOptions::default())
    }

    #[test]
    fn live_mode_hides_markers_and_source_mode_keeps_them_dimmed() {
        let theme = theme::light();
        let dim: Hsla = theme.text_3.into();
        let body: Hsla = theme.text.into();
        let text = "# 标题";

        let live = project(text, RenderMode::Live, &[]);
        assert_eq!(live.display.as_ref(), "标题");
        assert!(live.runs.iter().all(|run| run.color != dim));

        let source = project(text, RenderMode::Source, &[]);
        assert_eq!(source.display.as_ref(), "# 标题");
        // `# ` 单独成一段（定界符连同其后的空格），用次级文字色；标题正文仍按标题字号加粗。
        assert_eq!(source.runs[0].len, 2);
        assert_eq!(source.runs[0].color, dim);
        assert!(source.font_size > px(metrics::BODY_SIZE));
        assert_eq!(source.runs[1].font.weight, theme.heading_weight(1));
        assert_eq!(source.runs[1].color, body);
    }

    #[test]
    fn heading_focus_preserves_inline_preview() {
        for level in 1..=6 {
            let hashes = "#".repeat(level);
            let text = format!("{hashes} 安装**步骤** {hashes}");
            let md = Markdown::parse(&text);
            let prefix = md.heading_prefix_range(0, &text).unwrap();
            let live = project(&text, RenderMode::Live, &[prefix]);
            assert_eq!(live.display.as_ref(), format!("{hashes} 安装步骤"));
            let preview = project(&text, RenderMode::Live, &[]);
            assert_eq!(preview.display.as_ref(), "安装步骤");
            assert_eq!(live.line_height, preview.line_height);
        }
    }

    #[test]
    fn hanging_tail_drops_only_line_end_blanks() {
        // 行首缩进与行内空格属于内容，只有行尾空格与制表符悬挂。
        assert_eq!(hanging_tail("  - 缩进保留"), "  - 缩进保留");
        assert_eq!(hanging_tail("22岁  1367@qq.com"), "22岁  1367@qq.com");
        assert_eq!(hanging_tail("标题 \t \t "), "标题");
        assert_eq!(hanging_tail(""), "");
        assert_eq!(hanging_tail("   \t"), "");
    }

    #[test]
    fn trailing_blanks_cannot_wrap_a_heading_mid_title() {
        // 复现 `简历.md` 首行：`# 吴鸿荣` 后跟 68 个行尾空格。空白若参与整形宽度，
        // 列宽一窄断点就落在最后一个汉字之前，标题被折成「吴鸿」/「荣」。
        let text = format!("# 吴鸿荣{}", " ".repeat(68));
        let visible = "# 吴鸿荣";
        let parsed = Markdown::parse(&text);
        let theme = theme::light();
        let project_row = |mode: RenderMode| {
            Projection::new(
                hanging_tail(&text),
                0,
                Some(&parsed),
                &[],
                None,
                mode,
                false,
                &[],
                None,
                None,
                &theme,
                &[],
                None,
            )
        };

        let live = project_row(RenderMode::Live);
        assert_eq!(live.display.as_ref(), "吴鸿荣");
        // 投影覆盖到最后一个可见字符为止，行尾光标因此停在文字末尾。
        assert_eq!(live.source_end, visible.len());
        assert_eq!(live.display_index(text.len()), live.display.len());

        // 源码模式同样悬挂行尾空白，标记本身照常保留。
        let source = project_row(RenderMode::Source);
        assert_eq!(source.display.as_ref(), visible);
        assert_eq!(source.display_index(text.len()), visible.len());
    }

    #[test]
    fn revealed_inline_markers_are_muted_in_live_mode() {
        let body: Hsla = theme::light().text_3.into();
        let text = "**标题**";
        let revealed = [0..text.len()];
        let live = project(text, RenderMode::Live, &revealed);
        // 柔化已揭示的标记，内部文字保留加粗样式。
        assert_eq!(live.display.as_ref(), text);
        assert_eq!(live.runs[0].color, body);

        for em in ["*斜体*", "_斜体_"] {
            let em_live = project(em, RenderMode::Live, &[0..em.len()]);
            assert_eq!(em_live.display.as_ref(), em);
            assert_eq!(em_live.runs[0].font.style, gpui::FontStyle::Normal);
            assert_eq!(em_live.runs[1].font.style, gpui::FontStyle::Italic);
            assert_eq!(em_live.runs[2].font.style, gpui::FontStyle::Normal);
        }
    }

    /// 把投影结果拆成 (显示文本, 颜色, 是否有下划线) 三段组，便于断言局部着色。
    fn runs_of(projection: &Projection) -> Vec<(String, Hsla, bool)> {
        let mut offset = 0;
        projection
            .runs
            .iter()
            .map(|run| {
                let text = projection.display[offset..offset + run.len].to_owned();
                offset += run.len;
                (text, run.color, run.underline.is_some())
            })
            .collect()
    }

    #[test]
    fn revealed_link_dims_url_but_keeps_label_accent() {
        let theme = theme::light();
        let accent: Hsla = theme.accent.into();
        let dim: Hsla = theme.text_3.into();
        let text = "[文档](https://example.com)";
        let revealed = [0..text.len()];
        let projection = project(text, RenderMode::Live, &revealed);
        assert_eq!(projection.display.as_ref(), text);

        let runs = runs_of(&projection);
        let label = runs.iter().find(|(text, _, _)| text == "文档").unwrap();
        assert_eq!(label.1, accent);
        assert!(label.2, "链接文字保持下划线");
        // `](url)` 是标记：编辑态只弱化，不套链接色与下划线。
        let url = runs
            .iter()
            .find(|(text, _, _)| text.starts_with(']'))
            .expect("URL 应单独成段");
        assert_eq!(url.1, dim);
        assert!(!url.2);
    }

    #[test]
    fn escapes_and_entities_render_decoded_text() {
        let theme = theme::light();
        let mark_bg: Hsla = theme.mark_bg.into();
        let text = "\\*高亮==甲==&amp;";

        let live = project_with(
            text,
            RenderMode::Live,
            &[],
            pumice_core::MarkdownOptions::all(),
        );
        // 实时模式：转义与实体替换成解码字符，`==` 定界符隐藏。
        assert_eq!(live.display.as_ref(), "*高亮甲&");

        // 高亮用记号笔底色，定界符隐藏。
        assert!(
            live.runs
                .iter()
                .any(|run| run.background_color == Some(mark_bg))
        );

        // 源码模式保持原样。
        let source = project_with(
            text,
            RenderMode::Source,
            &[],
            pumice_core::MarkdownOptions::all(),
        );
        assert_eq!(source.display.as_ref(), text);
    }

    #[test]
    fn inline_styles_match_typora_scaling_and_colors() {
        let theme = theme::light();
        let text = "~~删除线~~ X^2^ H~2~O `code` <kbd>P</kbd> <u>下划线</u>";
        let live = project_with(
            text,
            RenderMode::Live,
            &[],
            pumice_core::MarkdownOptions::all(),
        );
        assert_eq!(live.display.as_ref(), "删除线 X2 H2O code P 下划线");
        assert!(live.has_scaled_runs());

        // 删除线保留正文颜色，不置灰。
        let strike_run = &live.runs[0];
        assert!(strike_run.strikethrough.is_some());
        assert_eq!(strike_run.color, Hsla::from(theme.text));

        // 下划线颜色跟随正文。
        let ul_run = live.runs.last().unwrap();
        assert_eq!(
            ul_run.underline.as_ref().and_then(|u| u.color),
            Some(Hsla::from(theme.text))
        );

        // 上标、下标、行内代码与键帽的缩放和垂直偏移对齐 Typora。
        assert!(
            live.run_scales
                .iter()
                .any(|s| (s.scale - metrics::SUP_SUB_SCALE).abs() < 0.001 && s.y_shift < 0.)
        );
        assert!(
            live.run_scales
                .iter()
                .any(|s| (s.scale - metrics::SUP_SUB_SCALE).abs() < 0.001 && s.y_shift > 0.)
        );
        assert!(
            live.run_scales
                .iter()
                .any(|s| (s.scale - metrics::INLINE_CODE_SCALE).abs() < 0.001)
        );
        assert!(
            live.run_scales
                .iter()
                .any(|s| (s.scale - metrics::KBD_SCALE).abs() < 0.001)
        );
    }

    #[test]
    fn revealed_inline_spans_keep_markers_expanded_on_selection() {
        let text = "前 _斜体_ 后";
        let md = Markdown::parse(text);
        let revealed =
            md.inline_revealed_between(text.find('斜').unwrap(), text.find('体').unwrap());
        let proj = project(text, RenderMode::Live, &revealed);
        assert_eq!(proj.display.as_ref(), "前 _斜体_ 后");
    }

    #[test]
    fn focusing_nested_inline_styles_reveals_all_layers_in_live_mode() {
        let text = "前 ***粗斜体*** 与 ~~**<u>混合</u>**~~ 后";
        let md = Markdown::parse(text);

        let bi_start = text.find("***粗斜体***").unwrap();
        let bi_end = bi_start + "***粗斜体***".len();
        for pos in [bi_start, bi_start + 1, text.find('斜').unwrap(), bi_end] {
            let proj = project(text, RenderMode::Live, &md.inline_owners_at(pos));
            assert_eq!(proj.display.as_ref(), "前 ***粗斜体*** 与 混合 后");
        }

        let mix_start = text.find("~~**<u>混合</u>**~~").unwrap();
        let mix_end = mix_start + "~~**<u>混合</u>**~~".len();
        for pos in [mix_start, mix_start + 2, text.find('混').unwrap(), mix_end - 1, mix_end] {
            let proj = project(text, RenderMode::Live, &md.inline_owners_at(pos));
            assert_eq!(proj.display.as_ref(), "前 粗斜体 与 ~~**<u>混合</u>**~~ 后");
        }
    }

    #[test]
    fn revealed_inline_at_uses_selection_ends_and_freezes_on_drag() {
        let text = "前 **甲** 中 *乙* 后";
        let md = Markdown::parse(text);
        let doc = Document::new(text);
        let bold_start = text.find("**甲**").unwrap();
        let bold_end = bold_start + "**甲**".len();
        let bold = bold_start..bold_end;

        // 空选区沿用光标语义：紧贴样式末尾仍展开。
        assert_eq!(
            revealed_inline_at(&md, &doc, Selection::caret(bold_end), None),
            vec![bold.clone()]
        );

        // 选区末字符是样式之后的空格：该样式不再展开。
        let after = Selection {
            anchor: 0,
            head: bold_end + 1,
        };
        assert!(
            revealed_inline_at(&md, &doc, after, None).is_empty(),
            "trailing span must stay hidden"
        );
        assert!(!inline_owner_revealed(&bold, &doc, after));

        // 选区末字符仍在样式内：展开。
        let inside = Selection {
            anchor: bold_start + 2,
            head: bold_start + 5,
        };
        assert_eq!(
            revealed_inline_at(&md, &doc, inside, None),
            vec![bold.clone()]
        );

        // 拖选期间冻结：忽略当前选区，直接沿用按下瞬间的快照。
        let frozen = vec![bold.clone()];
        assert_eq!(
            revealed_inline_at(&md, &doc, after, Some(&frozen)),
            vec![bold.clone()]
        );

        // 冻结优先：按下后选区是空光标，也必须沿用按下前的快照。
        assert_eq!(
            revealed_inline_at(&md, &doc, Selection::caret(0), Some(&frozen)),
            vec![bold.clone()]
        );
        let back = Selection::caret(bold_end);

        // 空选区下粘性 owner 仍按闭区间展开（需求：光标停在样式末尾）。
        assert!(inline_owner_revealed(&bold, &doc, back));
        assert!(!inline_owner_revealed(&bold, &doc, Selection::caret(0)));
    }

    #[test]
    fn last_char_start_walks_back_one_grapheme() {
        // 行尾换行符（CRLF 是单个字素簇）整体回退到簇起点。
        let crlf = Document::new("ab\r\ncd");
        assert_eq!(last_char_start(&crlf, 4, 0), 2);
        // 普通多字节字符回退到字符起点。
        let wide = Document::new("甲x");
        assert_eq!(last_char_start(&wide, 4, 0), 3);
        // 偏移落在字符中间时先取整到字符边界。
        assert_eq!(last_char_start(&wide, 2, 0), 0);
        // 不会退到选区起点之前。
        assert_eq!(last_char_start(&wide, 1, 0), 0);
    }

    #[test]
    fn frozen_at_press_keeps_previous_expansion() {
        let text = "前 **甲** 中 *乙* 后";
        let md = Markdown::parse(text);
        let doc = Document::new(text);
        let bold_start = text.find("**甲**").unwrap();
        let bold_end = bold_start + "**甲**".len();
        let bold = bold_start..bold_end;

        // 按下前光标停在粗体末尾：按下瞬间保持原样，粗体仍展开。
        assert_eq!(
            frozen_at_press(&md, &doc, Selection::caret(bold_end), true),
            vec![bold.clone()]
        );
        // 按下前光标在无样式处：按下瞬间不展开任何样式。
        assert!(frozen_at_press(&md, &doc, Selection::caret(0), true).is_empty());
        // 按下前是非空选区：沿用首尾字符命中的集合。
        let prev = Selection {
            anchor: bold_start + 2,
            head: bold_start + 5,
        };
        assert_eq!(frozen_at_press(&md, &doc, prev, true), vec![bold.clone()]);
    }

    #[test]
    fn frozen_at_press_keeps_heading_prefix_for_all_levels() {
        for level in 1..=6 {
            let hashes = "#".repeat(level);
            let text = format!("{hashes} 安装**步骤**");
            let md = Markdown::parse(&text);
            let doc = Document::new(&text);
            let prefix = md.heading_prefix_range(0, &text).unwrap();
            let bold_start = text.find("**步骤**").unwrap();
            let bold = bold_start..bold_start + "**步骤**".len();
            let caret = Selection::caret(bold_start + 5);

            // 按下前光标停在该标题行：前缀与行内样式都保持展开。
            let frozen = frozen_at_press(&md, &doc, caret, true);
            assert!(
                frozen.contains(&prefix),
                "level {level} prefix missing: {frozen:?}"
            );
            assert!(
                frozen.contains(&bold),
                "level {level} inline style missing: {frozen:?}"
            );

            // 未聚焦时不并入前缀。
            assert!(!frozen_at_press(&md, &doc, caret, false).contains(&prefix));

            // 按下前是非空选区：前缀保持隐藏，与实时规则一致。
            let selected = Selection {
                anchor: 0,
                head: text.len(),
            };
            assert!(!frozen_at_press(&md, &doc, selected, true).contains(&prefix));
        }
    }

    #[test]
    fn frozen_at_press_skips_heading_prefix_off_line() {
        let text = "# 标题\n正文";
        let md = Markdown::parse(text);
        let doc = Document::new(text);
        let body = Selection::caret(text.find("正文").unwrap());
        assert!(frozen_at_press(&md, &doc, body, true).is_empty());
    }

    #[test]
    fn drag_frozen_applies_from_press_until_release() {
        let frozen = vec![0..4, 8..12];
        let pressed = TextDrag::Pressed(point(px(0.), px(0.)));
        assert!(drag_frozen(&TextDrag::Idle, Some(&frozen)).is_none());
        assert_eq!(drag_frozen(&pressed, Some(&frozen)), Some(&frozen[..]));
        assert_eq!(
            drag_frozen(&TextDrag::Selecting, Some(&frozen)),
            Some(&frozen[..])
        );
    }

    #[test]
    fn source_mode_dims_code_fences_and_highlights_inline_code() {
        let theme = theme::light();
        let dim: Hsla = theme.text_3.into();
        let code_bg: Hsla = theme.inline_code_bg.into();

        let fence = project("```rust", RenderMode::Source, &[]);
        assert_eq!(fence.display.as_ref(), "```rust");
        assert!(fence.runs.iter().all(|run| run.color == dim));

        let inline = project("`code`", RenderMode::Source, &[]);
        // 源码模式用弱底色代替胶囊，因此不再产生胶囊区间。
        assert!(inline.code_spans.is_empty());
        assert!(
            inline
                .runs
                .iter()
                .any(|run| run.background_color == Some(code_bg))
        );
        assert_eq!(inline.display.as_ref(), "`code`");
    }

    #[test]
    fn heading_underline_draws_for_h1_and_h2_last_row() {
        use super::should_draw_heading_underline;

        assert!(should_draw_heading_underline(Some(1), true, false));
        assert!(should_draw_heading_underline(Some(2), true, false));
        assert!(!should_draw_heading_underline(Some(1), false, false));
        assert!(!should_draw_heading_underline(Some(2), false, false));
        assert!(!should_draw_heading_underline(Some(1), true, true));
        for level in 3..=6 {
            assert!(!should_draw_heading_underline(Some(level), true, false));
        }
        assert!(!should_draw_heading_underline(None, true, false));
    }

    #[test]
    fn empty_reveal_keeps_selection_projection_identical_to_rest_state() {
        let text = "# **粗体** 与 [链接](https://example.com/very/long/url)";
        let rest = project(text, RenderMode::Live, &[]);
        assert_eq!(rest.display.as_ref(), "粗体 与 链接");
        assert_eq!(rest.runs.len(), 3);
    }

    #[test]
    fn table_cell_styling_highlights_selected_text_and_inline_code() {
        let theme = theme::dark();
        let text = "`Ctrl+/` 后体验断崖";
        let mut projection = project(text, RenderMode::Live, &[]);
        let full = 0..text.len();
        projection.apply_cell_styling(theme.text_2, false, Some(&full), &theme);
        assert_eq!(projection.display.as_ref(), "Ctrl+/ 后体验断崖");
        assert!(projection.runs.len() >= 2);
        // 选中的普通正文使用选区底色，行内代码保留胶囊底色混合态。
        let sel_bg: Hsla = theme.sel.into();
        let code_bg: Hsla = crate::theme::mix(theme.inline_code_bg, theme.sel, 0.55).into();
        assert_eq!(projection.runs[0].background_color, Some(code_bg));
        assert_eq!(projection.runs[1].background_color, Some(sel_bg));
    }

    #[test]
    fn shape_key_differs_across_themes() {
        use super::ShapeKey;

        let light = ShapeKey {
            revision: 1,
            generation: 0,
            width: 728.0_f32.to_bits(),
            anchor: 0,
            head: 0,
            source: false,
            hits: 0,
            hit: None,
            editor_focused: true,
            composing: false,
            dark: theme::light().dark,
        };
        let dark = ShapeKey {
            dark: theme::dark().dark,
            ..light
        };
        assert_ne!(light, dark);
    }
}
