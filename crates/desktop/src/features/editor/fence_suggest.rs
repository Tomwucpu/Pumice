//! Typora 风格围栏语言即时联想浮层（复刻 `emoji_suggest` 架构）。

use std::ops::Range;

use gpui::{prelude::*, *};
use pumice_core::Selection;

use super::{EditorView, code_block::lang_suggestions_with_limit};
use crate::ui::{MenuItem, MenuSurface, theme::Theme};

const MAX_FENCE_SUGGESTIONS: usize = 8;
const POPOVER_MAX_HEIGHT: f32 = 236.0;
const POPOVER_WIDTH: f32 = 200.0;

#[derive(Clone, Debug, Default)]
pub(super) struct FenceSuggestState {
    pub active_line: Option<usize>,
    pub anchor_offset: usize,
    pub line_range: Range<usize>,
    pub info_range: Range<usize>,
    pub open_prefix: String,
    pub body_indent: String,
    pub fence_token: String,
    pub query: String,
    pub items: Vec<&'static str>,
    pub selected: usize,
    pub dismissed_line: Option<usize>,
}

impl FenceSuggestState {
    pub fn is_open(&self) -> bool {
        self.active_line.is_some() && !self.items.is_empty()
    }

    pub fn clear(&mut self) {
        self.active_line = None;
        self.anchor_offset = 0;
        self.line_range = 0..0;
        self.info_range = 0..0;
        self.open_prefix.clear();
        self.body_indent.clear();
        self.fence_token.clear();
        self.query.clear();
        self.items.clear();
        self.selected = 0;
    }
}

pub(super) struct FenceMatch {
    pub line: usize,
    pub anchor_offset: usize,
    pub line_range: Range<usize>,
    pub info_range: Range<usize>,
    pub open_prefix: String,
    pub body_indent: String,
    pub fence_token: String,
    pub query: String,
}

/// 根据待提交围栏行内容与缩进配置，拆分首行开围栏前缀 `open_prefix` 与正文/闭围栏缩进 `body_indent`。
/// 例如 `- ```py` 返回 `("- ", "  ")`，`    ```py` 返回 `("    ", "    ")`。
fn resolve_fence_prefixes(
    line_text: &str,
    fence_start: usize,
    indent_opts: pumice_core::IndentOptions,
) -> Option<(String, String)> {
    let raw_prefix = line_text.get(..fence_start)?;
    if let Some(pre) = pumice_core::parse_prefix(line_text)
        && !pre.marker.is_empty()
        && pre.task.is_none()
        && pre.content <= fence_start
    {
        let open_prefix = line_text[..pre.content].to_owned();
        let body_indent = if indent_opts.size.is_tab() && pre.indent.contains('\t') {
            format!("{}{}\t", pre.quote, pre.indent)
        } else {
            format!(
                "{}{}{}",
                pre.quote,
                pre.indent,
                " ".repeat(pre.marker.len())
            )
        };
        return Some((open_prefix, body_indent));
    }
    Some((raw_prefix.to_owned(), raw_prefix.to_owned()))
}

/// 在给定单行文档上下文中提取围栏语言查询，供实时同步与单测共用。
fn extract_fence_query(
    line_text: &str,
    fence_rel: Range<usize>,
    info_rel: Range<usize>,
    fence_char: char,
    remap_cjk: bool,
    indent_opts: pumice_core::IndentOptions,
) -> Option<(String, String, String, String)> {
    if fence_char == '·' && !remap_cjk {
        return None;
    }
    let (open_prefix, body_indent) = resolve_fence_prefixes(line_text, fence_rel.start, indent_opts)?;
    let raw_fence = line_text.get(fence_rel)?;
    let count = raw_fence.chars().count();
    let norm_char = if fence_char == '·' { '`' } else { fence_char };
    let fence_token: String = std::iter::repeat_n(norm_char, count).collect();
    let info = line_text.get(info_rel)?;
    let query = info.trim();
    if query.is_empty() || query.contains(char::is_whitespace) {
        return None;
    }
    Some((open_prefix, body_indent, fence_token, query.to_owned()))
}

impl EditorView {
    /// 检测当前单光标是否位于待提交围栏行的非空语言查询中（如 ```` ```py ````、`~~~ts`、`···rs`）。
    pub(super) fn detect_fence_query(&self, focused: bool) -> Option<FenceMatch> {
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
        let syntax = self.editor.view_syntax()?;
        let pending = syntax.pending_fence_at(head)?;
        if head < pending.info.start || head > pending.line.end {
            return None;
        }
        let line = doc.line_at(pending.line.start);
        let line_text = doc.slice(pending.line.clone());
        let fence_rel =
            (pending.fence.start - pending.line.start)..(pending.fence.end - pending.line.start);
        let info_rel =
            (pending.info.start - pending.line.start)..(pending.info.end - pending.line.start);
        let (open_prefix, body_indent, fence_token, query) = extract_fence_query(
            &line_text,
            fence_rel,
            info_rel,
            pending.fence_char,
            self.edit_options.remap_cjk_punctuation,
            self.edit_options.indent,
        )?;
        Some(FenceMatch {
            line,
            anchor_offset: pending.info.start,
            line_range: pending.line.clone(),
            info_range: pending.info.clone(),
            open_prefix,
            body_indent,
            fence_token,
            query,
        })
    }

    pub(super) fn sync_fence_suggest(&mut self, focused: bool) -> bool {
        let Some(found) = self.detect_fence_query(focused) else {
            if self.fence_suggest.dismissed_line.is_some() {
                self.fence_suggest.dismissed_line = None;
            }
            self.fence_suggest.clear();
            return false;
        };
        if self.fence_suggest.dismissed_line == Some(found.line) {
            self.fence_suggest.clear();
            return false;
        }
        if self
            .fence_suggest
            .dismissed_line
            .is_some_and(|l| l != found.line)
        {
            self.fence_suggest.dismissed_line = None;
        }
        let items = lang_suggestions_with_limit(&found.query, MAX_FENCE_SUGGESTIONS);
        if items.is_empty() {
            self.fence_suggest.clear();
            return false;
        }
        let same_context = self.fence_suggest.active_line == Some(found.line)
            && self.fence_suggest.query == found.query;
        self.fence_suggest.active_line = Some(found.line);
        self.fence_suggest.anchor_offset = found.anchor_offset;
        self.fence_suggest.line_range = found.line_range;
        self.fence_suggest.info_range = found.info_range;
        self.fence_suggest.open_prefix = found.open_prefix;
        self.fence_suggest.body_indent = found.body_indent;
        self.fence_suggest.fence_token = found.fence_token;
        self.fence_suggest.query = found.query;
        self.fence_suggest.items = items;
        if same_context {
            self.fence_suggest.selected = self
                .fence_suggest
                .selected
                .min(self.fence_suggest.items.len().saturating_sub(1));
        } else {
            self.fence_suggest.selected = 0;
        }
        true
    }

    pub(super) fn move_fence_suggest(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        if !self.sync_fence_suggest(true) || self.fence_suggest.items.is_empty() {
            return false;
        }
        let len = self.fence_suggest.items.len() as isize;
        let next = (self.fence_suggest.selected as isize + delta).rem_euclid(len) as usize;
        self.fence_suggest.selected = next;
        cx.notify();
        true
    }

    /// 提交选中的围栏语言：
    /// - `lock_block == false`（Tab）：仅补全语言名，保持围栏原文可继续编辑或按 Enter；
    /// - `lock_block == true`（Enter / 点击）：原子补全语言名并锁定闭合代码卡片（支持一步撤销）。
    pub(super) fn commit_fence_suggest(
        &mut self,
        index: Option<usize>,
        lock_block: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.sync_fence_suggest(true) {
            return false;
        }
        let idx = index.unwrap_or(self.fence_suggest.selected);
        let Some(&lang) = self.fence_suggest.items.get(idx) else {
            return false;
        };
        let line = self.fence_suggest.active_line;
        let line_range = self.fence_suggest.line_range.clone();
        let info_range = self.fence_suggest.info_range.clone();
        let open_prefix = self.fence_suggest.open_prefix.clone();
        let body_indent = self.fence_suggest.body_indent.clone();
        let fence_token = self.fence_suggest.fence_token.clone();

        if !lang.is_empty() && lang != "plain" {
            self.last_code_lang = Some(lang.to_owned());
        }
        if !lock_block {
            let caret = info_range.start + lang.len();
            self.fence_suggest.clear();
            self.fence_suggest.dismissed_line = line;
            self.replace_with_selection(info_range, lang, Selection::caret(caret), cx);
        } else {
            let nl = self.newline();
            let open = format!("{open_prefix}{fence_token}{lang}");
            let close = format!("{body_indent}{fence_token}");
            let next_non_empty = {
                let doc = &self.editor.doc;
                let cur_line = doc.line_at(line_range.start);
                cur_line + 1 < doc.line_count()
                    && !doc
                        .slice(doc.line_start(cur_line + 1)..doc.line_end(cur_line + 1))
                        .trim()
                        .is_empty()
            };
            let sep_after = if next_non_empty { nl } else { "" };
            let replacement = format!("{open}{nl}{body_indent}{nl}{close}{sep_after}");
            let caret = line_range.start + open.len() + nl.len() + body_indent.len();
            self.fence_suggest.clear();
            self.fence_suggest.dismissed_line = None;
            self.editing_guard_line = None;
            self.replace_with_selection(line_range, &replacement, Selection::caret(caret), cx);
        }
        if let Some(window) = window {
            self.editor.focus.focus(window);
        }
        true
    }

    pub(super) fn dismiss_fence_suggest(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.fence_suggest.is_open() {
            return false;
        }
        self.fence_suggest.dismissed_line = self.fence_suggest.active_line;
        self.fence_suggest.clear();
        cx.notify();
        true
    }

    /// 渲染锚定于围栏后语言起点的围栏语言联想浮层。
    pub(super) fn render_fence_suggest_popover(
        &self,
        anchor_offset: usize,
        items: &[&'static str],
        selected: usize,
        left: f32,
        top: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
    ) -> AnyElement {
        let _ = theme;
        let mut menu = MenuSurface::new(("fence-suggest", anchor_offset))
            .width(POPOVER_WIDTH)
            .gap(2.0);
        for (idx, &lang) in items.iter().enumerate() {
            let owner = entity.clone();
            menu = menu.child(
                MenuItem::new(("fence-suggest-item", idx), lang)
                    .mono()
                    .height(26.0)
                    .selected(idx == selected)
                    .on_click(move |_, window, cx| {
                        owner.update(cx, |this, cx| {
                            this.commit_fence_suggest(Some(idx), true, Some(window), cx);
                        });
                    }),
            );
        }

        let popover = div()
            .id(("fence-suggest-scroll", anchor_offset))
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
}

#[cfg(test)]
mod tests {
    use super::{MAX_FENCE_SUGGESTIONS, extract_fence_query, lang_suggestions_with_limit};

    #[test]
    fn extract_fence_query_supports_ascii_and_cjk_fences() {
        let opts = pumice_core::IndentOptions::default();
        assert_eq!(
            extract_fence_query("```py", 0..3, 3..5, '`', true, opts),
            Some(("".into(), "".into(), "```".into(), "py".into()))
        );
        assert_eq!(
            extract_fence_query("  ~~~ ts", 2..5, 5..8, '~', true, opts),
            Some(("  ".into(), "  ".into(), "~~~".into(), "ts".into()))
        );
        assert_eq!(
            extract_fence_query(
                "···rs",
                0.."···".len(),
                "···".len().."···rs".len(),
                '·',
                true,
                opts,
            ),
            Some(("".into(), "".into(), "```".into(), "rs".into()))
        );
        // 列表项同行 `- ```py` 与深层缩进续行 `    ```rust` 正确拆分首行前缀与正文缩进。
        assert_eq!(
            extract_fence_query("- ```py", 2..5, 5..7, '`', true, opts),
            Some(("- ".into(), "  ".into(), "```".into(), "py".into()))
        );
        assert_eq!(
            extract_fence_query("  1. ```ts", 5..8, 8..10, '`', true, opts),
            Some(("  1. ".into(), "     ".into(), "```".into(), "ts".into()))
        );
        assert_eq!(
            extract_fence_query("    ```rust", 4..7, 7..11, '`', true, opts),
            Some(("    ".into(), "    ".into(), "```".into(), "rust".into()))
        );
        // 关闭中文兼容时 `···` 不触发联想。
        assert!(extract_fence_query("···rs", 0..6, 6..8, '·', false, opts).is_none());
        // 空语言名或带额外空格参数时不弹出。
        assert!(extract_fence_query("```", 0..3, 3..3, '`', true, opts).is_none());
        assert!(extract_fence_query("```rust extra", 0..3, 3..13, '`', true, opts).is_none());
    }

    #[test]
    fn fence_language_suggestions_prioritize_prefix_and_cap_to_eight() {
        let py = lang_suggestions_with_limit("py", MAX_FENCE_SUGGESTIONS);
        assert_eq!(py.first().copied(), Some("python"));

        let s = lang_suggestions_with_limit("s", MAX_FENCE_SUGGESTIONS);
        assert!(s.len() <= MAX_FENCE_SUGGESTIONS);
        assert!(s.first().is_some_and(|lang| lang.starts_with('s')));

        let mm = lang_suggestions_with_limit("mer", MAX_FENCE_SUGGESTIONS);
        assert_eq!(mm, vec!["mermaid"]);

        // 精确匹配 `java` 必须排在 `javascript` 之前；常用别名 `js` 首位命中 `javascript`。
        let java = lang_suggestions_with_limit("java", MAX_FENCE_SUGGESTIONS);
        assert_eq!(java.first().copied(), Some("java"));
        assert_eq!(java.get(1).copied(), Some("javascript"));

        let js = lang_suggestions_with_limit("js", MAX_FENCE_SUGGESTIONS);
        assert_eq!(js.first().copied(), Some("javascript"));
    }
}
