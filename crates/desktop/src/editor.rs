use std::{cell::RefCell, collections::BTreeMap, ops::Range, rc::Rc, time::Duration};

use gpui::{prelude::*, *};
use pumice_core::{Document, Markdown, Selection, Style as MarkdownStyle};

use crate::{rows::Rows, workspace::Workspace};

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
        Save,
        SaveAs,
        Open,
        New,
        Escape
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
        KeyBinding::new("escape", Escape, Some("Editor")),
        KeyBinding::new("ctrl-a", SelectAll, Some("Editor")),
        KeyBinding::new("ctrl-c", Copy, Some("Editor")),
        KeyBinding::new("ctrl-x", Cut, Some("Editor")),
        KeyBinding::new("ctrl-v", Paste, Some("Editor")),
        KeyBinding::new("ctrl-z", Undo, Some("Editor")),
        KeyBinding::new("ctrl-y", Redo, Some("Editor")),
        KeyBinding::new("ctrl-shift-z", Redo, Some("Editor")),
        KeyBinding::new("ctrl-/", ToggleSource, None),
        KeyBinding::new("ctrl-s", Save, None),
        KeyBinding::new("ctrl-shift-s", SaveAs, None),
        KeyBinding::new("ctrl-o", Open, None),
        KeyBinding::new("ctrl-n", New, None),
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
    parsed_revision: u64,
    generation: u64,
    parsing: bool,
    queued: Option<Task<()>>,
    composition: Option<Composition>,
    layouts: Rc<RefCell<BTreeMap<usize, Geometry>>>,
    dragging: bool,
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
            parsed_revision: 0,
            generation: 0,
            parsing: false,
            queued: None,
            composition: None,
            layouts: Rc::default(),
            dragging: false,
        }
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
        self.parsed = Markdown::default();
        self.parsed_revision = u64::MAX;
        self.composition = None;
        self.rows = Rows::new(&self.doc);
        self.list.reset(self.rows.count(&self.doc));
        self.reveal(caret);
    }

    pub fn analysis(&self) -> Option<&Markdown> {
        (self.parsed_revision == self.doc.revision()).then_some(&self.parsed)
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
        self.reveal(offset);
    }
}

impl Workspace {
    pub fn schedule_parse(&mut self, cx: &mut Context<Self>) {
        if self.editor.parsing || self.editor.analysis().is_some() {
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
                .spawn(async move { Markdown::parse(&snapshot.to_string()) })
                .await;
            let _ = entity.update(cx, |this, cx| {
                this.editor.parsing = false;
                if this.editor.doc.revision() == revision && this.editor.generation == generation {
                    this.editor.parsed = parsed;
                    this.editor.parsed_revision = revision;
                    cx.notify();
                } else {
                    this.schedule_parse(cx);
                }
            });
        }));
    }

    pub fn replace(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        self.clear_composition(cx);
        let before = self.editor.selection;
        let after = Selection::caret(range.start + text.len());
        let first = self.editor.doc.line_at(range.start);
        let last = self.editor.doc.line_at(range.end);
        let old_count = self.editor.doc.line_count();
        let first_row = self.editor.rows.first(first);
        let last_row = self.editor.rows.first(last + 1);
        self.editor.doc.edit(range, text, before, after);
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
        self.editor.reveal(after.head);
        self.schedule_parse(cx);
        self.schedule_draft(cx);
        cx.notify();
    }

    pub fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        self.replace(self.editor.selection.range(), text, cx);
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

    fn clear_composition(&mut self, cx: &mut Context<Self>) {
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

    pub fn editor_view(&self, width: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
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
            .on_action(cx.listener(|this, _: &Escape, _, cx| this.clear_composition(cx)))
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
                if this.editor.dragging
                    && event.pressed_button == Some(MouseButton::Left)
                    && let Some(offset) = hit(&this.editor.layouts.borrow(), event.position, false)
                {
                    let (doc, _) = this.editor.view();
                    this.editor.selection.head = doc.floor_boundary(offset);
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
                    entity.read(cx).editor_row(row, width, &entity, window)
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
        let syntax = (!self.editor.source && self.editor.composition.is_none())
            .then(|| self.editor.analysis())
            .flatten();
        let reveal = selection
            .range()
            .is_empty()
            .then(|| {
                syntax?
                    .markers_in(span.clone())
                    .filter(|mark| {
                        mark.owner.start <= selection.head && selection.head <= mark.owner.end
                    })
                    .min_by_key(|mark| (mark.owner.len(), mark.owner.start != selection.head))
                    .map(|mark| mark.owner.clone())
            })
            .flatten();
        let marked = self.editor.composition.as_ref().map(|ime| &ime.marked);
        let rule = syntax.is_some_and(|syntax| {
            syntax.styles_in(span.clone()).any(|style| {
                style.style == MarkdownStyle::Rule && reveal.as_ref() != Some(&style.range)
            })
        });
        let mut projection = Projection::new(
            &raw,
            start,
            syntax,
            reveal.as_ref(),
            marked,
            self.editor.source,
            selection.range().is_empty().then_some(selection.head),
        );
        let wrap = window
            .text_system()
            .shape_text(
                projection.display.clone(),
                projection.font_size,
                &projection.runs,
                Some(width),
                None,
            )
            .ok()
            .and_then(|mut lines| lines.pop())
            .unwrap_or_default();
        let height = wrap.size(projection.line_height).height;
        let line_height = projection.line_height;
        let font_size = projection.font_size;
        let text = StyledText::new(projection.display.clone())
            .with_runs(std::mem::take(&mut projection.runs));
        let layouts = self.editor.layouts.clone();
        let focus = self.editor.focus.clone();
        let editor_line = canvas(
            move |bounds, _, _| Geometry {
                bounds,
                wrap,
                projection,
                line_height,
            },
            move |bounds, geometry, window, _| {
                if focus.is_focused(window) {
                    geometry.paint_selection(selection, window);
                }
                if rule {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left(), bounds.top() + line_height * 0.5),
                            size(bounds.size.width, px(1.)),
                        ),
                        rgb(0xd8e3e8),
                    ));
                }
                if active
                    && selection.range().is_empty()
                    && focus.is_focused(window)
                    && let Some(caret) = geometry.position(selection.head)
                {
                    window.paint_quad(fill(
                        Bounds::new(caret, size(px(1.5), line_height)),
                        rgb(0x1b6480),
                    ));
                }
                layouts.borrow_mut().insert(row, geometry);
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .w(width)
        .h(height);
        // 由 GPUI 的文本元素绘制字形，画布只绘制光标和选区。
        let editor_line = div()
            .relative()
            .w(width)
            .min_h(height)
            .text_size(font_size)
            .line_height(line_height)
            .child(editor_line)
            .child(text);
        let mut content = div()
            .flex()
            .flex_col()
            .items_center()
            .w_full()
            .when(row == 0, |el| el.pt_8())
            .child(editor_line);
        if let Some(syntax) = syntax {
            content = self.decorations(content, span, reveal.as_ref(), width, entity, syntax);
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

impl Projection {
    fn new(
        raw: &str,
        start: usize,
        syntax: Option<&Markdown>,
        reveal: Option<&Range<usize>>,
        marked: Option<&Range<usize>>,
        source: bool,
        caret: Option<usize>,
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
            font_size: px(17.),
            line_height: px(30.),
        };
        let header = styles.iter().find_map(|style| match style.style {
            MarkdownStyle::Heading(level) => Some(level),
            _ => None,
        });
        if let Some(level) = header {
            result.font_size = px(match level {
                1 => 34.,
                2 => 27.,
                3 => 22.,
                _ => 19.,
            });
            result.line_height = result.font_size + px(14.);
        }
        let mut display = String::new();
        for pair in points.windows(2) {
            let range = pair[0]..pair[1];
            if hidden.iter().any(|mark| mark.token.contains(&range.start)) {
                continue;
            }
            let Some(text) = raw.get(range.start - start..range.end - start) else {
                continue;
            };
            let mut run = TextRun {
                len: text.len(),
                font: font(if source { "Consolas" } else { "Segoe UI" }),
                color: rgb(0x202b32).into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let mut display_text = text;
            if header.is_some() {
                run.font.weight = FontWeight::SEMIBOLD;
            }
            for style in styles
                .iter()
                .filter(|style| style.range.contains(&range.start))
            {
                match style.style {
                    MarkdownStyle::Strong => run.font.weight = FontWeight::BOLD,
                    MarkdownStyle::Emphasis => run.font.style = FontStyle::Italic,
                    MarkdownStyle::Code => {
                        run.font.family = "Consolas".into();
                        run.background_color = Some(rgb(0xeef2f4).into());
                    }
                    MarkdownStyle::Link => {
                        run.color = rgb(0x176682).into();
                        run.underline = Some(UnderlineStyle {
                            color: None,
                            thickness: px(1.),
                            wavy: false,
                        });
                    }
                    MarkdownStyle::Strike => {
                        run.strikethrough = Some(StrikethroughStyle {
                            color: None,
                            thickness: px(1.),
                        })
                    }
                    MarkdownStyle::Quote | MarkdownStyle::Rule => run.color = rgb(0x536e7b).into(),
                    MarkdownStyle::Bullet if caret != Some(range.start) && style.range == range => {
                        display_text = "•";
                    }
                    MarkdownStyle::Task(checked)
                        if !caret.is_some_and(|offset| style.range.contains(&offset))
                            && style.range == range =>
                    {
                        display_text = if checked { "☑" } else { "☐" };
                    }
                    MarkdownStyle::Bullet | MarkdownStyle::Task(_) => {}
                    MarkdownStyle::Heading(_) => {}
                }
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
    wrap: WrappedLine,
    projection: Projection,
    line_height: Pixels,
}

impl Geometry {
    fn position(&self, source: usize) -> Option<Point<Pixels>> {
        let point = self
            .wrap
            .position_for_index(self.projection.display_index(source), self.line_height)?;
        Some(self.bounds.origin + point)
    }

    fn byte_at(&self, position: Point<Pixels>) -> usize {
        if position.y >= self.bounds.bottom() {
            return self.projection.source_end;
        }
        let position = position - self.bounds.origin;
        let display = self
            .wrap
            .closest_index_for_position(position, self.line_height)
            .unwrap_or_else(|index| index);
        self.projection.source_index(display)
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
                rgb(0xc7e5f1),
            ));
            y += self.line_height;
        }
    }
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
    let last = layouts.values().next_back()?;
    if point.y >= last.bounds.bottom() {
        Some(last.projection.source_end)
    } else {
        layouts
            .values()
            .next()
            .map(|row| row.projection.source_start)
    }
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
