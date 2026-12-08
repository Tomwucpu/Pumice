use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ops::Range,
    rc::Rc,
    time::Duration,
};

use gpui::{prelude::*, *};
use pumice_core::{
    CodeBlock, Document, HighlightToken, Markdown, Selection, Style as MarkdownStyle, TokenKind,
    highlight_line,
};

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
        KeyBinding::new("ctrl-enter", ExitCodeBlock, Some("Editor")),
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
                    // 新文档的大纲就绪后执行一次默认全折叠，之后的编辑重解析保留用户手动展开态。
                    this.outline_state.sync(&this.editor.outline);
                    cx.notify();
                } else {
                    this.schedule_parse(cx);
                }
            });
        }));
    }

    pub fn replace(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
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
        let after = selection_override.unwrap_or_else(|| Selection::caret(range.start + text.len()));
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
        self.replace(range, text, cx);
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

    fn normalize_live_caret(&mut self) {
        if self.editor.source {
            return;
        }
        let Some(syntax) = self.editor.analysis() else {
            return;
        };
        let doc = &self.editor.doc;
        let head = self.editor.selection.head;
        let Some(block) = syntax.code_block_at(head) else {
            return;
        };
        if !block.fenced {
            return;
        }
        let line = doc.line_at(head);
        if !is_hidden_fence_line(doc, block, line) {
            return;
        }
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

    fn handle_enter(&mut self, cx: &mut Context<Self>) {
        self.clear_composition(cx);
        let nl = self.newline();
        if self.editor.source {
            self.insert(nl, cx);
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
                if head == line_end {
                    let raw_line = doc.slice(line_start..line_end);
                    let trimmed = raw_line.trim_start_matches(' ');
                    let lead = raw_line.len() - trimmed.len();
                    if lead <= 3
                        && let Some(fence_ch) = trimmed.as_bytes().first().copied()
                        && matches!(fence_ch, b'`' | b'~')
                    {
                        let fence_len = trimmed
                            .bytes()
                            .take_while(|ch| *ch == fence_ch)
                            .count();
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
        self.insert(nl, cx);
    }

    fn indent_code_block(&mut self, dedent: bool, cx: &mut Context<Self>) -> bool {
        if self.editor.source {
            return false;
        }
        let selection = self.editor.selection;
        let sel_range = selection.range();
        let Some(block) = self
            .editor
            .analysis()
            .and_then(|syntax| syntax.code_block_at(selection.head))
            .filter(|block| block.fenced)
            .cloned()
        else {
            return false;
        };
        if !dedent && sel_range.is_empty() {
            self.insert("    ", cx);
            return true;
        }
        let doc = &self.editor.doc;
        let (first_body, last_body) = code_block_body_lines(doc, &block);
        let start_line = doc.line_at(sel_range.start).clamp(first_body, last_body);
        let mut end_line = doc.line_at(sel_range.end).clamp(first_body, last_body);
        if !sel_range.is_empty() && end_line > start_line && sel_range.end == doc.line_start(end_line)
        {
            end_line -= 1;
        }

        let edit_start = doc.line_start(start_line);
        let edit_end = doc.line_end(end_line);
        let nl = self.newline();
        let mut replaced = String::with_capacity(edit_end - edit_start + (end_line - start_line + 1) * 4);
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
                    line_str.bytes().take(4).take_while(|b| *b == b' ').count()
                };
                replaced.push_str(&line_str[removed..]);
                -(removed as isize)
            } else {
                replaced.push_str("    ");
                replaced.push_str(&line_str);
                4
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
        let endpoint = match kind {
            "left" if !select && !range.is_empty() => range.start,
            "right" if !select && !range.is_empty() => range.end,
            "left" => self.editor.doc.grapheme(head, false),
            "right" => self.editor.doc.grapheme(head, true),
            "home" => start,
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
                            if open_line > 0 {
                                doc.line_end(open_line - 1)
                            } else {
                                head
                            }
                        } else {
                            doc.line_end(last_body)
                        }
                    }
                    "right" => {
                        if Some(landed_line) == close_line {
                            let c_line = close_line.unwrap();
                            if c_line + 1 < doc.line_count() {
                                doc.line_start(c_line + 1)
                            } else {
                                head
                            }
                        } else if !block.content.is_empty() {
                            block.content.start
                        } else {
                            close_line.map_or(head, |c| doc.line_start(c))
                        }
                    }
                    "up" => {
                        if landed_line == open_line {
                            if open_line > 0 {
                                let t = open_line - 1;
                                doc.floor_boundary(
                                    (doc.line_start(t) + col).min(doc.line_end(t)),
                                )
                            } else {
                                head
                            }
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
                        } else if let Some(c_line) = close_line
                            && c_line + 1 < doc.line_count()
                        {
                            let t = c_line + 1;
                            doc.floor_boundary(
                                (doc.line_start(t) + col).min(doc.line_end(t)),
                            )
                        } else {
                            head
                        }
                    }
                    _ => endpoint,
                }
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
            self.normalize_live_caret();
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
        self.cancel_lang_edit(window, cx);
        self.clear_composition(cx);
        let scroll = self.editor.list.logical_scroll_top();
        self.editor.source = !self.editor.source;
        self.normalize_live_caret();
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
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.select_all_smart(cx)))
            .on_action(cx.listener(|this, _: &Enter, _, cx| this.handle_enter(cx)))
            .on_action(cx.listener(|this, _: &ExitCodeBlock, _, cx| this.exit_code_block(cx)))
            .on_action(cx.listener(|this, _: &Tab, _, cx| {
                if !this.indent_code_block(false, cx) {
                    this.insert("    ", cx);
                }
            }))
            .on_action(cx.listener(|this, _: &BackTab, _, cx| {
                this.indent_code_block(true, cx);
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
                    // 点击正文说明注意力回到文档，清除大纲的点击选中态。
                    this.outline_state.clear_selection();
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
                    this.commit_lang_edit(None, window, cx);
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
                        .editor_row(row, width, theme, &entity, window, cx)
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
        cx: &App,
    ) -> AnyElement {
        let (doc, selection) = self.editor.view();
        let rows = self.editor.view_rows();
        if row >= rows.count(doc) {
            return div().into_any_element();
        }
        let (line, mut span) = rows.range(doc, row);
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
        let active = rows.row(doc, selection.head) == row;
        let caret_on = self.editor.caret_on;
        let syntax = (!self.editor.source && self.editor.composition.is_none())
            .then(|| self.editor.analysis())
            .flatten();
        let line_start = doc.line_start(line);

        let raw_code_block = syntax
            .and_then(|syntax| syntax.code_block_at(line_start))
            .filter(|block| !block.fenced || !block.content.is_empty() || block.close_line.is_some());
        if let Some(block) = raw_code_block
            && is_hidden_fence_line(doc, block, line)
        {
            return div().h_0().into_any_element();
        }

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
            let line_number = (row == rows.first(line)).then_some(line - first_body + 1);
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
        let gutter_w = code_info.as_ref().map_or(px(0.), |info| info.gutter_w);
        let text_width = (width - indent - gutter_w).max(px(80.));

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
        let code_tokens = if let Some(info) = &code_info
            && !raw.is_empty()
        {
            highlight_line(info.language.as_deref(), &raw)
        } else {
            Vec::new()
        };
        let mut projection = Projection::new(
            &raw,
            start,
            syntax,
            reveal.as_ref(),
            marked,
            self.editor.source,
            caret,
            code_info.is_some(),
            &code_tokens,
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
        let first_of_code = code_info.as_ref().is_some_and(|item| item.first_of_code);
        let last_of_code = code_info.as_ref().is_some_and(|item| item.last_of_code);
        let pad_outer = px(metrics::CODE_PAD_OUTER);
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
                if focus.is_focused(window) {
                    geometry.paint_selection(selection, window);
                }
                if quote_depth > 0 {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(
                                bounds.left() - gutter_w - indent + px(6.),
                                bounds.top() - pad_top,
                            ),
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
        let inner = div()
            .id(("row", span.start))
            .relative()
            .w(text_width)
            .h(height)
            .text_size(font_size)
            .line_height(line_height)
            .child(editor_line)
            .child(text);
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
                .text_color(theme.text_3)
                .when_some(info.line_number, |el, num| el.child(num.to_string()));
            let mut card_row = div()
                .id(("code-row", row))
                .relative()
                .w(gutter_w + text_width)
                .when(info.first_of_code, |el| el.mt(px(metrics::CODE_MARGIN_Y)))
                .when(info.last_of_code, |el| el.mb(px(metrics::CODE_MARGIN_Y)))
                .pt(pad_top)
                .pb(pad_bottom)
                .on_hover(hover_handler(
                    entity.clone(),
                    self.hover_state(),
                    hover_key,
                ))
                .child(card_bg)
                .child(div().flex().items_start().w_full().child(gutter).child(inner));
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
                        .text_color(if is_copied { theme.accent } else { theme.text_3 })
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
                card_row = card_row.child(
                    div()
                        .absolute()
                        .right(px(0.))
                        .bottom(px(4.))
                        .child(self.render_lang_control(
                            info.block_start,
                            info.info_span,
                            info.language.as_deref(),
                            hovered,
                            info.caret_inside,
                            entity,
                            cx,
                        )),
                );
            }
            card_row.into_any_element()
        } else {
            div()
                .w(text_width)
                .pt(pad_top)
                .pb(pad_bottom)
                .child(inner)
                .into_any_element()
        };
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

struct Projection {
    source_start: usize,
    source_end: usize,
    ranges: Vec<(Range<usize>, Range<usize>)>,
    display: SharedString,
    runs: Vec<TextRun>,
    font_size: Pixels,
    line_height: Pixels,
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
        in_code: bool,
        code_tokens: &[HighlightToken],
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
        if in_code {
            result.font_size = px(metrics::CODE_FONT_SIZE);
            result.line_height = px(metrics::CODE_LINE_HEIGHT);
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
            let base_color = if dim { theme.text_3 } else { theme.text };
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
                        if !in_code {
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
