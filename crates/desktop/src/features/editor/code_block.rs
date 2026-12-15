//! 代码块语言选择弹层与快捷复制交互控件。

use std::{ops::Range, time::Duration};

use gpui::{prelude::*, *};
use pumice_core::{Alignment, Selection};

use crate::ui::{
    DeferredPopoverPin, Field, MenuItem, MenuSurface, PopoverAlign, PopoverPlacement,
    actions::{BackTab, Dismiss, Down, Enter, Tab, Up},
    theme::{ActiveTheme, MONO_FONT},
};

pub const COMMON_LANGUAGES: &[&str] = &[
    "rust",
    "python",
    "typescript",
    "diff",
    "javascript",
    "json",
    "toml",
    "yaml",
    "markdown",
    "bash",
    "powershell",
    "sql",
    "go",
    "c",
    "cpp",
    "java",
    "html",
    "css",
    "plain",
];

#[derive(Default)]
pub struct CodeBlockState {
    pub editing_block: Option<usize>,
    pub info_span: Option<Range<usize>>,
    pub lang_field: Option<Entity<Field>>,
    pub suggest_index: usize,
    pub copied_block: Option<usize>,
    pub copied_gen: u64,
    pub copied_timer: Option<Task<()>>,
    pub _lang_sub: Option<Subscription>,
}

impl CodeBlockState {
    pub fn is_editing(&self) -> bool {
        self.editing_block.is_some()
    }

    pub fn is_editing_block(&self, block_start: usize) -> bool {
        self.editing_block == Some(block_start)
    }

    pub fn is_copied(&self, block_start: usize) -> bool {
        self.copied_block == Some(block_start)
    }

    pub fn reset(&mut self) {
        self.editing_block = None;
        self.info_span = None;
        self.lang_field = None;
        self.suggest_index = 0;
        self._lang_sub = None;
    }
}

pub fn lang_suggestions(query: &str) -> Vec<&'static str> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return COMMON_LANGUAGES.iter().copied().take(6).collect();
    }
    let mut prefix = Vec::new();
    let mut contains = Vec::new();
    for &lang in COMMON_LANGUAGES {
        if lang.starts_with(&q) {
            prefix.push(lang);
        } else if lang.contains(&q) {
            contains.push(lang);
        }
    }
    prefix.extend(contains);
    prefix.truncate(6);
    prefix
}

/// 代码块语言编辑与复制所需的宿主编辑器接口。
pub trait CodeBlockHost: Sized + 'static {
    fn code_block_state(&self) -> &CodeBlockState;
    fn code_block_state_mut(&mut self) -> &mut CodeBlockState;
    fn doc_len(&self) -> usize;
    fn slice_doc(&self, range: Range<usize>) -> String;
    fn selection_head(&self) -> usize;
    fn code_block_content_start(&self, block_start: usize) -> Option<usize>;
    fn replace_with_selection(
        &mut self,
        range: Range<usize>,
        text: &str,
        selection: Selection,
        cx: &mut Context<Self>,
    );
    fn update_code_block_language(&mut self, block_start: usize, lang: Option<String>);
    fn leave_table(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn clear_composition(&mut self, cx: &mut Context<Self>);
    fn focus_editor(&self, window: &mut Window);
}

pub fn start_lang_edit<H: CodeBlockHost>(
    host: &mut H,
    block_start: usize,
    info_span: Range<usize>,
    current_lang: &str,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    host.leave_table(window, cx);
    host.clear_composition(cx);
    let theme = *cx.theme();
    let field = cx.new(|cx| {
        Field::new_mono(current_lang, cx)
            .inline_cell(
                px(11.5),
                px(18.),
                FontWeight::NORMAL,
                theme.text.primary,
                Alignment::Left,
                None,
            )
            .placeholder("语言")
    });
    field.update(cx, |field, cx| {
        field.select_all(cx);
        field.focus().focus(window);
    });
    let sub = cx.observe(&field, |this, _, cx| {
        this.code_block_state_mut().suggest_index = 0;
        cx.notify();
    });
    let state = host.code_block_state_mut();
    state.editing_block = Some(block_start);
    state.info_span = Some(info_span);
    state.lang_field = Some(field);
    state.suggest_index = 0;
    state._lang_sub = Some(sub);
    cx.notify();
}

pub fn cancel_lang_edit<H: CodeBlockHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if !host.code_block_state().is_editing() {
        return;
    }
    host.code_block_state_mut().reset();
    host.focus_editor(window);
    cx.notify();
}

pub fn commit_lang_edit<H: CodeBlockHost>(
    host: &mut H,
    chosen: Option<&str>,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let Some(block_start) = host.code_block_state().editing_block else {
        return;
    };
    let Some(info_span) = host.code_block_state().info_span.clone() else {
        cancel_lang_edit(host, window, cx);
        return;
    };
    let raw_text = host
        .code_block_state()
        .lang_field
        .as_ref()
        .map(|f| f.read(cx).text().to_string())
        .unwrap_or_default();
    let next_lang = chosen
        .map(str::to_owned)
        .unwrap_or(raw_text)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_owned();
    let next_lang = if next_lang == "plain" {
        String::new()
    } else {
        next_lang
    };

    host.code_block_state_mut().reset();

    if info_span.end <= host.doc_len() {
        let current = host.slice_doc(info_span.clone());
        let delta = next_lang.len() as isize - (info_span.end - info_span.start) as isize;
        let caret = host
            .code_block_content_start(block_start)
            .map(|start| (start as isize + delta).max(0) as usize)
            .unwrap_or_else(|| host.selection_head());
        if current.trim() != next_lang {
            host.replace_with_selection(info_span, &next_lang, Selection::caret(caret), cx);
            host.update_code_block_language(
                block_start,
                (!next_lang.is_empty()).then_some(next_lang),
            );
        }
    }
    host.focus_editor(window);
    cx.notify();
}

fn move_lang_suggestion<H: CodeBlockHost>(
    host: &mut H,
    delta: isize,
    cx: &mut Context<H>,
) {
    let Some(field) = &host.code_block_state().lang_field else {
        return;
    };
    let suggestions = lang_suggestions(&field.read(cx).text());
    if suggestions.is_empty() {
        return;
    }
    let len = suggestions.len() as isize;
    let next = (host.code_block_state().suggest_index as isize + delta).rem_euclid(len) as usize;
    host.code_block_state_mut().suggest_index = next;
    cx.notify();
}

pub fn copy_code_block<H: CodeBlockHost>(
    host: &mut H,
    block_start: usize,
    body_range: Range<usize>,
    cx: &mut Context<H>,
) {
    if body_range.end <= host.doc_len() {
        cx.write_to_clipboard(ClipboardItem::new_string(host.slice_doc(body_range)));
    }
    let epoch = {
        let state = host.code_block_state_mut();
        state.copied_gen += 1;
        state.copied_block = Some(block_start);
        state.copied_gen
    };
    let timer = cx.spawn(async move |weak, cx| {
        cx.background_executor()
            .timer(Duration::from_millis(1400))
            .await;
        _ = weak.update(cx, |this, cx| {
            let state = this.code_block_state_mut();
            if state.copied_gen == epoch {
                state.copied_block = None;
                cx.notify();
            }
        });
    });
    host.code_block_state_mut().copied_timer = Some(timer);
    cx.notify();
}

pub fn render_lang_control<H: CodeBlockHost>(
    host: &H,
    block_start: usize,
    info_span: Range<usize>,
    language: Option<&str>,
    visible: bool,
    entity: &Entity<H>,
    cx: &App,
) -> AnyElement {
    let theme = *cx.theme();
    let state = host.code_block_state();

    if state.is_editing_block(block_start)
        && let Some(field) = &state.lang_field
    {
        let query = field.read(cx).text().to_owned();
        let suggestions = std::rc::Rc::new(lang_suggestions(&query));
        let active_idx = state.suggest_index.min(suggestions.len().saturating_sub(1));
        let owner = entity.clone();

        let mut menu = MenuSurface::new(("code-lang-menu", block_start))
            .width(136.)
            .padding(4.)
            .radius(7.);
        for (idx, &lang) in suggestions.iter().enumerate() {
            let selected = idx == active_idx;
            let owner_item = owner.clone();
            menu = menu.child(
                MenuItem::new(("code-lang-opt", idx), lang)
                    .mono()
                    .height(24.)
                    .selected(selected)
                    .on_click(move |_, window, cx| {
                        owner_item.update(cx, |this, cx| {
                            commit_lang_edit(this, Some(lang), window, cx);
                        });
                    }),
            );
        }

        let enter_suggestions = suggestions.clone();
        let tab_suggestions = suggestions.clone();
        return div()
            .id(("code-lang-edit", block_start))
            .relative()
            .w(px(110.))
            .key_context("Editor")
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_action({
                let owner = owner.clone();
                move |_: &Up, _, cx| {
                    owner.update(cx, |this, cx| move_lang_suggestion(this, -1, cx));
                }
            })
            .on_action({
                let owner = owner.clone();
                move |_: &Down, _, cx| {
                    owner.update(cx, |this, cx| move_lang_suggestion(this, 1, cx));
                }
            })
            .on_action({
                let owner = owner.clone();
                move |_: &Enter, window, cx| {
                    let chosen = enter_suggestions.get(active_idx).copied().filter(|_| !query.trim().is_empty());
                    owner.update(cx, |this, cx| commit_lang_edit(this, chosen, window, cx));
                }
            })
            .on_action({
                let owner = owner.clone();
                move |_: &Tab, window, cx| {
                    let chosen = tab_suggestions.get(active_idx).copied();
                    owner.update(cx, |this, cx| commit_lang_edit(this, chosen, window, cx));
                }
            })
            .on_action({
                let owner = owner.clone();
                move |_: &BackTab, window, cx| {
                    owner.update(cx, |this, cx| cancel_lang_edit(this, window, cx));
                }
            })
            .on_action(move |_: &Dismiss, window, cx| {
                owner.update(cx, |this, cx| cancel_lang_edit(this, window, cx));
            })
            .child(
                div()
                    .w_full()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(5.))
                    .bg(theme.surfaces.window_bg)
                    .border_1()
                    .border_color(theme.accent.primary)
                    .shadow(theme.shadow_focus_ring())
                    .child(field.clone()),
            )
            .when(!suggestions.is_empty(), |el| {
                el.child(
                    DeferredPopoverPin::new(menu)
                        .fill_anchor()
                        .placement(PopoverPlacement::AutoFlip)
                        .align(PopoverAlign::End)
                        .gap(4.)
                        .bottom_margin(28.)
                        .priority(1),
                )
            })
            .into_any_element();
    }

    let label = language
        .filter(|l| !l.is_empty())
        .map(|l| l.to_owned())
        .unwrap_or_else(|| "选择语言".to_owned());
    let has_lang = language.is_some_and(|l| !l.is_empty());
    let current = language.unwrap_or("").to_owned();
    let owner = entity.clone();

    div()
        .id(("code-lang-pill", block_start))
        .px(px(7.))
        .py(px(2.))
        .rounded(px(4.))
        .bg(theme.surfaces.code_bg)
        .text_size(px(11.5))
        .font_family(MONO_FONT)
        .text_color(if has_lang {
            theme.text.secondary
        } else {
            theme.text.muted
        })
        .cursor_pointer()
        .when(!visible, |el| el.opacity(0.))
        .hover(move |el| el.bg(theme.states.hover).text_color(theme.text.primary))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            let span = info_span.clone();
            let current = current.clone();
            owner.update(cx, |this, cx| {
                start_lang_edit(this, block_start, span, &current, window, cx);
            });
        })
        .child(label)
        .into_any_element()
}

/// 只读语言标签（公式 LaTeX、mermaid），与可编辑语言胶囊保持一致的视觉。
pub fn render_readonly_lang_label(label: &'static str, visible: bool, theme: crate::ui::theme::Theme) -> AnyElement {
    div()
        .px(px(7.))
        .py(px(2.))
        .rounded(px(4.))
        .bg(theme.surfaces.code_bg)
        .text_size(px(11.5))
        .font_family(MONO_FONT)
        .text_color(theme.text.secondary)
        .when(!visible, |el| el.opacity(0.))
        .child(label)
        .into_any_element()
}
