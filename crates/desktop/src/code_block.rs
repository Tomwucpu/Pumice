use std::{ops::Range, time::Duration};

use gpui::{prelude::*, *};
use pumice_core::{Alignment, Selection};

use crate::{
    editor::{BackTab, Dismiss, Down, Enter, Tab, Up},
    field::Field,
    theme::{Theme, metrics},
    workspace::Workspace,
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
    /// 正在编辑语言的代码块起点偏移（`CodeBlock::range.start`）。
    editing_block: Option<usize>,
    /// 正在替换的开围栏语言字节区间。
    info_span: Option<Range<usize>>,
    /// 编辑语言时复用的单行等宽输入框。
    lang_field: Option<Entity<Field>>,
    /// 候选列表当前高亮下标。
    suggest_index: usize,
    /// 最近一次点击复制的代码块起点，用于显示短暂「已复制」状态。
    copied_block: Option<usize>,
    copied_gen: u64,
    copied_timer: Option<Task<()>>,
    _lang_sub: Option<Subscription>,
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

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Workspace>) {
        if let Some(field) = &self.lang_field {
            field.update(cx, |field, cx| field.set_theme(theme, cx));
        }
    }

    pub fn reset(&mut self) {
        self.editing_block = None;
        self.info_span = None;
        self.lang_field = None;
        self.suggest_index = 0;
        self.copied_block = None;
        self.copied_timer = None;
        self._lang_sub = None;
    }
}

/// 右下角语言候选浮层锚点：使用 deferred 层脱离虚拟列表裁剪，并在视口底部空间不足时向上翻转。
struct LangPopupPin {
    child: Option<AnyElement>,
}

impl LangPopupPin {
    fn new(child: impl IntoElement) -> Self {
        Self {
            child: Some(child.into_any_element()),
        }
    }
}

impl Element for LangPopupPin {
    type RequestLayoutState = LayoutId;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let child_layout = self.child.as_mut().unwrap().request_layout(window, cx);
        let style = Style {
            position: Position::Absolute,
            ..Style::default()
        };
        let layout_id = window.request_layout(style, [child_layout], cx);
        (layout_id, child_layout)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _: &mut App,
    ) {
        let Some(child) = self.child.take() else {
            return;
        };
        let child_bounds = window.layout_bounds(*child_layout);
        let viewport = window.viewport_size();
        let top_limit = px(metrics::TITLEBAR_H + 8.);
        let bottom_limit = (viewport.height - px(metrics::STATUSBAR_H + 8.)).max(top_limit);
        let right_limit = (viewport.width - px(10.)).max(px(10.));

        let mut desired_x = (bounds.origin.x - child_bounds.size.width).max(px(8.));
        if desired_x + child_bounds.size.width > right_limit {
            desired_x = (right_limit - child_bounds.size.width).max(px(8.));
        }

        let below_y = bounds.origin.y + px(4.);
        let mut desired_y = if below_y + child_bounds.size.height <= bottom_limit {
            below_y
        } else {
            (bounds.origin.y - px(20.) - child_bounds.size.height - px(4.)).max(top_limit)
        };
        if desired_y + child_bounds.size.height > bottom_limit {
            desired_y = (bottom_limit - child_bounds.size.height).max(top_limit);
        }

        let offset = point(desired_x.round(), desired_y.round());
        window.defer_draw(
            child,
            offset - child_bounds.origin + window.element_offset(),
            3,
        );
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

impl IntoElement for LangPopupPin {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

pub fn lang_suggestions(query: &str) -> Vec<&'static str> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return COMMON_LANGUAGES.iter().take(6).copied().collect();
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

impl Workspace {
    pub fn start_lang_edit(
        &mut self,
        block_start: usize,
        info_span: Range<usize>,
        current_lang: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.grid_leave(window, cx);
        self.clear_composition(cx);
        let theme = self.theme;
        let field = cx.new(|cx| {
            Field::new_mono(current_lang, theme, cx)
                .inline_cell(
                    px(11.5),
                    px(18.),
                    FontWeight::NORMAL,
                    theme.text,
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
            this.code_block.suggest_index = 0;
            cx.notify();
        });
        self.code_block.editing_block = Some(block_start);
        self.code_block.info_span = Some(info_span);
        self.code_block.lang_field = Some(field);
        self.code_block.suggest_index = 0;
        self.code_block._lang_sub = Some(sub);
        cx.notify();
    }

    pub fn cancel_lang_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.code_block.is_editing() {
            return;
        }
        self.code_block.editing_block = None;
        self.code_block.info_span = None;
        self.code_block.lang_field = None;
        self.code_block.suggest_index = 0;
        self.code_block._lang_sub = None;
        self.editor.focus.focus(window);
        cx.notify();
    }

    pub fn commit_lang_edit(
        &mut self,
        chosen: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(block_start) = self.code_block.editing_block else {
            return;
        };
        let Some(info_span) = self.code_block.info_span.clone() else {
            self.cancel_lang_edit(window, cx);
            return;
        };
        let raw_text = self
            .code_block
            .lang_field
            .as_ref()
            .map(|f| f.read(cx).text())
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

        self.code_block.editing_block = None;
        self.code_block.info_span = None;
        self.code_block.lang_field = None;
        self.code_block.suggest_index = 0;
        self.code_block._lang_sub = None;

        if info_span.end <= self.editor.doc.len() {
            let current = self.editor.doc.slice(info_span.clone());
            let delta = next_lang.len() as isize - (info_span.end - info_span.start) as isize;
            let caret = self
                .editor
                .analysis()
                .and_then(|syntax| {
                    syntax
                        .code_blocks
                        .iter()
                        .find(|b| b.range.start == block_start)
                })
                .map(|block| (block.content.start as isize + delta).max(0) as usize)
                .unwrap_or(self.editor.selection.head);
            if current.trim() != next_lang {
                self.replace_with_selection(info_span, &next_lang, Selection::caret(caret), cx);
                if let Some(block) = self
                    .editor
                    .parsed
                    .code_blocks
                    .iter_mut()
                    .find(|b| b.range.start == block_start)
                {
                    block.language = (!next_lang.is_empty()).then_some(next_lang);
                }
            }
        }
        self.editor.focus.focus(window);
        cx.notify();
    }

    fn move_lang_suggestion(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(field) = &self.code_block.lang_field else {
            return;
        };
        let suggestions = lang_suggestions(&field.read(cx).text());
        if suggestions.is_empty() {
            return;
        }
        let len = suggestions.len() as isize;
        self.code_block.suggest_index =
            (self.code_block.suggest_index as isize + delta).rem_euclid(len) as usize;
        cx.notify();
    }

    pub fn copy_code_block(
        &mut self,
        block_start: usize,
        body_range: Range<usize>,
        cx: &mut Context<Self>,
    ) {
        if body_range.end <= self.editor.doc.len() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.editor.doc.slice(body_range)));
        }
        self.code_block.copied_gen += 1;
        let epoch = self.code_block.copied_gen;
        self.code_block.copied_block = Some(block_start);
        self.code_block.copied_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1400))
                .await;
            _ = weak.update(cx, |this, cx| {
                if this.code_block.copied_gen == epoch {
                    this.code_block.copied_block = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    pub fn render_lang_control(
        &self,
        block_start: usize,
        info_span: Range<usize>,
        language: Option<&str>,
        hovered: bool,
        caret_inside: bool,
        entity: &Entity<Self>,
        cx: &App,
    ) -> AnyElement {
        let theme = self.theme;
        if self.code_block.is_editing_block(block_start)
            && let Some(field) = &self.code_block.lang_field
        {
            let query = field.read(cx).text();
            let suggestions = lang_suggestions(&query);
            let active_idx = self
                .code_block
                .suggest_index
                .min(suggestions.len().saturating_sub(1));
            let owner = entity.clone();

            let mut popup = div()
                .w(px(136.))
                .py(px(4.))
                .rounded(px(6.))
                .border_1()
                .border_color(theme.border_strong)
                .bg(theme.panel_bg)
                .shadow(vec![BoxShadow {
                    color: theme.shadow.into(),
                    offset: point(px(0.), px(6.)),
                    blur_radius: px(16.),
                    spread_radius: px(0.),
                }]);
            for (idx, lang) in suggestions.iter().enumerate() {
                let selected = idx == active_idx;
                let lang_value = *lang;
                let item_owner = entity.clone();
                popup = popup.child(
                    div()
                        .id(("code-lang-item", idx))
                        .px(px(10.))
                        .py(px(4.))
                        .mx(px(4.))
                        .rounded(px(4.))
                        .text_size(px(12.))
                        .font_family(theme.mono())
                        .cursor_pointer()
                        .when(selected, |el| el.bg(theme.selected).text_color(theme.text))
                        .when(!selected, |el| {
                            el.text_color(theme.text_2)
                                .hover(|el| el.bg(theme.hover).text_color(theme.text))
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            item_owner.update(cx, |this, cx| {
                                this.commit_lang_edit(Some(lang_value), window, cx);
                            });
                        })
                        .child(*lang),
                );
            }

            let commit_list = suggestions.clone();
            let enter_list = suggestions.clone();
            return div()
                .id(("code-lang-editor", block_start))
                .relative()
                .flex()
                .items_center()
                .w(px(116.))
                .h(px(20.))
                .px(px(6.))
                .rounded(px(4.))
                .border_1()
                .border_color(theme.accent)
                .bg(theme.window_bg)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_action({
                    let owner = owner.clone();
                    move |_: &Up, _, cx| {
                        owner.update(cx, |this, cx| this.move_lang_suggestion(-1, cx));
                    }
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &Down, _, cx| {
                        owner.update(cx, |this, cx| this.move_lang_suggestion(1, cx));
                    }
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &Enter, window, cx| {
                        let chosen = enter_list.get(active_idx).copied();
                        owner.update(cx, |this, cx| {
                            let typed = this
                                .code_block
                                .lang_field
                                .as_ref()
                                .map(|f| f.read(cx).text())
                                .unwrap_or_default();
                            let picked = if typed.trim().is_empty() {
                                None
                            } else {
                                chosen
                            };
                            this.commit_lang_edit(picked, window, cx);
                        });
                    }
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &Tab, window, cx| {
                        let chosen = commit_list.get(active_idx).copied();
                        owner.update(cx, |this, cx| {
                            this.commit_lang_edit(chosen, window, cx);
                        });
                    }
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &BackTab, window, cx| {
                        owner.update(cx, |this, cx| this.cancel_lang_edit(window, cx));
                    }
                })
                .on_action(move |_: &Dismiss, window, cx| {
                    owner.update(cx, |this, cx| this.cancel_lang_edit(window, cx));
                })
                .child(field.clone())
                .when(!suggestions.is_empty(), |el| {
                    el.child(
                        div()
                            .absolute()
                            .bottom_0()
                            .right_0()
                            .size_0()
                            .child(LangPopupPin::new(popup)),
                    )
                })
                .into_any_element();
        }

        let label = language
            .filter(|l| !l.is_empty())
            .map(|l| l.to_owned())
            .unwrap_or_else(|| "选择语言".to_owned());
        let has_lang = language.is_some_and(|l| !l.is_empty());
        let visible = has_lang || hovered || caret_inside;
        let current = language.unwrap_or("").to_owned();
        let owner = entity.clone();

        div()
            .id(("code-lang-pill", block_start))
            .px(px(7.))
            .py(px(1.))
            .rounded(px(4.))
            .text_size(px(11.5))
            .font_family(theme.mono())
            .text_color(if has_lang { theme.text_2 } else { theme.text_3 })
            .cursor_pointer()
            .when(!visible, |el| el.opacity(0.))
            .hover(|el| el.bg(theme.hover).text_color(theme.text))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                let span = info_span.clone();
                let current = current.clone();
                owner.update(cx, |this, cx| {
                    this.start_lang_edit(block_start, span, &current, window, cx);
                });
            })
            .child(label)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::lang_suggestions;

    #[test]
    fn suggestions_prioritize_prefix_and_cap_results() {
        let empty = lang_suggestions("");
        assert_eq!(empty.len(), 6);
        assert_eq!(empty[0], "rust");

        let py = lang_suggestions("PY");
        assert_eq!(py[0], "python");

        let script = lang_suggestions("script");
        assert_eq!(script, vec!["typescript", "javascript"]);
    }
}
