use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ops::Range,
    rc::Rc,
    time::Duration,
};

use gpui::{prelude::*, *};
use pumice_core::{Document, Markdown, Selection, Style as MarkdownStyle};

use crate::{
    anim, icons, outline,
    rows::Rows,
    search,
    theme::{Theme, metrics},
    workspace::{Workspace, hover_handler},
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
        KeyBinding::new("tab", Tab, Some("Editor")),
        KeyBinding::new("shift-tab", BackTab, Some("Editor")),
        KeyBinding::new("ctrl-a", SelectAll, Some("Editor")),
        KeyBinding::new("ctrl-c", Copy, Some("Editor")),
        KeyBinding::new("ctrl-x", Cut, Some("Editor")),
        KeyBinding::new("ctrl-v", Paste, Some("Editor")),
        KeyBinding::new("ctrl-z", Undo, Some("Editor")),
        KeyBinding::new("ctrl-y", Redo, Some("Editor")),
        KeyBinding::new("ctrl-shift-z", Redo, Some("Editor")),
        KeyBinding::new("ctrl-/", ToggleSource, None),
        KeyBinding::new("ctrl-\\", ToggleSidebar, None),
        KeyBinding::new("ctrl-f", Find, None),
        KeyBinding::new("ctrl-k", Palette, None),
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
    marked: Range<usize>,
    selection: Selection,
}

pub struct Editor {
    pub doc: Document,
    pub selection: Selection,
    pub source: bool,
    pub focus: FocusHandle,
    pub list: ListState,
    rows: Rows,
    pub parsed: Markdown,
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
    dragging: bool,
    /// 光标当前是否处于可见相位，由聚焦时的定时任务翻转。
    pub caret_on: bool,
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
            parsed: Markdown::default(),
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
            dragging: false,
            caret_on: true,
        }
    }

    /// 第 `row` 个显示行对应的源文行号。
    pub fn line_at_row(&self, row: usize) -> usize {
        let count = self.rows.count(&self.doc);
        if count == 0 {
            return 0;
        }
        self.rows.range(&self.doc, row.min(count - 1)).0
    }

    /// 视口第一行对应的源文偏移，用于大纲滚动联动。
    pub fn top_offset(&self) -> usize {
        let row = self.list.logical_scroll_top().item_ix;
        self.doc.line_start(self.line_at_row(row))
    }

    pub fn current_hit(&self) -> Option<Range<usize>> {
        self.hit.and_then(|index| self.hits.get(index).cloned())
    }

    pub fn load(&mut self, text: &str, recovered: bool, caret: usize) {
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
        if text.len() <= 64 * 1024 {
            self.parsed = Markdown::parse(text);
            self.parsed_generation = self.generation;
        } else {
            self.parsed = Markdown::default();
            self.parsed_generation = u64::MAX;
        }
        self.outline.clear();
        self.hits.clear();
        self.hit = None;
        self.words = 0;
        self.parsed_revision = u64::MAX;
        self.composition = None;
        self.rows = Rows::new(&self.doc);
        self.list.reset(self.rows.count(&self.doc));
        self.reveal(caret);
    }

    pub fn analysis(&self) -> Option<&Markdown> {
        (self.parsed_generation == self.generation).then_some(&self.parsed)
    }

    pub fn has_composition(&self) -> bool {
        self.composition.is_some()
    }

    fn view(&self) -> (&Document, Selection) {
        self.composition
            .as_ref()
            .map_or((&self.doc, self.selection), |ime| {
                (&ime.view, ime.selection)
            })
    }

    fn view_rows(&self) -> &Rows {
        self.composition
            .as_ref()
            .map_or(&self.rows, |ime| &ime.rows)
    }

    pub fn reveal(&self, offset: usize) {
        self.list
            .scroll_to_reveal_item(self.rows.row(&self.doc, offset));
    }

    fn move_to(&mut self, offset: usize, extend: bool) {
        self.selection.head = offset;
        if !extend {
            self.selection.anchor = offset;
        }
        // 移动光标后立刻可见，闪烁从下一次计时重新开始。
        self.caret_on = true;
        self.reveal(offset);
    }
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
                    )
                })
                .ok();
            let Some((snapshot, revision, generation)) = snapshot else {
                return;
            };
            let parsed = cx
                .background_executor()
                .spawn(async move {
                    let text = snapshot.to_string();
                    let markdown = Markdown::parse(&text);
                    let outline = markdown
                        .headings
                        .iter()
                        .map(|heading| outline::Entry {
                            level: heading.level,
                            title: heading.title.clone(),
                            start: heading.range.start,
                        })
                        .collect::<Vec<_>>();
                    let words = text.chars().filter(|ch| !ch.is_whitespace()).count();
                    (markdown, outline, words)
                })
                .await;
            let _ = entity.update(cx, |this, cx| {
                this.editor.parsing = false;
                if this.editor.doc.revision() == revision && this.editor.generation == generation {
                    this.editor.parsed = parsed.0;
                    this.editor.outline = parsed.1;
                    this.editor.words = parsed.2;
                    this.editor.parsed_revision = revision;
                    this.editor.parsed_generation = generation;
                    // 新文档的大纲就绪后执行一次默认全折叠，之后的编辑重解析不再覆盖用户手动展开。
                    if this.fold_pending {
                        this.fold_pending = false;
                        this.folded = outline::fold_all(&this.editor.outline);
                        this.fold_instant.set(true);
                    } else {
                        let len = this.editor.outline.len();
                        this.folded.retain(|index| *index < len);
                    }
                    cx.notify();
                } else {
                    this.schedule_parse(cx);
                }
            });
        }));
    }

    pub fn replace(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        self.replace_with(range, text, None, true, cx);
    }

    pub(crate) fn replace_table(
        &mut self,
        range: Range<usize>,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let mut scroll = self.editor.list.logical_scroll_top();
        let next_range = range.start..range.start + text.len();
        self.replace_with(range, text, Some(next_range), false, cx);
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
        reveal_after: bool,
        cx: &mut Context<Self>,
    ) {
        self.clear_composition(cx);
        // 一旦开始编辑，大纲高亮回到跟随视口，而不是停在点击项。
        self.outline_selected = None;
        self.editor.caret_on = true;
        let before = self.editor.selection;
        let after = Selection::caret(range.start + text.len());
        let first = self.editor.doc.line_at(range.start);
        let last = self.editor.doc.line_at(range.end);
        let same_line = first == last && !text.contains(['\r', '\n']);
        let old_count = self.editor.doc.line_count();
        let first_row = self.editor.rows.first(first);
        let last_row = self.editor.rows.first(last + 1);
        self.editor.doc.edit(range.clone(), text, before, after);
        if self.editor.parsed_generation == self.editor.generation {
            self.editor
                .parsed
                .patch(range, text.len(), same_line, updated_table);
        }
        self.editor.selection = after;
        let new_count = self.editor.doc.line_count();
        let added = new_count + last + 1 - first - old_count;
        self.editor
            .rows
            .update(first, last + 1 - first, added, &self.editor.doc);
        self.editor.list.splice(
            first_row..last_row,
            self.editor.rows.first(first + added) - first_row,
        );
        if reveal_after {
            self.editor.reveal(after.head);
        }
        self.schedule_parse(cx);
        self.schedule_draft(cx);
        self.refresh_find(cx);
        cx.notify();
    }

    pub fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        self.replace(self.editor.selection.range(), text, cx);
    }

    /// 行内方框勾选：与表格和任务徽标共用同一条可撤销的文本替换路径。
    fn toggle_task(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let checked = self.editor.doc.slice(range.clone()).contains('x');
        self.replace(range, if checked { "[ ]" } else { "[x]" }, cx);
    }

    pub fn jump(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_leave(window, cx);
        self.editor
            .move_to(self.editor.doc.floor_boundary(offset), false);
        self.editor.focus.focus(window);
        cx.notify();
    }

    fn navigate(&mut self, kind: &str, select: bool, cx: &mut Context<Self>) {
        self.clear_composition(cx);
        let head = self.editor.selection.head;
        let range = self.editor.selection.range();
        let line = self.editor.doc.line_at(head);
        let start = self.editor.doc.line_start(line);
        let endpoint = match kind {
            "left" if !select && !range.is_empty() => range.start,
            "right" if !select && !range.is_empty() => range.end,
            "left" => self.editor.doc.grapheme(head, false),
            "right" => self.editor.doc.grapheme(head, true),
            "home" => start,
            "end" => self.editor.doc.line_end(line),
            "start" => 0,
            "finish" => self.editor.doc.len(),
            "up" | "down" => {
                let offset = self
                    .editor
                    .layouts
                    .borrow()
                    .get(&self.editor.rows.row(&self.editor.doc, head))
                    .and_then(|geometry| {
                        let mut position = geometry.position(head)?;
                        let forward = kind == "down";
                        position.y += geometry.line_height * if forward { 1.5 } else { -0.5 };
                        hit(&self.editor.layouts.borrow(), position, false)
                    });
                offset.filter(|offset| *offset != head).unwrap_or_else(|| {
                    let target = if kind == "up" {
                        line.saturating_sub(1)
                    } else {
                        (line + 1).min(self.editor.doc.line_count() - 1)
                    };
                    if target == line {
                        return head;
                    }
                    let offset = self.editor.doc.line_start(target);
                    self.editor.doc.floor_boundary(
                        (offset + head - start).min(self.editor.doc.line_end(target)),
                    )
                })
            }
            _ => head,
        };
        self.editor.move_to(endpoint, select);
        cx.notify();
    }

    fn erase(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.clear_composition(cx);
        let range = self.editor.selection.range();
        if range.is_empty() {
            let next = self.editor.doc.grapheme(range.start, forward);
            self.replace(next.min(range.start)..next.max(range.start), "", cx);
        } else {
            self.replace(range, "", cx);
        }
    }

    fn edit_history(&mut self, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_composition(cx);
        let result = if redo {
            self.editor.doc.redo()
        } else {
            self.editor.doc.undo()
        };
        if let Some(selection) = result {
            self.clear_grid_selection();
            self.editor.focus.focus(window);
            self.editor.selection = selection;
            let scroll = self.editor.list.logical_scroll_top();
            self.editor.rows = Rows::new(&self.editor.doc);
            self.editor
                .list
                .reset(self.editor.rows.count(&self.editor.doc));
            self.editor.list.scroll_to(scroll);
            self.editor.reveal(selection.head);
            if self.editor.doc.len() <= 64 * 1024 {
                let text = self.editor.doc.snapshot().to_string();
                self.editor.parsed = Markdown::parse(&text);
                self.editor.parsed_revision = self.editor.doc.revision();
                self.editor.parsed_generation = self.editor.generation;
            }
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

    fn clipboard_paste(&mut self, cx: &mut Context<Self>) {
        if let Some(data) = cx.read_from_clipboard() {
            if let Some(ClipboardEntry::Image(image)) = data
                .entries()
                .iter()
                .find(|entry| matches!(entry, ClipboardEntry::Image(_)))
            {
                self.paste_image(image.bytes().to_vec(), cx);
            } else if let Some(text) = data.text() {
                self.insert(&text, cx);
            }
        }
    }

    pub fn toggle_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_leave(window, cx);
        self.clear_composition(cx);
        let scroll = self.editor.list.logical_scroll_top();
        self.editor.source = !self.editor.source;
        self.editor
            .list
            .reset(self.editor.rows.count(&self.editor.doc));
        self.editor.list.scroll_to(scroll);
        self.editor.focus.focus(window);
        cx.notify();
    }

    pub fn clear_composition(&mut self, cx: &mut Context<Self>) {
        if let Some(old) = self.editor.composition.take() {
            let scroll = self.editor.list.logical_scroll_top();
            if old.rows.count(&old.view) != self.editor.rows.count(&self.editor.doc) {
                self.editor
                    .list
                    .reset(self.editor.rows.count(&self.editor.doc));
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
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.editor.selection = Selection {
                    anchor: 0,
                    head: this.editor.doc.len(),
                };
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Enter, _, cx| this.insert(this.newline(), cx)))
            .on_action(cx.listener(|this, _: &Tab, _, cx| this.insert("    ", cx)))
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
                    // 点击正文说明注意力回到文档，清除大纲的点击选中态。
                    this.outline_selected = None;
                    this.editor.caret_on = true;
                    let check = hit_check(&this.editor.layouts.borrow(), event.position);
                    if let Some(range) = check {
                        this.grid_leave(window, cx);
                        this.toggle_task(range, cx);
                        this.editor.focus.focus(window);
                        return;
                    }
                    let offset = hit(&this.editor.layouts.borrow(), event.position, true);
                    this.grid_leave(window, cx);
                    if let Some(offset) = offset.filter(|offset| *offset <= this.editor.doc.len()) {
                        let offset = this.editor.doc.floor_boundary(offset);
                        if !event.modifiers.shift {
                            this.editor.selection.anchor = offset;
                        }
                        this.editor.selection.head = offset;
                    }
                    this.clear_composition(cx);
                    this.editor.dragging = true;
                    this.editor.focus.focus(window);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                // 只依赖自维护的 dragging：某些平台在拖拽中不上报 pressed_button。
                if this.editor.dragging
                    && let Some(offset) = hit(&this.editor.layouts.borrow(), event.position, true)
                {
                    let (doc, _) = this.editor.view();
                    this.editor.selection.head = doc.floor_boundary(offset);
                    this.editor.caret_on = true;
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.editor.dragging = false),
            )
            .child(
                list(self.editor.list.clone(), move |row, window, cx| {
                    let Some(entity) = weak.upgrade() else {
                        return div().into_any_element();
                    };
                    entity
                        .read(cx)
                        .editor_row(row, width, theme, &entity, window)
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

    fn editor_row(
        &self,
        row: usize,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        window: &mut Window,
    ) -> AnyElement {
        let (doc, selection) = self.editor.view();
        let rows = self.editor.view_rows();
        if row >= rows.count(doc) {
            return div().into_any_element();
        }
        let (line, span) = rows.range(doc, row);
        let start = span.start;
        let raw = doc.slice(span.clone());
        let grid_end = if row == rows.first(line) {
            doc.line_start(line + 1)
        } else {
            span.end
        };
        if let Some(table) = self.grid_for_row(line, start..grid_end, width, entity) {
            return table;
        }
        let active = rows.row(doc, selection.head) == row;
        let caret_on = self.editor.caret_on;
        let syntax = (!self.editor.source && self.editor.composition.is_none())
            .then(|| self.editor.analysis())
            .flatten();
        let reveal = selection
            .range()
            .is_empty()
            .then(|| {
                syntax?
                    .markers_in(span.clone())
                    // 光标停在标记起点（如行首的 `#`）时不揭示源码，
                    // 只有移入标记之后才还原 Markdown 记号。
                    .filter(|mark| {
                        mark.token.start < selection.head && selection.head <= mark.owner.end
                    })
                    .min_by_key(|mark| (mark.owner.len(), mark.owner.start != selection.head))
                    .map(|mark| mark.owner.clone())
            })
            .flatten();
        let marked = self.editor.composition.as_ref().map(|ime| &ime.marked);
        let caret = selection.range().is_empty().then_some(selection.head);
        let line_start = doc.line_start(line);

        let mut heading = None;
        let mut rule = false;
        if let Some(syntax) = syntax {
            for style in syntax.styles_in(span.clone()) {
                match style.style {
                    MarkdownStyle::Heading(level) => heading = Some(level),
                    MarkdownStyle::Rule if reveal.as_ref() != Some(&style.range) => rule = true,
                    _ => {}
                }
            }
        }

        // 块级信息来自 core 的解析结果：引用/列表给出缩进，代码块给出卡片边界。
        let (quote_depth, item_depth) = syntax.map_or((0, 0), |syntax| {
            (
                syntax.quote_depth(line_start),
                syntax.item_depth(line_start),
            )
        });
        let code = syntax
            .and_then(|syntax| syntax.code_block_at(line_start))
            .map(|block| {
                (
                    block.range.clone(),
                    doc.line_at(block.range.start) == line,
                    doc.line_at(block.range.end.saturating_sub(1).max(block.range.start)) == line,
                )
            });
        let task = syntax.and_then(|syntax| {
            let index = syntax.tasks.partition_point(|task| task.range.end <= start);
            syntax
                .tasks
                .get(index)
                .filter(|task| task.range.start < span.end)
        });
        // 光标不在标记内时用真实方框替换 `[x]`，此时给方框留出 25px 槽位。
        let checkbox = task.is_some_and(|task| !caret.is_some_and(|c| task.range.contains(&c)));
        let checked = task.map(|task| task.checked);
        let task_range = task.map(|task| task.range.clone());

        let indent = px(quote_depth as f32 * 18.
            + item_depth as f32 * 24.
            + if checkbox { 25. } else { 0. })
        .min((width - px(80.)).max(px(0.)));
        let text_width = width - indent;

        let (pad_top, pad_bottom) = if code.is_some() {
            (
                if code.as_ref().is_some_and(|item| item.1) {
                    px(6.)
                } else {
                    px(0.)
                },
                if code.as_ref().is_some_and(|item| item.2) {
                    px(10.)
                } else {
                    px(0.)
                },
            )
        } else {
            match heading {
                Some(1) => (px(10.), px(10.)),
                Some(2) => (px(18.), px(8.)),
                Some(3) => (px(12.), px(4.)),
                _ => (px(0.), px(0.)),
            }
        };

        let row_hits: Vec<Range<usize>> = search::hits_in_row(&self.editor.hits, span.clone())
            .cloned()
            .collect();
        let current = self.editor.current_hit();
        let code_role = code.as_ref().map(|item| {
            if item.1 {
                CodeRole::Header
            } else {
                CodeRole::Body
            }
        });
        let mut projection = Projection::new(
            &raw,
            start,
            syntax,
            reveal.as_ref(),
            marked,
            self.editor.source,
            caret,
            code_role,
            checked == Some(true),
            &theme,
            &row_hits,
            current.as_ref(),
        );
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
        // 一个源文本行可能被折成多行，行高必须累计所有折行，
        // 否则下一行元素会叠在本行溢出的文字上。
        let height = if lines.is_empty() {
            projection.line_height
        } else {
            lines
                .iter()
                .fold(px(0.), |sum, line| sum + line.size(projection.line_height).height)
        };
        let line_height = projection.line_height;
        let font_size = projection.font_size;
        let text = StyledText::new(projection.display.clone())
            .with_runs(std::mem::take(&mut projection.runs));
        let layouts = self.editor.layouts.clone();
        let focus = self.editor.focus.clone();
        let first_of_code = code.as_ref().is_some_and(|item| item.1);
        let last_of_code = code.as_ref().is_some_and(|item| item.2);
        let has_code = code.is_some();
        let copy_range = code.as_ref().map(|item| item.0.clone());
        let pad_outer = px(10.);
        let check_scale = Rc::new(Cell::new(1.0));
        let scale_at_paint = check_scale.clone();
        let editor_line = canvas(
            move |bounds, _, _| {
                let check = task_range.clone().map(|range| {
                    let box_size = px(15.);
                    let rect = Bounds::new(
                        point(
                            bounds.left() - px(25.),
                            bounds.top() + (line_height - box_size) * 0.5,
                        ),
                        size(box_size, box_size),
                    );
                    (range, rect)
                });
                Geometry {
                    bounds,
                    lines,
                    projection,
                    line_height,
                    selection: theme.sel,
                    check,
                }
            },
            move |bounds, geometry, window, cx| {
                if has_code {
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
                        point(bounds.left() - pad_outer, bounds.top() - pad_top),
                        size(
                            bounds.size.width + pad_outer * 2.,
                            bounds.size.height + pad_top + pad_bottom,
                        ),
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
                }
                if focus.is_focused(window) {
                    geometry.paint_selection(selection, window);
                }
                if quote_depth > 0 {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left() - indent + px(6.), bounds.top() - pad_top),
                            size(px(3.), bounds.size.height + pad_top + pad_bottom),
                        ),
                        theme.border_strong,
                    ));
                }
                if rule {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left(), bounds.top() + line_height * 0.5),
                            size(bounds.size.width, px(1.)),
                        ),
                        theme.rule,
                    ));
                }
                if heading == Some(2) {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left(), bounds.bottom() - px(2.)),
                            size(bounds.size.width, px(1.)),
                        ),
                        theme.border,
                    ));
                }
                if let Some((_, rect)) = &geometry.check {
                    let scale = scale_at_paint.get();
                    let center = rect.center();
                    let box_size = px(15.) * scale;
                    let square = Bounds::new(
                        point(center.x - box_size * 0.5, center.y - box_size * 0.5),
                        size(box_size, box_size),
                    );
                    if checked == Some(true) {
                        window.paint_quad(
                            fill(square, theme.accent).corner_radii(Corners::all(px(4.))),
                        );
                        let icon = px(9.) * scale;
                        _ = window.paint_svg(
                            Bounds::new(
                                point(center.x - icon * 0.5, center.y - icon * 0.5),
                                size(icon, icon),
                            ),
                            icons::CHECK.into(),
                            TransformationMatrix::default(),
                            white(),
                            cx,
                        );
                    } else {
                        window.paint_quad(quad(
                            square,
                            Corners::all(px(4.)),
                            transparent_black(),
                            px(1.4),
                            theme.border_strong,
                            BorderStyle::default(),
                        ));
                    }
                }
                if active
                    && caret_on
                    && selection.range().is_empty()
                    && focus.is_focused(window)
                    && let Some(caret) = geometry.position(selection.head)
                {
                    window.paint_quad(fill(
                        Bounds::new(caret, size(px(1.5), line_height)),
                        theme.accent,
                    ));
                }
                layouts.borrow_mut().insert(row, geometry);
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .w(text_width)
        .h(height);
        // 由 GPUI 的文本元素绘制字形，画布只绘制光标、选区与块级装饰。
        let copy_key: SharedString = format!("code:{start}").into();
        let hovered = self.is_hovered(&copy_key);
        let mut inner = div()
            .id(("row", span.start))
            .relative()
            .w(text_width)
            .h(height)
            .text_size(font_size)
            .line_height(line_height)
            .on_hover(hover_handler(
                entity.clone(),
                self.hover_state(),
                copy_key.clone(),
            ))
            .child(editor_line)
            .child(text);
        if first_of_code && let Some(range) = copy_range {
            let owner = entity.clone();
            inner = inner.child(
                div()
                    .id(("copy-block", span.start))
                    .absolute()
                    .right(px(10.))
                    .top(px(2.))
                    .px(px(7.))
                    .py(px(2.))
                    .rounded(px(4.))
                    .text_size(px(11.5))
                    .text_color(theme.text_3)
                    .cursor_pointer()
                    .when(hovered, |el| el.bg(theme.hover).text_color(theme.text))
                    .when(!hovered, |el| el.opacity(0.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        let text = range.clone();
                        owner.update(cx, |this, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                this.editor.doc.slice(text),
                            ));
                        })
                    })
                    .child("复制"),
            );
        }
        let stack = div().w(text_width).pt(pad_top).pb(pad_bottom).child(inner);
        let line_row = div()
            .flex()
            .w(width)
            .child(div().w(indent).flex_shrink_0())
            .child(stack);
        let mut content = div()
            .flex()
            .flex_col()
            .items_center()
            .w_full()
            .when(row == 0, |el| el.pt(px(metrics::DOC_PAD_TOP)))
            .child(line_row);
        if let Some(syntax) = syntax {
            content = self.decorations(content, span, reveal.as_ref(), width, &theme, syntax);
        }
        if checkbox && let Some(task) = task {
            let owner = check_scale.clone();
            let checked = task.checked;
            return content
                .with_animation(
                    ("task-check", task.range.start * 2 + usize::from(checked)),
                    anim::eased(anim::CHECK),
                    move |element, delta| {
                        owner.set(if checked { 0.55 + 0.45 * delta } else { 1.0 });
                        element
                    },
                )
                .into_any_element();
        }
        content.into_any_element()
    }
}

struct Projection {
    source_start: usize,
    source_end: usize,
    ranges: Vec<(Range<usize>, Range<usize>)>,
    display: SharedString,
    runs: Vec<TextRun>,
    font_size: Pixels,
    line_height: Pixels,
}

/// 围栏代码块的两种行：首行是语言标签，其余是代码正文。
#[derive(Clone, Copy, PartialEq, Eq)]
enum CodeRole {
    Header,
    Body,
}

impl Projection {
    #[allow(clippy::too_many_arguments)]
    fn new(
        raw: &str,
        start: usize,
        syntax: Option<&Markdown>,
        reveal: Option<&Range<usize>>,
        marked: Option<&Range<usize>>,
        source: bool,
        caret: Option<usize>,
        code: Option<CodeRole>,
        dim: bool,
        theme: &Theme,
        hits: &[Range<usize>],
        current: Option<&Range<usize>>,
    ) -> Self {
        let span = start..start + raw.len();
        let styles: Vec<_> = syntax
            .into_iter()
            .flat_map(|syntax| syntax.styles_in(span.clone()))
            .filter(|style| style.range.end > start)
            .collect();
        let hidden: Vec<_> = syntax
            .into_iter()
            .flat_map(|syntax| syntax.markers_in(span.clone()))
            .filter(|mark| mark.token.end > start && reveal != Some(&mark.owner))
            .collect();
        let mut points = vec![span.start, span.end];
        for range in styles
            .iter()
            .map(|style| &style.range)
            .chain(hidden.iter().map(|mark| &mark.token))
            .chain(hits.iter())
            .chain(marked)
        {
            points.push(range.start.clamp(span.start, span.end));
            points.push(range.end.clamp(span.start, span.end));
        }
        points.sort_unstable();
        points.dedup();
        let mut result = Self {
            source_start: start,
            source_end: span.end,
            ranges: Vec::new(),
            display: "".into(),
            runs: Vec::new(),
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
        if let Some(role) = code {
            let (size, line) = match role {
                CodeRole::Header => (px(11.5), px(18.)),
                CodeRole::Body => (px(13.), px(22.)),
            };
            result.font_size = size;
            result.line_height = line;
        }
        // 任务列表项的 `- ` 与 `[x] ` 会同时带 Bullet 与 Task 两种样式，
        // 方框由画布绘制，源列表标记不应再替换成圆点。
        let task_line = styles
            .iter()
            .any(|style| matches!(style.style, MarkdownStyle::Task(_)));
        let mut display = String::new();
        for pair in points.windows(2) {
            let range = pair[0]..pair[1];
            if hidden.iter().any(|mark| mark.token.contains(&range.start)) {
                continue;
            }
            let Some(text) = raw.get(range.start - start..range.end - start) else {
                continue;
            };
            let base_color = if dim || code == Some(CodeRole::Header) {
                theme.text_3
            } else {
                theme.text
            };
            let mut run = TextRun {
                len: text.len(),
                font: font(if source || code.is_some() {
                    theme.mono()
                } else {
                    theme.font()
                }),
                color: base_color.into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let mut display_text = text;
            if let Some(level) = header {
                run.font.weight = FontWeight(match level {
                    1 => 640.,
                    2 => 630.,
                    _ => 620.,
                });
            }
            for style in styles
                .iter()
                .filter(|style| style.range.contains(&range.start))
            {
                match style.style {
                    MarkdownStyle::Strong => run.font.weight = FontWeight::BOLD,
                    MarkdownStyle::Emphasis => run.font.style = FontStyle::Italic,
                    MarkdownStyle::Code => {
                        run.font.family = theme.mono().into();
                        // 围栏代码块的底色由画布整卡绘制，行内代码才需要 run 背景。
                        if code.is_none() {
                            run.background_color = Some(theme.code_bg.into());
                        }
                    }
                    MarkdownStyle::Link => {
                        run.color = theme.accent.into();
                        run.underline = Some(UnderlineStyle {
                            color: None,
                            thickness: px(1.),
                            wavy: false,
                        });
                    }
                    MarkdownStyle::Strike => {
                        run.color = theme.text_3.into();
                        run.strikethrough = Some(StrikethroughStyle {
                            color: None,
                            thickness: px(1.),
                        })
                    }
                    MarkdownStyle::Quote | MarkdownStyle::Rule => run.color = theme.text_2.into(),
                    MarkdownStyle::Bullet
                        if !task_line && caret != Some(range.start) && style.range == range =>
                    {
                        display_text = "•";
                    }
                    // 勾选框改由画布绘制，隐藏原始 `[x]` 标记；光标进入时仍显示原文。
                    MarkdownStyle::Task(_)
                        if !caret.is_some_and(|offset| style.range.contains(&offset))
                            && style.range == range =>
                    {
                        display_text = "";
                    }
                    MarkdownStyle::Bullet | MarkdownStyle::Task(_) => {}
                    MarkdownStyle::Heading(_) => {}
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
            result
                .ranges
                .push((range, display.len()..display.len() + run.len));
            display.push_str(display_text);
            result.runs.push(run);
        }
        result.display = display.into();
        result
    }

    fn display_index(&self, source: usize) -> usize {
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

struct Geometry {
    bounds: Bounds<Pixels>,
    /// 一个源文本行折行后的全部排版行。
    lines: Vec<WrappedLine>,
    projection: Projection,
    line_height: Pixels,
    selection: Rgba,
    /// 行内任务方框：标记范围 + 命中矩形。
    check: Option<(Range<usize>, Bounds<Pixels>)>,
}

impl Geometry {
    fn check_at(&self, position: Point<Pixels>) -> Option<Range<usize>> {
        let (range, rect) = self.check.as_ref()?;
        (position.x >= rect.left()
            && position.x < rect.right()
            && position.y >= rect.top()
            && position.y < rect.bottom())
        .then(|| range.clone())
    }

    /// 定位显示偏移所在的折行：行下标、行内偏移与该行顶端的绝对 y。
    fn line_at(&self, display: usize) -> Option<(usize, usize, Pixels)> {
        let mut start = 0;
        let mut y = self.bounds.top();
        let last = self.lines.len().checked_sub(1)?;
        for (index, line) in self.lines.iter().enumerate() {
            let len = line.len();
            if display < start + len || index == last {
                return Some((index, display.clamp(start, start + len) - start, y));
            }
            y += line.size(self.line_height).height;
            start += len;
        }
        None
    }

    fn position(&self, source: usize) -> Option<Point<Pixels>> {
        let display = self.projection.display_index(source);
        let (index, within, top) = self.line_at(display)?;
        let caret = self
            .lines
            .get(index)?
            .position_for_index(within, self.line_height)?;
        // `position_for_index` 的 y 是折行顶端相对整段的高度偏移（首折行为 0），
        // 加上行顶才能让光标与选区落在正确的折行上。
        Some(point(caret.x + self.bounds.left(), top + caret.y))
    }

    fn byte_at(&self, position: Point<Pixels>) -> usize {
        let local = position - self.bounds.origin;
        // 命中行可能是“最近行”，纵向略超出当前行，这里夹到行内再求索引。
        let max_y = (self.bounds.size.height - px(1.)).max(px(0.));
        let local = point(local.x, local.y.clamp(px(0.), max_y));
        let mut start = 0;
        let mut y = px(0.);
        let last = match self.lines.len().checked_sub(1) {
            Some(last) => last,
            None => return self.projection.source_end,
        };
        for (index, line) in self.lines.iter().enumerate() {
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

fn hit_check(layouts: &BTreeMap<usize, Geometry>, point: Point<Pixels>) -> Option<Range<usize>> {
    layouts.values().find_map(|row| row.check_at(point))
}

fn hit(layouts: &BTreeMap<usize, Geometry>, point: Point<Pixels>, nearest: bool) -> Option<usize> {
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
        let scroll = self.editor.list.logical_scroll_top();
        let rows = Rows::new(&view);
        if self.editor.view_rows().count(self.editor.view().0) != rows.count(&view) {
            self.editor.list.reset(rows.count(&view));
            self.editor.list.scroll_to(scroll);
        }
        self.editor
            .list
            .scroll_to_reveal_item(rows.row(&view, selection.head));
        self.editor.composition = Some(Composition {
            original,
            view,
            rows,
            marked: start..start + text.len(),
            selection,
        });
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
        let row = layouts.get(&self.editor.view_rows().row(doc, start))?;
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
