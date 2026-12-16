//! Typora 风格 `:emoji` 光标旁浮动自动补全与内联展开预览交互。

use std::ops::Range;

use gpui::{prelude::*, *};
use pumice_core::{Selection, Style as MarkdownStyle, is_emoji_code_byte, search_emojis};

use super::EditorView;
use crate::ui::{
    MenuItem, MenuSurface,
    theme::{Theme, metrics},
};

const MAX_EMOJI_SUGGESTIONS: usize = 24;
const POPOVER_MAX_HEIGHT: f32 = 236.0;
const POPOVER_WIDTH: f32 = 244.0;

#[derive(Clone, Debug, Default)]
pub(super) struct EmojiSuggestState {
    pub active_colon: Option<usize>,
    pub replace_range: Range<usize>,
    pub query: String,
    pub items: Vec<(&'static str, &'static str)>,
    pub selected: usize,
    pub dismissed_colon: Option<usize>,
}

impl EmojiSuggestState {
    pub fn is_open(&self) -> bool {
        self.active_colon.is_some() && !self.items.is_empty()
    }

    pub fn clear(&mut self) {
        self.active_colon = None;
        self.replace_range = 0..0;
        self.query.clear();
        self.items.clear();
        self.selected = 0;
    }
}

pub(super) struct EmojiMatch {
    pub colon_offset: usize,
    pub replace_range: Range<usize>,
    pub query: String,
}

impl EditorView {
    /// 检测当前单光标处是否存在可触发 `:emoji` 自动联想的输入片段。
    pub(super) fn detect_emoji_query(&self, focused: bool) -> Option<EmojiMatch> {
        if self.editor.source
            || !focused
            || self.editor.composition.is_some()
            || self.table.is_active()
            || self.code_block.is_editing()
        {
            return None;
        }
        let (doc, selection) = self.editor.view();
        if !selection.range().is_empty() {
            return None;
        }
        let head = selection.head;
        let line = doc.line_at(head);
        let line_start = doc.line_start(line);
        let line_end = doc.line_end(line);
        let line_text = doc.slice(line_start..line_end);
        let rel_head = head.checked_sub(line_start)?;
        let prefix = line_text.get(..rel_head)?;

        let code_len = prefix
            .bytes()
            .rev()
            .take_while(|b| is_emoji_code_byte(*b))
            .count();
        if code_len == 0 {
            return None;
        }
        let colon_rel = rel_head - code_len;
        if colon_rel == 0 || prefix.as_bytes()[colon_rel - 1] != b':' {
            return None;
        }
        let colon_rel = colon_rel - 1;
        let colon_abs = line_start + colon_rel;
        let query = &prefix[colon_rel + 1..rel_head];

        if let Some(syntax) = self.editor.view_syntax() {
            if syntax.code_block_at(head).is_some()
                || syntax.html_block_at(head).is_some()
                || syntax.front_matter.as_ref().is_some_and(|r| r.contains(&head))
                || syntax
                    .math
                    .iter()
                    .any(|f| f.range.start <= head && head <= f.range.end)
            {
                return None;
            }
            if syntax.styles_in(colon_abs..head).any(|s| {
                matches!(
                    s.style,
                    MarkdownStyle::Code | MarkdownStyle::Link | MarkdownStyle::Math
                )
            }) {
                return None;
            }
            // 已闭合的 `:emoji:` 末尾紧接字母时，不再把闭合冒号误判为新输入前缀。
            if syntax.emojis.iter().any(|e| e.range.end == colon_abs + 1) {
                return None;
            }
        }

        let tail = &line_text[rel_head..];
        let after_len = tail.bytes().take_while(|b| is_emoji_code_byte(*b)).count();
        let replace_end = if tail[after_len..].starts_with(':') {
            head + after_len + 1
        } else {
            head
        };

        Some(EmojiMatch {
            colon_offset: colon_abs,
            replace_range: colon_abs..replace_end,
            query: query.to_owned(),
        })
    }

    pub(super) fn sync_emoji_suggest(&mut self, focused: bool) -> bool {
        let Some(found) = self.detect_emoji_query(focused) else {
            if self.emoji_suggest.dismissed_colon.is_some() {
                self.emoji_suggest.dismissed_colon = None;
            }
            self.emoji_suggest.clear();
            return false;
        };
        if self.emoji_suggest.dismissed_colon == Some(found.colon_offset) {
            self.emoji_suggest.clear();
            return false;
        }
        if self
            .emoji_suggest
            .dismissed_colon
            .is_some_and(|c| c != found.colon_offset)
        {
            self.emoji_suggest.dismissed_colon = None;
        }
        let items = search_emojis(&found.query, MAX_EMOJI_SUGGESTIONS);
        if items.is_empty() {
            self.emoji_suggest.clear();
            return false;
        }
        let same_context = self.emoji_suggest.active_colon == Some(found.colon_offset)
            && self.emoji_suggest.query == found.query;
        self.emoji_suggest.active_colon = Some(found.colon_offset);
        self.emoji_suggest.replace_range = found.replace_range;
        self.emoji_suggest.query = found.query;
        self.emoji_suggest.items = items;
        if same_context {
            self.emoji_suggest.selected = self
                .emoji_suggest
                .selected
                .min(self.emoji_suggest.items.len().saturating_sub(1));
        } else {
            self.emoji_suggest.selected = 0;
        }
        true
    }

    pub(super) fn move_emoji_suggest(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        if !self.sync_emoji_suggest(true) || self.emoji_suggest.items.is_empty() {
            return false;
        }
        let len = self.emoji_suggest.items.len() as isize;
        let next = (self.emoji_suggest.selected as isize + delta).rem_euclid(len) as usize;
        self.emoji_suggest.selected = next;
        cx.notify();
        true
    }

    pub(super) fn commit_emoji_suggest(
        &mut self,
        index: Option<usize>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.sync_emoji_suggest(true) {
            return false;
        }
        let idx = index.unwrap_or(self.emoji_suggest.selected);
        let Some(&(name, _)) = self.emoji_suggest.items.get(idx) else {
            return false;
        };
        let range = self.emoji_suggest.replace_range.clone();
        let inserted = format!(":{name}:");
        let caret = range.start + inserted.len();
        self.emoji_suggest.clear();
        self.emoji_suggest.dismissed_colon = None;
        self.emoji_edit = None;
        self.replace_with_selection(range, &inserted, Selection::caret(caret), cx);
        if let Some(window) = window {
            self.editor.focus.focus(window);
        }
        true
    }

    pub(super) fn dismiss_emoji_suggest(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.emoji_suggest.is_open() {
            return false;
        }
        self.emoji_suggest.dismissed_colon = self.emoji_suggest.active_colon;
        self.emoji_suggest.clear();
        cx.notify();
        true
    }

    /// 渲染锚定于 `:query` 冒号起点的 Typora 风格浮动候选弹层。
    pub(super) fn render_emoji_suggest_popover(
        &self,
        colon_offset: usize,
        items: &[(&'static str, &'static str)],
        selected: usize,
        left: f32,
        top: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
    ) -> AnyElement {
        let _ = theme;
        let mut menu = MenuSurface::new(("emoji-suggest", colon_offset))
            .width(POPOVER_WIDTH)
            .gap(2.0);
        for (idx, &(name, glyph)) in items.iter().enumerate() {
            let owner = entity.clone();
            menu = menu.child(
                MenuItem::new(("emoji-suggest-item", idx), format!("{glyph}  :{name}:"))
                    .mono()
                    .height(26.0)
                    .selected(idx == selected)
                    .on_click(move |_, window, cx| {
                        owner.update(cx, |this, cx| {
                            this.commit_emoji_suggest(Some(idx), Some(window), cx);
                        });
                    }),
            );
        }

        let popover = div()
            .id(("emoji-suggest-scroll", colon_offset))
            .occlude()
            .max_h(px(POPOVER_MAX_HEIGHT))
            .overflow_y_scroll()
            .rounded(px(8.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(menu);

        div()
            .absolute()
            .top(top)
            .left(px(left))
            .child(deferred(popover).with_priority(2))
            .into_any_element()
    }

    /// 内联展开态 `:shortcode:` 时的紧凑实时图标预览徽标（对齐行内公式浮层样式）。
    pub(super) fn render_inline_emoji_preview(
        offset: usize,
        glyph: &'static str,
        code: &str,
        left: f32,
        top: Pixels,
        content_w: f32,
        theme: Theme,
    ) -> AnyElement {
        let max_w = (content_w - left).max(80.0);
        let preview = div()
            .id(("inline-emoji-preview", offset))
            .occlude()
            .flex()
            .items_center()
            .gap(px(6.))
            .bg(theme.surfaces.panel_bg)
            .border_1()
            .border_color(theme.borders.strong)
            .rounded(px(4.))
            .px(px(8.))
            .py(px(3.))
            .max_w(px(max_w))
            .child(div().text_size(px(metrics::BODY_SIZE)).child(glyph))
            .child(
                div()
                    .font_family(theme.mono())
                    .text_size(px(12.0))
                    .text_color(theme.text.secondary)
                    .child(code.to_owned()),
            );
        div()
            .absolute()
            .top(top)
            .left(px(left))
            .child(deferred(preview).with_priority(1))
            .into_any_element()
    }
}
