//! Typora 风格 `:emoji` 光标旁浮动自动补全与内联展开预览交互。

use std::ops::Range;

use gpui::{prelude::*, *};
use pumice_core::{Selection, Style as MarkdownStyle, is_emoji_code_byte, search_emojis};

use super::{
    EditorView,
    fence_suggest::FenceSuggestState,
    offset::{ShiftRule, shift_option_offset},
};
use crate::ui::{
    DeferredPopoverPin, MenuSurface, PopoverAlign, PopoverPlacement, SmoothScrollHandle,
    VerticalScrollbarStyle, smooth_scroll_box,
    theme::{Theme, metrics},
};

/// 编辑器内行内 Emoji 编辑/补全与围栏语言自动补全的统一状态容器。
#[derive(Default)]
pub(super) struct InlineSuggestState {
    pub(super) emoji_edit: Option<usize>,
    pub(super) emoji_press: Option<Range<usize>>,
    pub(super) emoji: EmojiSuggestState,
    pub(super) fence: FenceSuggestState,
}

impl InlineSuggestState {
    /// 文档替换编辑后按 `StickyLeft` 规则平移 `emoji_edit` 偏移。
    pub(super) fn on_edit(&mut self, range: &Range<usize>, inserted_len: usize) {
        shift_option_offset(&mut self.emoji_edit, range, inserted_len, ShiftRule::StickyLeft);
    }

    /// 失焦、切只读、切源码模式或重载文档时清空全部 Emoji/围栏补全与编辑态。
    pub(super) fn clear_all(&mut self) {
        self.emoji_edit = None;
        self.emoji_press = None;
        self.emoji.clear();
        self.emoji.dismissed_colon = None;
        self.fence.clear();
        self.fence.dismissed_line = None;
    }
}

const MAX_EMOJI_SUGGESTIONS: usize = 24;
const POPOVER_MAX_HEIGHT: f32 = 236.0;
const POPOVER_MIN_WIDTH: f32 = 200.0;
const POPOVER_MAX_WIDTH: f32 = 380.0;
const POPOVER_ITEM_HEIGHT: f32 = 26.0;
const POPOVER_ITEM_GAP: f32 = 2.0;
const POPOVER_MENU_PADDING: f32 = 5.0;
/// 滚动时为右侧紧凑滑动条预留 `2px`，叠加 `MenuSurface` 的 `1px` 边框与 `5px` 内边距后共 `8px`，
/// 与 `VerticalScrollbarStyle::COMPACT_MENU` 的静息/悬停左沿严丝合缝贴齐（`0px` 间隔）。
const POPOVER_SCROLLBAR_RESERVE: f32 = 2.0;
const POPOVER_ITEM_PAD_X: f32 = 8.0;
const EMOJI_SLOT_W: f32 = 18.0;
const EMOJI_SLOT_GAP: f32 = 6.0;

#[derive(Clone, Debug, Default)]
pub(super) struct EmojiSuggestState {
    pub active_colon: Option<usize>,
    pub replace_range: Range<usize>,
    pub query: String,
    pub items: Vec<(&'static str, &'static str)>,
    pub selected: usize,
    pub dismissed_colon: Option<usize>,
    pub scroll: SmoothScrollHandle,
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
        self.reset_scroll();
    }

    pub(super) fn reset_scroll(&self) {
        self.scroll.reset();
        let handle = self.scroll.handle();
        if handle.offset() != point(px(0.), px(0.)) {
            handle.set_offset(point(px(0.), px(0.)));
        }
    }

    pub(super) fn ensure_selected_visible(&self) {
        if self.items.is_empty() {
            return;
        }
        let handle = self.scroll.handle();
        let viewport_h = f32::from(handle.bounds().size.height);
        let max_scroll = f32::from(handle.max_offset().height);
        let current = (-f32::from(handle.offset().y)).clamp(0.0, max_scroll.max(0.0));
        let Some(next) =
            scrolled_offset_for_selection(self.selected, current, viewport_h, max_scroll)
        else {
            return;
        };
        self.scroll.reset();
        handle.set_offset(point(handle.offset().x, -px(next)));
    }
}

/// 计算使选中项完整落入视口所需的目标滚动距离；已在视口内或无溢出时返回 `None`。
fn scrolled_offset_for_selection(
    selected: usize,
    current_scroll: f32,
    viewport_h: f32,
    max_scroll: f32,
) -> Option<f32> {
    if viewport_h <= 0.0 || max_scroll <= 0.5 {
        return None;
    }
    let top = POPOVER_MENU_PADDING
        + selected as f32 * (POPOVER_ITEM_HEIGHT + POPOVER_ITEM_GAP);
    let bottom = top + POPOVER_ITEM_HEIGHT;
    let current = current_scroll.clamp(0.0, max_scroll);
    let next = if top < current {
        top
    } else if bottom > current + viewport_h {
        bottom - viewport_h
    } else {
        return None;
    };
    let next = next.clamp(0.0, max_scroll);
    ((next - current).abs() > 0.01).then_some(next)
}

/// 当前候选数量是否超出浮层最大高度（需要启用滚动与滚动条预留）。
pub(super) fn emoji_popover_scrolls(item_count: usize) -> bool {
    if item_count == 0 {
        return false;
    }
    let content_h = item_count as f32 * POPOVER_ITEM_HEIGHT
        + item_count.saturating_sub(1) as f32 * POPOVER_ITEM_GAP
        + POPOVER_MENU_PADDING * 2.0;
    content_h > POPOVER_MAX_HEIGHT + 0.5
}

fn estimate_emoji_label_width(name: &str) -> f32 {
    const ASCII_W: f32 = 7.5;
    EMOJI_SLOT_W + EMOJI_SLOT_GAP + (name.len() + 2) as f32 * ASCII_W + POPOVER_ITEM_PAD_X * 2.0
}

/// 按当前候选估算浮层总宽（含行内边距、菜单内边距与滚动条预留），clamp 到 [200, 380]。
pub(super) fn emoji_popover_width(items: &[(&'static str, &'static str)]) -> f32 {
    let label_w = items
        .iter()
        .map(|&(name, _)| estimate_emoji_label_width(name))
        .fold(0.0_f32, f32::max);
    let reserve = if emoji_popover_scrolls(items.len()) {
        POPOVER_SCROLLBAR_RESERVE
    } else {
        0.0
    };
    (label_w + POPOVER_MENU_PADDING * 2.0 + reserve)
        .clamp(POPOVER_MIN_WIDTH, POPOVER_MAX_WIDTH)
}

pub(super) struct EmojiMatch {
    pub colon_offset: usize,
    pub replace_range: Range<usize>,
    pub query: String,
}

impl EditorView {
    /// 检测当前单光标处是否存在可触发 `:emoji` 自动联想的输入片段。
    pub(super) fn detect_emoji_query(&self, focused: bool) -> Option<EmojiMatch> {
        if !self.editor_settings.enable_emoji_autocomplete
            || self.editor.source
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
            if self.suggest.emoji.dismissed_colon.is_some() {
                self.suggest.emoji.dismissed_colon = None;
            }
            self.suggest.emoji.clear();
            return false;
        };
        if self.suggest.emoji.dismissed_colon == Some(found.colon_offset) {
            self.suggest.emoji.clear();
            return false;
        }
        if self
            .suggest.emoji
            .dismissed_colon
            .is_some_and(|c| c != found.colon_offset)
        {
            self.suggest.emoji.dismissed_colon = None;
        }
        let items = search_emojis(&found.query, MAX_EMOJI_SUGGESTIONS);
        if items.is_empty() {
            self.suggest.emoji.clear();
            return false;
        }
        let same_context = self.suggest.emoji.active_colon == Some(found.colon_offset)
            && self.suggest.emoji.query == found.query;
        self.suggest.emoji.active_colon = Some(found.colon_offset);
        self.suggest.emoji.replace_range = found.replace_range;
        self.suggest.emoji.query = found.query;
        self.suggest.emoji.items = items;
        if same_context {
            self.suggest.emoji.selected = self
                .suggest.emoji
                .selected
                .min(self.suggest.emoji.items.len().saturating_sub(1));
        } else {
            self.suggest.emoji.selected = 0;
            self.suggest.emoji.reset_scroll();
        }
        true
    }

    pub(super) fn move_emoji_suggest(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        if !self.sync_emoji_suggest(true) || self.suggest.emoji.items.is_empty() {
            return false;
        }
        let len = self.suggest.emoji.items.len() as isize;
        let next = (self.suggest.emoji.selected as isize + delta).rem_euclid(len) as usize;
        self.suggest.emoji.selected = next;
        self.suggest.emoji.ensure_selected_visible();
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
        let idx = index.unwrap_or(self.suggest.emoji.selected);
        let Some(&(name, _)) = self.suggest.emoji.items.get(idx) else {
            return false;
        };
        let range = self.suggest.emoji.replace_range.clone();
        let inserted = format!(":{name}:");
        let caret = range.start + inserted.len();
        self.suggest.emoji.clear();
        self.suggest.emoji.dismissed_colon = None;
        self.suggest.emoji_edit = None;
        self.replace_with_selection(range, &inserted, Selection::caret(caret), cx);
        if let Some(window) = window {
            self.editor.focus.focus(window);
        }
        true
    }

    pub(super) fn dismiss_emoji_suggest(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.suggest.emoji.is_open() {
            return false;
        }
        self.suggest.emoji.dismissed_colon = self.suggest.emoji.active_colon;
        self.suggest.emoji.clear();
        cx.notify();
        true
    }

    /// 渲染锚定于所属文本块的 Typora 风格浮动候选弹层（复用菜单原语 + 视口避让 + 紧凑平滑滚动）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_emoji_suggest_popover(
        &self,
        colon_offset: usize,
        items: &[(&'static str, &'static str)],
        selected: usize,
        left: f32,
        anchor_top: Pixels,
        anchor_height: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
    ) -> AnyElement {
        let scrolls = emoji_popover_scrolls(items.len());
        let width = emoji_popover_width(items);
        let mut rows = div().flex().flex_col().gap(px(POPOVER_ITEM_GAP));
        if scrolls {
            rows = rows.pr(px(POPOVER_SCROLLBAR_RESERVE));
        }
        for (idx, &(name, glyph)) in items.iter().enumerate() {
            let owner = entity.clone();
            let is_selected = idx == selected;
            rows = rows.child(
                div()
                    .id(("emoji-suggest-item", idx))
                    .flex()
                    .items_center()
                    .gap(px(EMOJI_SLOT_GAP))
                    .h(px(POPOVER_ITEM_HEIGHT))
                    .px(px(POPOVER_ITEM_PAD_X))
                    .rounded(px(5.))
                    .text_size(px(12.5))
                    .text_color(if is_selected {
                        theme.text.primary
                    } else {
                        theme.text.secondary
                    })
                    .when(is_selected, |el| el.bg(theme.states.selected))
                    .cursor(CursorStyle::PointingHand)
                    .hover(move |style| {
                        if is_selected {
                            style.bg(theme.states.selected)
                        } else {
                            style.bg(theme.states.hover).text_color(theme.text.primary)
                        }
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        owner.update(cx, |this, cx| {
                            this.commit_emoji_suggest(Some(idx), Some(window), cx);
                        });
                    })
                    .child(
                        div()
                            .w(px(EMOJI_SLOT_W))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .font_family(metrics::EMOJI_FONT)
                            .text_size(px(13.5))
                            .child(glyph),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .font_family(theme.mono())
                            .child(format!(":{name}:")),
                    ),
            );
        }

        let menu = MenuSurface::new(("emoji-suggest", colon_offset))
            .width(width)
            .padding(POPOVER_MENU_PADDING)
            .child(rows);

        let scroll_area = div()
            .id(("emoji-suggest-scroll", colon_offset))
            .w_full()
            .max_h(px(POPOVER_MAX_HEIGHT))
            .overflow_y_scroll()
            .track_scroll(self.suggest.emoji.scroll.handle())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(menu);

        let popover = div()
            .id(("emoji-suggest-popover", colon_offset))
            .relative()
            .w(px(width))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(smooth_scroll_box(scroll_area, &self.suggest.emoji.scroll))
            .child(self.suggest.emoji.scroll.vertical_scrollbar_styled(
                ("emoji-suggest-scrollbar", colon_offset),
                VerticalScrollbarStyle::COMPACT_MENU,
            ));

        div()
            .absolute()
            .top(anchor_top)
            .left(px(left))
            .w(px(1.))
            .h(anchor_height)
            .child(
                DeferredPopoverPin::new(popover)
                    .fill_anchor()
                    .placement(PopoverPlacement::AutoFlip)
                    .align(PopoverAlign::Start)
                    .gap(2.)
                    .bottom_margin(28.),
            )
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
            .child(deferred(crate::ui::elevate_layer(preview)).with_priority(1))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        POPOVER_MAX_HEIGHT, POPOVER_MAX_WIDTH, POPOVER_MENU_PADDING, POPOVER_MIN_WIDTH,
        POPOVER_SCROLLBAR_RESERVE, VerticalScrollbarStyle, emoji_popover_scrolls,
        emoji_popover_width, scrolled_offset_for_selection,
    };

    #[test]
    fn compact_scrollbar_aligns_flush_with_selected_row_in_idle_and_active_states() {
        const POPOVER_BORDER_WIDTH: f32 = 1.0;
        let style = VerticalScrollbarStyle::COMPACT_MENU;
        let row_right_from_outer =
            POPOVER_BORDER_WIDTH + POPOVER_MENU_PADDING + POPOVER_SCROLLBAR_RESERVE;
        assert_eq!(style.idle_left_from_outer_right(), row_right_from_outer);
        assert_eq!(style.active_left_from_outer_right(), row_right_from_outer);
        assert!(style.idle_right_inset + style.idle_width <= style.track_width);
        assert!(style.active_right_inset + style.active_width <= style.track_width);
        assert!(style.track_right + style.active_right_inset > POPOVER_BORDER_WIDTH);
    }

    #[test]
    fn emoji_popover_width_clamps_and_adapts_to_longest_shortcode() {
        let short = emoji_popover_width(&[("smile", "😄"), ("heart", "❤️")]);
        assert_eq!(short, POPOVER_MIN_WIDTH);

        let long_name = "south_georgia_south_sandwich_islands";
        let long = emoji_popover_width(&[(long_name, "🇬🇸")]);
        assert!(long > POPOVER_MIN_WIDTH);
        assert!(long <= POPOVER_MAX_WIDTH);

        let mid = emoji_popover_width(&[("raised_hand_with_fingers_splayed", "🖐️")]);
        assert!(mid > short);
        assert!(long > mid);
    }

    #[test]
    fn emoji_popover_scrolls_only_when_candidates_exceed_max_height() {
        assert!(!emoji_popover_scrolls(0));
        // 8 项：8*26 + 7*2 + 10 = 232px ≤ 236px。
        assert!(!emoji_popover_scrolls(8));
        // 9 项：9*26 + 8*2 + 10 = 260px > 236px。
        assert!(emoji_popover_scrolls(9));
        let overflow_width = emoji_popover_width(&[("smile", "😄"); 9]);
        assert_eq!(overflow_width, POPOVER_MIN_WIDTH);
    }

    #[test]
    fn scrolled_offset_keeps_selected_item_visible() {
        let max_scroll = 680.0 - POPOVER_MAX_HEIGHT;
        assert_eq!(
            scrolled_offset_for_selection(0, 0.0, POPOVER_MAX_HEIGHT, max_scroll),
            None
        );
        let expected = 5.0 + 10.0 * 28.0 + 26.0 - POPOVER_MAX_HEIGHT;
        assert_eq!(
            scrolled_offset_for_selection(10, 0.0, POPOVER_MAX_HEIGHT, max_scroll),
            Some(expected)
        );
        assert_eq!(
            scrolled_offset_for_selection(0, 75.0, POPOVER_MAX_HEIGHT, max_scroll),
            Some(5.0)
        );
        assert_eq!(scrolled_offset_for_selection(10, 0.0, 400.0, 0.0), None);
    }
}
