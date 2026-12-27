//! 编辑器右上角文内查找浮条。

use std::ops::Range;

use gpui::{prelude::*, *};
use pumice_core::{Document, FindOptions, Markdown, find_matches_with};

use super::Workspace;
use crate::ui::{
    Field, IconButton, IconButtonSize, anim, icons,
    theme::{ActiveTheme, metrics},
};

const FIND_LIMIT: usize = 2000;

pub struct FindBarState {
    pub query: String,
    pub submitted_query: Option<String>,
    pub options: FindOptions,
    pub error: Option<String>,
    pub hits: Vec<Range<usize>>,
    pub current: usize,
    pub revision: u64,
    pub open: bool,
    pub gen_id: usize,
    pub field: Entity<Field>,
}

impl FindBarState {
    pub fn new(cx: &mut Context<Workspace>) -> Self {
        let field = cx.new(|cx| Field::new("", cx).placeholder("在文档中查找（按回车搜索）").plain());
        Self {
            query: String::new(),
            submitted_query: None,
            options: FindOptions::default(),
            error: None,
            hits: Vec::new(),
            current: 0,
            revision: 0,
            open: false,
            gen_id: 0,
            field,
        }
    }

    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Workspace>) {
        if !self.open {
            self.gen_id += 1;
        }
        self.open = true;
        self.field.update(cx, |f, cx| f.select_all(cx));
        self.field.read(cx).focus().focus(window);
    }

    pub fn clear_results(&mut self) {
        self.query.clear();
        self.submitted_query = None;
        self.error = None;
        self.hits.clear();
        self.current = 0;
        self.revision = 0;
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

    pub fn recompute(
        &mut self,
        doc: &Document,
        source_mode: bool,
        syntax: Option<&Markdown>,
        force: bool,
    ) -> Option<(Vec<Range<usize>>, Option<usize>, Option<usize>)> {
        if !self.open {
            return None;
        }
        let Some(query) = self.submitted_query.clone() else {
            return None;
        };
        let revision = doc.revision();
        if !force && self.query == query && self.revision == revision {
            return None;
        }
        self.query = query;
        self.revision = revision;
        let mut hits = match find_matches_with(
            &doc.snapshot().to_string(),
            &self.query,
            self.options,
            FIND_LIMIT,
        ) {
            Ok(hits) => {
                self.error = None;
                hits
            }
            Err(err) => {
                self.error = Some(err);
                self.hits.clear();
                self.current = 0;
                return Some((Vec::new(), None, None));
            }
        };
        if !source_mode && let Some(syntax) = syntax {
            hits.retain(|hit| {
                !syntax.code_blocks.iter().any(|block| {
                    block.fenced
                        && (!block.content.is_empty() && block.open_line.contains(&hit.start)
                            || block
                                .close_line
                                .as_ref()
                                .is_some_and(|c| !block.content.is_empty() && c.contains(&hit.start)))
                })
            });
        }
        self.hits = hits.clone();
        self.current = 0;
        let active = (!self.hits.is_empty()).then_some(0);
        let first_offset = self.hits.first().map(|h| h.start);
        Some((hits, active, first_offset))
    }

    pub fn step(&mut self, forward: bool) -> Option<(usize, usize)> {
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
        } else if self.submitted_query.is_none() {
            String::new()
        } else if self.hits.is_empty() {
            "0/0".to_string()
        } else {
            format!("{}/{}", self.current + 1, self.hits.len())
        };

        let width = (pane_width - 24.).clamp(1., 420.);
        let compact = width < 305.;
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
            .child(icons::icon(icons::SEARCH, 13.5, theme.text.muted))
            .child(div().flex_1().min_w(px(60.)).child(self.field.clone()))
            .child(
                IconButton::new("find-opt-case", icons::CASE_SENSITIVE)
                    .size(IconButtonSize::Xs)
                    .icon_size(12.5)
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
                    .size(IconButtonSize::Xs)
                    .icon_size(12.5)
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
                    .size(IconButtonSize::Xs)
                    .icon_size(12.5)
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
                    .size(IconButtonSize::Xs)
                    .disabled(self.hits.is_empty())
                    .tooltip("上一个 (Shift+Enter)")
                    .on_click(move |_, window, cx| {
                        owner_prev.update(cx, |this, cx| this.find_step(false, window, cx));
                    }),
            )
            .child(
                IconButton::new("find-next", icons::ARROW_DOWN)
                    .size(IconButtonSize::Xs)
                    .disabled(self.hits.is_empty())
                    .tooltip("下一个 (Enter)")
                    .on_click(move |_, window, cx| {
                        owner_next.update(cx, |this, cx| this.find_step(true, window, cx));
                    }),
            )
            .child(
                IconButton::new("find-close", icons::CLOSE)
                    .size(IconButtonSize::Xs)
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
