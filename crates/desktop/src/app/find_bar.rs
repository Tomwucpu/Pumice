//! 编辑器右上角文内查找浮条。

use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui::{prelude::*, *};
use pumice_core::{FindOptions, Markdown, find_matches_with};

use super::{Workspace, files::TabId};
use crate::ui::{
    Field, IconButton, IconButtonSize, anim, icons,
    theme::{ActiveTheme, metrics},
};

const FIND_LIMIT: usize = 2000;

/// 命中区间仅适用于发起查找时的标签、文档版本和显示模式。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct FindDocument {
    pub tab_id: TabId,
    pub generation: u64,
    pub revision: u64,
    pub source_mode: bool,
}

#[derive(PartialEq, Eq)]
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

pub struct FindBarState {
    pub submitted_query: Option<String>,
    pub options: FindOptions,
    pub error: Option<String>,
    pub hits: Vec<Range<usize>>,
    pub current: usize,
    pub(super) result_for: Option<FindRequest>,
    pub open: bool,
    pub gen_id: usize,
    pub search_seq: u64,
    pub search_cancel: Arc<AtomicBool>,
    pub search_task: Option<Task<()>>,
    pub field: Entity<Field>,
}

impl FindBarState {
    pub fn new(cx: &mut Context<Workspace>) -> Self {
        let field = cx.new(|cx| Field::new("", cx).placeholder("在文档中查找（按回车搜索）").plain());
        Self {
            submitted_query: None,
            options: FindOptions::default(),
            error: None,
            hits: Vec::new(),
            current: 0,
            result_for: None,
            open: false,
            gen_id: 0,
            search_seq: 0,
            search_cancel: Arc::new(AtomicBool::new(false)),
            search_task: None,
            field,
        }
    }

    fn cancel_pending(&mut self) {
        self.search_cancel.store(true, Ordering::Relaxed);
        self.search_task.take();
        self.search_seq = self.search_seq.wrapping_add(1);
    }

    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Workspace>) {
        if !self.open {
            self.gen_id += 1;
        }
        self.open = true;
        self.field.update(cx, |f, cx| f.select_all(cx));
        self.field.read(cx).focus().focus(window);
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
    }

    pub fn close(&mut self, cx: &mut Context<Workspace>) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        self.clear_results();
        self.field.update(cx, |f, cx| f.set("", cx));
        true
    }

    pub fn reset(&mut self, cx: &mut Context<Workspace>) {
        self.clear_results();
        self.field.update(cx, |f, cx| f.set("", cx));
    }

    /// 收集实时模式下需要排除搜索命中的非空围栏开/闭行区间（供后台线程过滤）。
    pub fn collect_fenced_skip_lines(
        source_mode: bool,
        syntax: Option<&Markdown>,
    ) -> Vec<Range<usize>> {
        if source_mode {
            return Vec::new();
        }
        let Some(syntax) = syntax else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for block in &syntax.code_blocks {
            if block.fenced && !block.content.is_empty() {
                out.push(block.open_line.clone());
                if let Some(close) = &block.close_line {
                    out.push(close.clone());
                }
            }
        }
        out.sort_unstable_by_key(|r| r.start);
        out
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
            hits.retain(|hit| {
                let idx = fenced_skip_lines.partition_point(|r| r.end <= hit.start);
                !fenced_skip_lines
                    .get(idx)
                    .is_some_and(|r| r.start <= hit.start && hit.start < r.end)
            });
        }
        Ok(hits)
    }

    /// 供后台搜索返回后回填 UI 状态，返回 `(hits, active_hit, first_offset)`。
    pub(super) fn apply_async_result(
        &mut self,
        request: FindRequest,
        result: Result<Vec<Range<usize>>, String>,
    ) -> (Vec<Range<usize>>, Option<usize>, Option<usize>) {
        self.search_task.take();
        self.result_for = Some(request);
        match result {
            Ok(hits) => {
                self.error = None;
                self.hits = hits.clone();
                self.current = 0;
                let active = (!self.hits.is_empty()).then_some(0);
                let first_offset = self.hits.first().map(|h| h.start);
                (hits, active, first_offset)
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

    pub fn render(&self, pane_width: f32, entity: &Entity<Workspace>, cx: &App) -> Option<AnyElement> {
        if !self.open {
            return None;
        }
        let theme = *cx.theme();
        let owner_key = entity.clone();
        let owner_case = entity.clone();
        let owner_word = entity.clone();
        let owner_regex = entity.clone();
        let owner_prev = entity.clone();
        let owner_next = entity.clone();
        let owner_close = entity.clone();

        let has_error = self.error.is_some();
        let count_text = if has_error {
            "正则错误".to_string()
        } else if self.result_for.is_none() {
            String::new()
        } else if self.hits.is_empty() {
            "0/0".to_string()
        } else {
            format!("{}/{}", self.current + 1, self.hits.len())
        };

        let width = (pane_width - 24.).clamp(1., 420.);
        let compact = width < 330.;
        let bar = div()
            .id("find-bar")
            .min_h(px(metrics::FIND_H))
            .w(px(width))
            .when(compact, |el| el.flex_wrap().py(px(5.)))
            .px(px(10.))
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
            .items_center()
            .gap(px(4.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "enter" {
                    let forward = !event.keystroke.modifiers.shift;
                    owner_key.update(cx, |this, cx| {
                        this.submit_or_step_find(forward, window, cx);
                    });
                    cx.stop_propagation();
                } else if event.keystroke.key == "escape" {
                    owner_key.update(cx, |this, cx| this.close_find(window, cx));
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

        Some(
            div()
                .absolute()
                .top(px(10.))
                .right(px(18.))
                .child(anim::fade_slide_in(
                    bar,
                    ("find-anim", self.gen_id),
                    -6.,
                    anim::OVERLAY,
                ))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{FindDocument, FindOptions, FindRequest, TabId};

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
}
