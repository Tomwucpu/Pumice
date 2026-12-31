//! 编辑器右上角文内查找与替换浮条。

use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui::{prelude::*, *};
use pumice_core::{
    FindOptions, Markdown, MarkdownOptions, MathDelimiter, MathKind, Rope, find_matches_with,
    overlaps_sorted_ranges,
};

use super::{Workspace, files::TabId};
use crate::features::editor::EditorView;
use crate::ui::{
    Field, IconButton, IconButtonSize, anim, icons,
    theme::{ActiveTheme, metrics},
};

const FIND_LIMIT: usize = 2000;
const FIND_FIELD_H: f32 = 28.;

/// 命中区间仅适用于发起查找时的标签、文档版本和显示模式。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct FindDocument {
    pub tab_id: TabId,
    pub generation: u64,
    pub revision: u64,
    pub source_mode: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct FindRequest {
    pub document: FindDocument,
    pub query: String,
    pub options: FindOptions,
}

impl FindRequest {
    pub(super) fn matches(
        &self,
        document: FindDocument,
        query: Option<&str>,
        options: FindOptions,
    ) -> bool {
        self.document == document && Some(self.query.as_str()) == query && self.options == options
    }
}

/// 将文本快照与同版本的围栏保护范围一起交给查找或替换。
pub(super) struct FindText {
    snapshot: Rope,
    fenced_skip: Option<Vec<Range<usize>>>,
    markdown_options: MarkdownOptions,
}

impl FindText {
    pub fn from_editor(view: &EditorView) -> Self {
        let editor = &view.editor;
        let snapshot = editor.doc.snapshot();
        let fenced_skip = if editor.source {
            Some(Vec::new())
        } else {
            editor
                .complete_analysis()
                .map(|syntax| collect_fenced_skip_lines(&snapshot, syntax))
        };
        Self {
            snapshot,
            fenced_skip,
            markdown_options: view.markdown_options,
        }
    }

    pub fn into_parts(self) -> (String, Vec<Range<usize>>) {
        let text = self.snapshot.to_string();
        let fenced_skip = self.fenced_skip.unwrap_or_else(|| {
            let has_delimiter = ["```", "~~~", "···", "$$", "\\["]
                .iter()
                .any(|marker| text.contains(marker))
                || text.starts_with("---");
            if !has_delimiter {
                return Vec::new();
            }
            // 异步解析未完成时直接解析本次快照，避免部分语法结果漏掉保护范围。
            let syntax = Markdown::parse_with(&text, self.markdown_options);
            collect_fenced_skip_lines(&self.snapshot, &syntax)
        });
        (text, fenced_skip)
    }
}

/// 保护整条围栏行及其相邻换行，避免替换后与其他行粘连。
fn fenced_line_with_breaks(text: &Rope, offset: usize) -> Range<usize> {
    let line = text.byte_to_line(offset);
    let mut start = text.line_to_byte(line);
    if start > 0 && text.byte(start - 1) == b'\n' {
        start -= 1;
    }
    if start > 0 && text.byte(start - 1) == b'\r' {
        start -= 1;
    }
    start..text.line_to_byte(line + 1)
}

fn push_math_delimiter_skip(text: &Rope, ranges: &mut Vec<Range<usize>>, delim: &Range<usize>) {
    if delim.is_empty() {
        return;
    }
    let start_line = text.byte_to_line(delim.start);
    let end_line = text.byte_to_line(delim.end.saturating_sub(1).max(delim.start));
    if start_line == end_line {
        let line_start = text.line_to_byte(start_line);
        let line_end = text.line_to_byte(start_line + 1);
        // 独立成行的块级公式定界符（允许缩进或引用前缀 `>`）连同相邻换行保护，防止替换粘连破坏块结构；
        // 单行公式 `$$x+1$$` / `\[x+1\]` 仅排除定界符本身，保留正文可查找与替换。
        let prefix_ok =
            (line_start..delim.start).all(|i| matches!(text.byte(i), b' ' | b'\t' | b'>'));
        let suffix_ok = (delim.end.min(line_end)..line_end)
            .all(|i| matches!(text.byte(i), b' ' | b'\t' | b'\r' | b'\n'));
        if prefix_ok && suffix_ok {
            ranges.push(fenced_line_with_breaks(text, delim.start));
            return;
        }
    }
    ranges.push(delim.clone());
}

fn collect_fenced_skip_lines(text: &Rope, syntax: &Markdown) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    for block in &syntax.code_blocks {
        if block.fenced {
            ranges.push(fenced_line_with_breaks(text, block.open_line.start));
            if let Some(close) = &block.close_line {
                ranges.push(fenced_line_with_breaks(text, close.start));
            }
        }
    }
    for formula in &syntax.math {
        if formula.kind == MathKind::Display
            && matches!(
                formula.delimiter,
                MathDelimiter::DoubleDollar | MathDelimiter::Bracket
            )
        {
            push_math_delimiter_skip(text, &mut ranges, &formula.open);
            push_math_delimiter_skip(text, &mut ranges, &formula.close);
        }
    }
    for fence in syntax.front_matter_fence_lines() {
        ranges.push(fenced_line_with_breaks(text, fence.start));
    }
    ranges.sort_unstable_by_key(|range| (range.start, range.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        if let Some(last) = merged.last_mut()
            && range.start <= last.end
        {
            last.end = last.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    merged
}

pub struct FindBarState {
    pub submitted_query: Option<String>,
    pub options: FindOptions,
    pub error: Option<String>,
    pub hits: Vec<Range<usize>>,
    pub current: usize,
    pub(super) result_for: Option<FindRequest>,
    pub(super) pending_request: Option<FindRequest>,
    pub open: bool,
    pub replace_open: bool,
    pub gen_id: usize,
    pub search_seq: u64,
    pub search_cancel: Arc<AtomicBool>,
    pub search_task: Option<Task<()>>,
    pub field: Entity<Field>,
    pub replace_field: Entity<Field>,
    pub last_query_version: u64,
    pub pending_select_from: Option<usize>,
}

impl FindBarState {
    pub fn new(cx: &mut Context<Workspace>) -> Self {
        let field = cx.new(|cx| {
            Field::new("", cx)
                .placeholder("查找")
                .plain()
                .with_height(px(FIND_FIELD_H))
        });
        let replace_field = cx.new(|cx| {
            Field::new("", cx)
                .placeholder("替换为")
                .plain()
                .with_height(px(FIND_FIELD_H))
        });
        let last_query_version = field.read(cx).content_version();
        Self {
            submitted_query: None,
            options: FindOptions::default(),
            error: None,
            hits: Vec::new(),
            current: 0,
            result_for: None,
            pending_request: None,
            open: false,
            replace_open: false,
            gen_id: 0,
            search_seq: 0,
            search_cancel: Arc::new(AtomicBool::new(false)),
            search_task: None,
            field,
            replace_field,
            last_query_version,
            pending_select_from: None,
        }
    }

    fn cancel_pending(&mut self) {
        self.search_cancel.store(true, Ordering::Relaxed);
        self.search_task.take();
        self.pending_request = None;
        self.search_seq = self.search_seq.wrapping_add(1);
    }

    pub fn open(
        &mut self,
        with_replace: bool,
        prefill: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if !self.open {
            self.gen_id += 1;
            self.replace_open = with_replace;
        } else if with_replace {
            self.replace_open = true;
        }
        self.open = true;

        if let Some(text) = prefill.filter(|s| !s.is_empty()) {
            self.field.update(cx, |f, cx| f.set(text, cx));
            self.last_query_version = self.field.read(cx).content_version();
            self.submitted_query = Some(text.to_owned());
        } else {
            let current_text = self.field.read(cx).text();
            self.submitted_query = (!current_text.is_empty()).then_some(current_text);
        }

        let has_query = !self.field.read(cx).text().is_empty();
        if with_replace && has_query {
            self.replace_field.update(cx, |f, cx| f.select_all(cx));
            self.replace_field.read(cx).focus().focus(window);
        } else {
            self.field.update(cx, |f, cx| f.select_all(cx));
            self.field.read(cx).focus().focus(window);
        }
    }

    pub fn focus_find_field(&self, window: &mut Window, cx: &mut Context<Workspace>) {
        self.field.update(cx, |f, cx| f.select_all(cx));
        self.field.read(cx).focus().focus(window);
    }

    pub fn focus_replace_field(&self, window: &mut Window, cx: &mut Context<Workspace>) {
        self.replace_field.update(cx, |f, cx| f.select_all(cx));
        self.replace_field.read(cx).focus().focus(window);
    }

    pub(super) fn invalidate_results(&mut self) -> Option<TabId> {
        self.cancel_pending();
        self.error = None;
        self.hits.clear();
        self.current = 0;
        self.result_for.take().map(|request| request.document.tab_id)
    }

    pub fn clear_results(&mut self) {
        self.invalidate_results();
        self.submitted_query = None;
        self.pending_select_from = None;
    }

    pub fn close(&mut self, cx: &mut Context<Workspace>) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        self.replace_open = false;
        self.clear_results();
        self.field.update(cx, |f, cx| f.set("", cx));
        self.last_query_version = self.field.read(cx).content_version();
        self.replace_field.update(cx, |f, cx| f.set("", cx));
        true
    }

    pub fn reset(&mut self, cx: &mut Context<Workspace>) {
        self.clear_results();
        self.field.update(cx, |f, cx| f.set("", cx));
        self.last_query_version = self.field.read(cx).content_version();
        self.replace_field.update(cx, |f, cx| f.set("", cx));
    }

    /// 在后台线程执行查找并过滤围栏隐藏行。
    pub fn run_search_bg(
        text: &str,
        query: &str,
        options: FindOptions,
        fenced_skip_lines: &[Range<usize>],
    ) -> Result<Vec<Range<usize>>, String> {
        let mut hits = find_matches_with(text, query, options, FIND_LIMIT)?;
        if !fenced_skip_lines.is_empty() {
            hits.retain(|hit| !overlaps_sorted_ranges(hit, fenced_skip_lines));
        }
        Ok(hits)
    }

    /// 根据定位锚点从有序命中列表中选取目标索引（找不到时回绕到 `0`）。
    pub(super) fn pick_hit_index(hits: &[Range<usize>], anchor: Option<usize>) -> usize {
        if hits.is_empty() {
            return 0;
        }
        match anchor {
            Some(offset) => {
                let idx = hits.partition_point(|h| h.start < offset);
                if idx < hits.len() { idx } else { 0 }
            }
            None => 0,
        }
    }

    /// 供后台搜索返回后回填 UI 状态，返回 `(hits, active_hit, target_offset)`。
    pub(super) fn apply_async_result(
        &mut self,
        request: FindRequest,
        result: Result<Vec<Range<usize>>, String>,
    ) -> (Vec<Range<usize>>, Option<usize>, Option<usize>) {
        self.search_task.take();
        self.pending_request = None;
        self.result_for = Some(request);
        let anchor = self.pending_select_from.take();
        match result {
            Ok(hits) => {
                self.error = None;
                self.current = Self::pick_hit_index(&hits, anchor);
                self.hits = hits.clone();
                let active = (!self.hits.is_empty()).then_some(self.current);
                let target_offset = self.hits.get(self.current).map(|h| h.start);
                (hits, active, target_offset)
            }
            Err(err) => {
                self.error = Some(err);
                self.hits.clear();
                self.current = 0;
                (Vec::new(), None, None)
            }
        }
    }

    pub(super) fn step(&mut self, document: FindDocument, forward: bool) -> Option<(usize, usize)> {
        let result_for = self.result_for.as_ref()?;
        if !result_for.matches(document, self.submitted_query.as_deref(), self.options) {
            return None;
        }
        let count = self.hits.len();
        if count == 0 {
            return None;
        }
        let current = self.current.min(count - 1);
        self.current = if forward {
            (current + 1) % count
        } else {
            (current + count - 1) % count
        };
        Some((self.current, self.hits[self.current].start))
    }

    pub fn render(
        &self,
        pane_width: f32,
        readonly: bool,
        entity: &Entity<Workspace>,
        cx: &App,
    ) -> Option<AnyElement> {
        if !self.open {
            return None;
        }
        let theme = *cx.theme();
        let owner_esc = entity.clone();
        let owner_toggle = entity.clone();
        let owner_find_key = entity.clone();
        let owner_replace_key = entity.clone();
        let owner_case = entity.clone();
        let owner_word = entity.clone();
        let owner_regex = entity.clone();
        let owner_prev = entity.clone();
        let owner_next = entity.clone();
        let owner_close = entity.clone();
        let owner_replace = entity.clone();
        let owner_replace_all = entity.clone();

        let has_error = self.error.is_some();
        let has_query = !self.field.read(cx).text().is_empty();
        let replace_open = self.replace_open;
        let count_text = if has_error {
            "正则错误".to_string()
        } else if self.result_for.is_none() {
            String::new()
        } else if self.hits.is_empty() {
            "0/0".to_string()
        } else {
            format!("{}/{}", self.current + 1, self.hits.len())
        };

        let width = (pane_width - 24.).clamp(1., 440.);
        let compact = width < 350.;

        let find_row = div()
            .w_full()
            .min_h(px(FIND_FIELD_H))
            .flex()
            .items_center()
            .when(compact, |el| el.flex_wrap())
            .gap(px(4.))
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                if key == "enter" {
                    let forward = !event.keystroke.modifiers.shift;
                    owner_find_key.update(cx, |this, cx| {
                        this.submit_or_step_find(forward, window, cx);
                    });
                    cx.stop_propagation();
                } else if key == "tab" && !event.keystroke.modifiers.shift && replace_open {
                    owner_find_key.update(cx, |this, cx| {
                        this.find.focus_replace_field(window, cx);
                    });
                    cx.stop_propagation();
                } else if key == "escape" {
                    owner_find_key.update(cx, |this, cx| this.close_find(window, cx));
                    cx.stop_propagation();
                }
            })
            .child(icons::icon(icons::SEARCH, 15., theme.text.muted))
            .child(div().flex_1().min_w(px(60.)).child(self.field.clone()))
            .child(
                IconButton::new("find-opt-case", icons::CASE_SENSITIVE)
                    .size(IconButtonSize::Sm)
                    .icon_size(17.)
                    .active(self.options.case_sensitive)
                    .tooltip("区分大小写")
                    .on_click(move |_, window, cx| {
                        owner_case.update(cx, |this, cx| {
                            this.find.options.case_sensitive = !this.find.options.case_sensitive;
                            this.rerun_find_if_submitted(window, cx);
                        });
                    }),
            )
            .child(
                IconButton::new("find-opt-word", icons::WHOLE_WORD)
                    .size(IconButtonSize::Sm)
                    .icon_size(17.)
                    .active(self.options.whole_word)
                    .tooltip("全字匹配")
                    .on_click(move |_, window, cx| {
                        owner_word.update(cx, |this, cx| {
                            this.find.options.whole_word = !this.find.options.whole_word;
                            this.rerun_find_if_submitted(window, cx);
                        });
                    }),
            )
            .child(
                IconButton::new("find-opt-regex", icons::REGEX)
                    .size(IconButtonSize::Sm)
                    .icon_size(17.)
                    .active(self.options.use_regex)
                    .tooltip("正则表达式")
                    .on_click(move |_, window, cx| {
                        owner_regex.update(cx, |this, cx| {
                            this.find.options.use_regex = !this.find.options.use_regex;
                            this.rerun_find_if_submitted(window, cx);
                        });
                    }),
            )
            .when(!count_text.is_empty(), |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .text_color(if has_error {
                            theme.accent.danger
                        } else {
                            theme.text.muted
                        })
                        .child(count_text),
                )
            })
            .child(
                IconButton::new("find-prev", icons::ARROW_UP)
                    .size(IconButtonSize::Sm)
                    .icon_size(15.)
                    .disabled(self.hits.is_empty())
                    .tooltip("上一个 (Shift+Enter)")
                    .on_click(move |_, window, cx| {
                        owner_prev.update(cx, |this, cx| this.find_step(false, window, cx));
                    }),
            )
            .child(
                IconButton::new("find-next", icons::ARROW_DOWN)
                    .size(IconButtonSize::Sm)
                    .icon_size(15.)
                    .disabled(self.hits.is_empty())
                    .tooltip("下一个 (Enter)")
                    .on_click(move |_, window, cx| {
                        owner_next.update(cx, |this, cx| this.find_step(true, window, cx));
                    }),
            )
            .child(
                IconButton::new("find-close", icons::CLOSE)
                    .size(IconButtonSize::Sm)
                    .icon_size(12.)
                    .tooltip("关闭 (Esc)")
                    .on_click(move |_, window, cx| {
                        owner_close.update(cx, |this, cx| this.close_find(window, cx));
                    }),
            );

        let replace_disabled = readonly || self.hits.is_empty() || has_error;
        let replace_all_disabled = readonly || !has_query || has_error;
        let replace_tip = if readonly {
            "只读模式下无法替换"
        } else {
            "替换当前 (Enter)"
        };
        let replace_all_tip = if readonly {
            "只读模式下无法替换"
        } else {
            "全部替换 (Ctrl+Alt+Enter)"
        };

        let replace_row = div()
            .w_full()
            .min_h(px(FIND_FIELD_H))
            .flex()
            .items_center()
            .gap(px(4.))
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                let mods = event.keystroke.modifiers;
                if key == "enter" {
                    let all = mods.control && (mods.alt || mods.shift);
                    owner_replace_key.update(cx, |this, cx| {
                        if all {
                            this.replace_all_find(window, cx);
                        } else {
                            this.replace_current_find(window, cx);
                        }
                    });
                    cx.stop_propagation();
                } else if key == "tab" && mods.shift {
                    owner_replace_key.update(cx, |this, cx| {
                        this.find.focus_find_field(window, cx);
                    });
                    cx.stop_propagation();
                } else if key == "escape" {
                    owner_replace_key.update(cx, |this, cx| this.close_find(window, cx));
                    cx.stop_propagation();
                }
            })
            .child(
                div()
                    .w(px(15.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icons::icon(icons::REPLACE, 14., theme.text.muted)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(60.))
                    .child(self.replace_field.clone()),
            )
            .child(
                IconButton::new("find-replace-one", icons::REPLACE)
                    .size(IconButtonSize::Sm)
                    .icon_size(16.)
                    .disabled(replace_disabled)
                    .tooltip(replace_tip)
                    .on_click(move |_, window, cx| {
                        owner_replace.update(cx, |this, cx| {
                            this.replace_current_find(window, cx);
                        });
                    }),
            )
            .child(
                IconButton::new("find-replace-all", icons::REPLACE_ALL)
                    .size(IconButtonSize::Sm)
                    .icon_size(16.)
                    .disabled(replace_all_disabled)
                    .tooltip(replace_all_tip)
                    .on_click(move |_, window, cx| {
                        owner_replace_all.update(cx, |this, cx| {
                            this.replace_all_find(window, cx);
                        });
                    }),
            );

        let bar = div()
            .id("find-bar")
            .min_h(px(metrics::FIND_H))
            .w(px(width))
            .px(px(8.))
            .py(px(5.))
            .rounded(px(9.))
            .bg(theme.surfaces.window_bg)
            .border_1()
            .border_color(if has_error {
                theme.accent.danger
            } else {
                theme.borders.subtle
            })
            .shadow(theme.shadow_find_bar())
            .flex()
            .items_start()
            .gap(px(4.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    owner_esc.update(cx, |this, cx| this.close_find(window, cx));
                    cx.stop_propagation();
                }
            })
            .child(
                div().pt(px(2.)).flex_shrink_0().child(
                    IconButton::new(
                        "find-toggle-replace",
                        if replace_open {
                            icons::CHEVRON_DOWN
                        } else {
                            icons::CHEVRON_RIGHT
                        },
                    )
                    .size(IconButtonSize::Sm)
                    .icon_size(11.)
                    .tooltip(if replace_open { "收起替换" } else { "展开替换" })
                    .on_click(move |_, window, cx| {
                        owner_toggle.update(cx, |this, cx| {
                            this.toggle_find_replace(window, cx);
                        });
                    }),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(find_row)
                    .when(replace_open, |el| el.child(replace_row)),
            );

        Some(
            div()
                .absolute()
                .top(px(10.))
                .right(px(18.))
                .child(crate::ui::elevate_layer(anim::fade_slide_in(
                    bar,
                    ("find-anim", self.gen_id),
                    -6.,
                    anim::OVERLAY,
                )))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FindBarState, FindDocument, FindOptions, FindRequest, FindText, Markdown, MarkdownOptions,
        Rope, TabId, collect_fenced_skip_lines,
    };

    #[test]
    fn find_result_matches_only_its_document_and_search() {
        let document = FindDocument {
            tab_id: TabId(1),
            generation: 1,
            revision: 1,
            source_mode: false,
        };
        let request = FindRequest {
            document,
            query: "旧关键词".to_owned(),
            options: FindOptions::default(),
        };
        let query = Some(request.query.as_str());

        assert!(request.matches(document, query, request.options));
        for stale in [
            FindDocument {
                tab_id: TabId(2),
                ..document
            },
            FindDocument {
                generation: 2,
                ..document
            },
            FindDocument {
                revision: 2,
                ..document
            },
            FindDocument {
                source_mode: true,
                ..document
            },
        ] {
            assert!(!request.matches(stale, query, request.options));
        }
        assert!(!request.matches(document, Some("新关键词"), request.options));
        assert!(!request.matches(
            document,
            query,
            FindOptions {
                case_sensitive: true,
                ..request.options
            },
        ));
    }

    #[test]
    fn pick_hit_index_advances_from_anchor_and_wraps() {
        let hits = vec![2..5, 10..13, 20..23];
        assert_eq!(FindBarState::pick_hit_index(&hits, None), 0);
        assert_eq!(FindBarState::pick_hit_index(&hits, Some(0)), 0);
        assert_eq!(FindBarState::pick_hit_index(&hits, Some(6)), 1);
        assert_eq!(FindBarState::pick_hit_index(&hits, Some(10)), 1);
        assert_eq!(FindBarState::pick_hit_index(&hits, Some(21)), 0);
        assert_eq!(FindBarState::pick_hit_index(&[], Some(10)), 0);
    }

    #[test]
    fn replacing_line_breaks_preserves_live_fence_boundaries() {
        let options = FindOptions {
            use_regex: true,
            ..FindOptions::default()
        };
        for newline in ["\n", "\r\n"] {
            let original = ["前文", "```rust", "foo", "bar", "```", "后文"].join(newline);
            let syntax = Markdown::parse(&original);
            let skip = collect_fenced_skip_lines(&Rope::from_str(&original), &syntax);
            let plan = pumice_core::replace_all_matches(&original, r"\r?\n", " ", options, &skip)
                .unwrap()
                .unwrap();
            assert_eq!(plan.count, 1);
            let mut replaced = original.clone();
            replaced.replace_range(plan.range, &plan.replacement);
            assert_eq!(
                replaced,
                ["前文", "```rust", "foo bar", "```", "后文"].join(newline)
            );
            assert_eq!(Markdown::parse(&replaced).code_blocks.len(), 1);
        }
    }

    #[test]
    fn live_find_protects_fences_while_complete_analysis_is_unavailable() {
        // 围栏位于大文档前缀解析范围之外，旧语法结果无法提供保护范围。
        let source = format!("{}\n\n~~~rust\nfoo\n~~~\n\nrust", "甲".repeat(24_000));
        let (text, skip) = FindText {
            snapshot: Rope::from_str(&source),
            fenced_skip: None,
            markdown_options: MarkdownOptions::default(),
        }
        .into_parts();

        let visible_match = text.len() - "rust".len()..text.len();
        let options = FindOptions::default();
        assert_eq!(
            FindBarState::run_search_bg(&text, "rust", options, &skip).unwrap(),
            vec![visible_match.clone()]
        );
        let plan = pumice_core::replace_all_matches(&text, "rust", "text", options, &skip)
            .unwrap()
            .unwrap();
        assert_eq!(plan.range, visible_match);
        assert_eq!(plan.count, 1);
    }

    #[test]
    fn live_find_skips_empty_fences_display_math_and_front_matter_but_keeps_html() {
        let source = concat!(
            "---\n",
            "title: demo\n",
            "---\n\n",
            "```\n```\n\n",
            "$$\n",
            "x + 1\n",
            "$$\n\n",
            "$$y + 2$$\n\n",
            "\\[\n",
            "z + 3\n",
            "\\]\n\n",
            "<div>hello</div>\n",
            "---\n",
        );
        let opts = MarkdownOptions::all();
        let (text, skip) = FindText {
            snapshot: Rope::from_str(source),
            fenced_skip: None,
            markdown_options: opts,
        }
        .into_parts();
        let find_opts = FindOptions::default();

        // Front matter 的起止 `---` 被排除，但正文水平分割线 `---` 仍可命中。
        let hr_start = text.rfind("---").unwrap();
        assert_eq!(
            FindBarState::run_search_bg(&text, "---", find_opts, &skip).unwrap(),
            vec![hr_start..hr_start + 3]
        );
        assert_eq!(
            FindBarState::run_search_bg(&text, "demo", find_opts, &skip).unwrap().len(),
            1
        );

        // 空围栏代码块、多行块级公式边界符均被排除；单行 `$$y + 2$$` 解析为行内公式（MathKind::Inline），仍按行内规则可查。
        assert!(FindBarState::run_search_bg(&text, "```", find_opts, &skip).unwrap().is_empty());
        let inline_dd = text.find("$$y + 2$$").unwrap();
        assert_eq!(
            FindBarState::run_search_bg(&text, "$$", find_opts, &skip).unwrap(),
            vec![inline_dd..inline_dd + 2, inline_dd + 7..inline_dd + 9]
        );
        assert!(FindBarState::run_search_bg(&text, "\\[", find_opts, &skip).unwrap().is_empty());
        assert!(FindBarState::run_search_bg(&text, "\\]", find_opts, &skip).unwrap().is_empty());
        assert_eq!(
            FindBarState::run_search_bg(&text, "x + 1", find_opts, &skip).unwrap().len(),
            1
        );
        assert_eq!(
            FindBarState::run_search_bg(&text, "y + 2", find_opts, &skip).unwrap().len(),
            1
        );
        assert_eq!(
            FindBarState::run_search_bg(&text, "z + 3", find_opts, &skip).unwrap().len(),
            1
        );

        // HTML 块首尾标签保持可搜可替。
        assert_eq!(
            FindBarState::run_search_bg(&text, "<div>", find_opts, &skip).unwrap().len(),
            1
        );

        // 仅含 Front Matter 与空块级公式的异步兜底路径同样排除边界符。
        let fm_only = "---\n---\n\n$$\n$$\n\n---";
        let (fm_text, fm_skip) = FindText {
            snapshot: Rope::from_str(fm_only),
            fenced_skip: None,
            markdown_options: opts,
        }
        .into_parts();
        let fm_hr = fm_text.rfind("---").unwrap();
        assert_eq!(
            FindBarState::run_search_bg(&fm_text, "---", find_opts, &fm_skip).unwrap(),
            vec![fm_hr..fm_hr + 3]
        );
        assert!(
            FindBarState::run_search_bg(&fm_text, "$$", find_opts, &fm_skip)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn live_replace_all_preserves_multiline_math_and_front_matter_boundaries() {
        let source = "---\na: 1\nb: 2\n---\n\n$$\nfoo\nbar\n$$\n";
        let syntax = Markdown::parse_with(source, MarkdownOptions::all());
        let skip = collect_fenced_skip_lines(&Rope::from_str(source), &syntax);
        let regex_opts = FindOptions {
            use_regex: true,
            ..FindOptions::default()
        };
        let plan = pumice_core::replace_all_matches(source, r"\r?\n", " ", regex_opts, &skip)
            .unwrap()
            .unwrap();
        let mut replaced = source.to_string();
        replaced.replace_range(plan.range, &plan.replacement);
        assert!(replaced.starts_with("---\na: 1 b: 2\n---"));
        assert!(replaced.contains("$$\nfoo bar\n$$"));
    }
}
