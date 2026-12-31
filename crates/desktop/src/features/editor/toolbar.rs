//! 编辑器浮动工具栏语义快照与快捷格式化/剪贴板转发命令。

use std::ops::Range;

use gpui::*;
use pumice_core::{AlertKind, BlockKind, Markdown, MathKind, Style as MarkdownStyle, parse_prefix};

use super::EditorView;
use crate::features::table;

/// 编辑器工具栏所需的当前块语义种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarBlockKind {
    Paragraph,
    Heading(u8),
    Table,
    Code,
    Math,
    Alert(AlertKind),
    Rule,
}

impl ToolbarBlockKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Paragraph => "段落",
            Self::Heading(1) => "一级标题",
            Self::Heading(2) => "二级标题",
            Self::Heading(3) => "三级标题",
            Self::Heading(4) => "四级标题",
            Self::Heading(5) => "五级标题",
            Self::Heading(_) => "六级标题",
            Self::Table => "表格",
            Self::Code => "代码块",
            Self::Math => "公式块",
            Self::Alert(AlertKind::Note) => "提醒内容",
            Self::Alert(AlertKind::Tip) => "建议内容",
            Self::Alert(AlertKind::Important) => "重要内容",
            Self::Alert(AlertKind::Warning) => "警告内容",
            Self::Alert(AlertKind::Caution) => "注意内容",
            Self::Rule => "水平分割线",
        }
    }
}

/// 编辑器工具栏所需的当前列表种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarListKind {
    Ordered,
    Unordered,
    Task,
}

/// 编辑器浮动工具栏只读状态快照（由当前选区与语法树 O(log N) 计算）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditorToolbarSnapshot {
    pub block: ToolbarBlockKind,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub code: bool,
    pub strike: bool,
    pub highlight: bool,
    pub superscript: bool,
    pub subscript: bool,
    pub link: bool,
    pub quote: bool,
    pub list: Option<ToolbarListKind>,
    pub source: bool,
    pub readonly: bool,
    pub in_table: bool,
    pub in_hr: bool,
    pub in_indented_code: bool,
    pub in_front_matter: bool,
    pub in_footnote_or_link_def: bool,
    pub can_cut: bool,
    pub can_copy: bool,
    pub inline_disabled: bool,
    pub block_disabled: bool,
}

impl Default for EditorToolbarSnapshot {
    fn default() -> Self {
        Self {
            block: ToolbarBlockKind::Paragraph,
            bold: false,
            italic: false,
            underline: false,
            code: false,
            strike: false,
            highlight: false,
            superscript: false,
            subscript: false,
            link: false,
            quote: false,
            list: None,
            source: false,
            readonly: false,
            in_table: false,
            in_hr: false,
            in_indented_code: false,
            in_front_matter: false,
            in_footnote_or_link_def: false,
            can_cut: false,
            can_copy: false,
            inline_disabled: false,
            block_disabled: false,
        }
    }
}

/// O(log N) 零拷贝判断光标是否落在文档块级范围内，语义与 `pumice_core::span_contains_caret` 一致。
pub(super) fn doc_span_contains_caret(
    doc: &pumice_core::Document,
    span: &Range<usize>,
    at: usize,
) -> bool {
    if span.is_empty() {
        return at == span.start;
    }
    let ends_nl = span.end <= doc.len() && doc.rope().byte(span.end - 1) == b'\n';
    if ends_nl {
        span.start <= at && at < span.end
    } else {
        span.start <= at && at <= span.end
    }
}

/// 按起点有序的区间表二分探测是否包含光标偏移 `at`（O(log N)）。
fn sorted_span_contains_caret<'a, T>(
    doc: &pumice_core::Document,
    items: &'a [T],
    at: usize,
    range_of: impl Fn(&T) -> &Range<usize>,
) -> Option<&'a T> {
    let idx = items.partition_point(|item| range_of(item).start <= at);
    if idx == 0 {
        return None;
    }
    let item = &items[idx - 1];
    doc_span_contains_caret(doc, range_of(item), at).then_some(item)
}

/// 在 `md.blocks` 中按行定位包含 `at` 的指定块种类（利用 `blocks_at_line` 的 O(log N) 剪枝）。
fn block_of_kind_at<'a>(
    doc: &pumice_core::Document,
    md: &'a Markdown,
    at: usize,
    kind: BlockKind,
) -> Option<&'a pumice_core::Block> {
    let line = doc.line_at(at.min(doc.len()));
    md.blocks_at_line(line)
        .into_iter()
        .find(|b| b.kind == kind && doc_span_contains_caret(doc, &b.range, at))
}

/// O(log N) 判断光标是否落在字面块（代码块、公式块、HTML 块、Front Matter）或水平分割线内。
fn doc_is_in_literal_or_hr(doc: &pumice_core::Document, md: &Markdown, at: usize) -> bool {
    sorted_span_contains_caret(doc, &md.code_blocks, at, |cb| &cb.range).is_some()
        || sorted_span_contains_caret(doc, &md.math, at, |m| &m.range)
            .is_some_and(|m| m.kind == MathKind::Display)
        || sorted_span_contains_caret(doc, &md.html_blocks, at, |hb| &hb.range).is_some()
        || md
            .front_matter
            .as_ref()
            .is_some_and(|r| doc_span_contains_caret(doc, r, at))
        || block_of_kind_at(doc, md, at, BlockKind::Rule).is_some()
}

impl EditorView {
    /// 供底部浮动工具栏读取当前光标处的块类型与行内/块级激活态（兼容实时/源码/表格态）。
    pub fn toolbar_snapshot(&self, _cx: &App) -> EditorToolbarSnapshot {
        let (doc, sel) = self.editor.view();
        let cache_key = super::state::ToolbarCacheKey {
            doc_revision: self.editor.doc.revision(),
            parsed_revision: self.editor.parsed_revision,
            generation: self.editor.generation,
            selection: sel,
            source: self.editor.source,
            readonly: self.readonly,
            table_selected_start: self.table.selected.as_ref().map(|s| s.start),
            line_wise_copy_cut: self.editor_settings.line_wise_copy_cut,
            composing: self.editor.composition.is_some(),
        };
        if let Some((key, cached)) = *self.editor.toolbar_cache.borrow()
            && key == cache_key
            && !cache_key.composing
        {
            return cached;
        }

        let selected = sel.range();
        let at = selected.start.min(doc.len());
        let end = selected.end.min(doc.len());
        let line = doc.line_at(at);
        let line_start = doc.line_start(line);
        let line_end = doc.line_end(line);
        let line_text = doc.slice(line_start..line_end);

        let mut snap = EditorToolbarSnapshot {
            source: self.editor.source,
            readonly: self.readonly,
            can_cut: !self.readonly
                && (!selected.is_empty() || self.editor_settings.line_wise_copy_cut),
            can_copy: !selected.is_empty() || self.editor_settings.line_wise_copy_cut,
            ..Default::default()
        };

        if !self.editor.source && self.table.selected.is_some() {
            snap.block = ToolbarBlockKind::Table;
            snap.in_table = true;
            snap.block_disabled = true;
            snap.can_copy = true;
            if let Some(md) = self.editor.view_syntax() {
                let spans = if at == end {
                    md.inline_spans_strictly_at(at)
                } else {
                    md.inline_spans_enclosing(at, end - 1, true)
                };
                for span in spans {
                    match span.kind {
                        MarkdownStyle::Strong => snap.bold = true,
                        MarkdownStyle::Emphasis => snap.italic = true,
                        MarkdownStyle::Underline => snap.underline = true,
                        MarkdownStyle::Code => snap.code = true,
                        MarkdownStyle::Strike => snap.strike = true,
                        MarkdownStyle::Highlight => snap.highlight = true,
                        MarkdownStyle::Superscript => snap.superscript = true,
                        MarkdownStyle::Subscript => snap.subscript = true,
                        MarkdownStyle::Link => snap.link = true,
                        _ => {}
                    }
                }
                if !snap.link
                    && md.links.iter().any(|l| {
                        if at == end {
                            l.range.start < at && at < l.range.end
                        } else {
                            l.range.start <= at && end <= l.range.end
                        }
                    })
                {
                    snap.link = true;
                }
            }
            if !cache_key.composing {
                *self.editor.toolbar_cache.borrow_mut() = Some((cache_key, snap));
            }
            return snap;
        }

        let syntax = self.editor.view_syntax();
        let mut inside_literal_or_hr = false;
        if let Some(md) = syntax {
            let end_probe = if end > at { end - 1 } else { at };
            snap.in_front_matter = md
                .front_matter
                .as_ref()
                .is_some_and(|r| {
                    doc_span_contains_caret(doc, r, at)
                        || (end > at && doc_span_contains_caret(doc, r, end_probe))
                });
            snap.in_footnote_or_link_def =
                sorted_span_contains_caret(doc, &md.footnote_defs, at, |d| &d.range).is_some()
                    || sorted_span_contains_caret(doc, &md.link_defs, at, |d| &d.range).is_some()
                    || (end > at
                        && (sorted_span_contains_caret(doc, &md.footnote_defs, end_probe, |d| &d.range)
                            .is_some()
                            || sorted_span_contains_caret(doc, &md.link_defs, end_probe, |d| &d.range)
                                .is_some()));

            inside_literal_or_hr = doc_is_in_literal_or_hr(doc, md, at)
                || (end > at && doc_is_in_literal_or_hr(doc, md, end_probe));
            if !inside_literal_or_hr {
                let spans = if at == end {
                    md.inline_spans_strictly_at(at)
                } else {
                    md.inline_spans_enclosing(at, end - 1, true)
                };
                for span in spans {
                    match span.kind {
                        MarkdownStyle::Strong => snap.bold = true,
                        MarkdownStyle::Emphasis => snap.italic = true,
                        MarkdownStyle::Underline => snap.underline = true,
                        MarkdownStyle::Code => snap.code = true,
                        MarkdownStyle::Strike => snap.strike = true,
                        MarkdownStyle::Highlight => snap.highlight = true,
                        MarkdownStyle::Superscript => snap.superscript = true,
                        MarkdownStyle::Subscript => snap.subscript = true,
                        MarkdownStyle::Link => snap.link = true,
                        _ => {}
                    }
                }
                if !snap.link
                    && md.links.iter().any(|l| {
                        if at == end {
                            l.range.start < at && at < l.range.end
                        } else {
                            l.range.start <= at && end <= l.range.end
                        }
                    })
                {
                    snap.link = true;
                }
            }

            if let Some(cb) = sorted_span_contains_caret(doc, &md.code_blocks, at, |cb| &cb.range) {
                snap.block = ToolbarBlockKind::Code;
                snap.in_indented_code = !cb.fenced;
                snap.can_copy = true;
            } else if sorted_span_contains_caret(doc, &md.math, at, |m| &m.range)
                .is_some_and(|m| m.kind == MathKind::Display)
            {
                snap.block = ToolbarBlockKind::Math;
                snap.can_copy = true;
            } else if sorted_span_contains_caret(doc, &md.tables, at, |t| t).is_some() {
                snap.block = ToolbarBlockKind::Table;
                snap.in_table = true;
                snap.block_disabled = true;
                snap.can_copy = true;
            } else if let Some(h) =
                sorted_span_contains_caret(doc, &md.headings, at, |h| &h.range)
            {
                snap.block = ToolbarBlockKind::Heading(h.level);
            } else if block_of_kind_at(doc, md, at, BlockKind::Rule).is_some() {
                snap.block = ToolbarBlockKind::Rule;
                snap.in_hr = true;
                snap.can_copy = true;
            }

            // 仅在非字面块内检查引用块与 GFM Alert 警告块。
            if !inside_literal_or_hr
                && let Some(qb) = block_of_kind_at(doc, md, at, BlockKind::Quote)
            {
                snap.quote = true;
                if let Some(alert) = md.alert_for_quote(qb.range.start)
                    && snap.block == ToolbarBlockKind::Paragraph
                {
                    snap.block = ToolbarBlockKind::Alert(alert.kind);
                }
            }
        } else {
            // 超大文档兜底：按行首语法识别标题。
            let hashes = line_text.bytes().take_while(|&b| b == b'#').count();
            if (1..=6).contains(&hashes) && line_text.as_bytes().get(hashes) == Some(&b' ') {
                snap.block = ToolbarBlockKind::Heading(hashes as u8);
            }
        }

        snap.inline_disabled = inside_literal_or_hr;
        if inside_literal_or_hr {
            snap.block_disabled = true;
        }

        if !inside_literal_or_hr
            && !snap.in_table
            && let Some(pre) = parse_prefix(&line_text)
        {
            if !pre.quote.is_empty() {
                snap.quote = true;
            }
            if !pre.marker.is_empty() {
                let body = &line_text[pre.content..];
                let is_task = !pre.ordered
                    && (body.starts_with("[ ] ")
                        || body.starts_with("[x] ")
                        || body.starts_with("[X] ")
                        || matches!(body, "[ ]" | "[x]" | "[X]"));
                snap.list = Some(if pre.ordered {
                    ToolbarListKind::Ordered
                } else if is_task {
                    ToolbarListKind::Task
                } else {
                    ToolbarListKind::Unordered
                });
            }
        }

        // 多段落列表项的续行段：向上反查所属列表项标记，保证列表按钮高亮与缩进菜单可用。
        if !inside_literal_or_hr
            && !snap.in_table
            && snap.list.is_none()
            && let Some(md) = syntax
            && let Some(mark) = md.item_mark_at(at)
        {
            let ml = doc.line_at(mark.item.start);
            let mls = doc.line_start(ml);
            let mle = doc.line_end(ml);
            let m_text = doc.slice(mls..mle);
            if let Some(pre) = parse_prefix(&m_text)
                && !pre.marker.is_empty()
            {
                let body = &m_text[pre.content..];
                let is_task = !pre.ordered
                    && (body.starts_with("[ ] ")
                        || body.starts_with("[x] ")
                        || body.starts_with("[X] ")
                        || matches!(body, "[ ]" | "[x]" | "[X]"));
                snap.list = Some(if pre.ordered {
                    ToolbarListKind::Ordered
                } else if is_task {
                    ToolbarListKind::Task
                } else {
                    ToolbarListKind::Unordered
                });
            }
        }

        if !cache_key.composing {
            *self.editor.toolbar_cache.borrow_mut() = Some((cache_key, snap));
        }
        snap
    }

    pub fn insert_math_block_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_toolbar_format(pumice_core::FormatCmd::MathBlock, window, cx);
    }

    pub fn insert_code_block_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_toolbar_format(pumice_core::FormatCmd::CodeFence, window, cx);
    }

    pub fn insert_table_with_size_cmd(
        &mut self,
        rows: usize,
        cols: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_toolbar_format(
            pumice_core::FormatCmd::TableWithSize { rows, cols },
            window,
            cx,
        );
    }

    pub fn copy_selection_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_with_mode(table::TableCopyMode::Default, window, cx);
    }

    pub fn copy_as_markdown_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_with_mode(table::TableCopyMode::Markdown, window, cx);
    }

    pub fn copy_as_html_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_with_mode(table::TableCopyMode::Html, window, cx);
    }

    pub fn copy_plain_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_with_mode(table::TableCopyMode::Plain, window, cx);
    }

    pub fn paste_clipboard_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.paste_from_toolbar(false, window, cx);
    }

    pub fn paste_as_plain_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.paste_from_toolbar(true, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{doc_is_in_literal_or_hr, doc_span_contains_caret};
    use pumice_core::{Document, Markdown, MarkdownOptions};

    #[test]
    fn doc_span_contains_caret_handles_multibyte_utf8_and_trailing_newline() {
        // 含中文末尾无换行符：验证零拷贝字节访问不会在多字节字符边界 panic。
        let text = "# 中文标题";
        let doc = Document::new(text);
        let md = Markdown::parse_with(text, MarkdownOptions::all());
        assert!(doc_span_contains_caret(&doc, &md.headings[0].range, text.len()));

        // 标题/分割线/公式块/表格后紧跟下一行行首不再 off-by-one。
        let multi = "# 中文标题\n正文\n\n---\n下一行\n$$\nx+1\n$$\n公式后";
        let doc = Document::new(multi);
        let md = Markdown::parse_with(multi, MarkdownOptions::all());
        let body_at = multi.find("正文").unwrap();
        let after_rule = multi.find("下一行").unwrap();
        let after_math = multi.find("公式后").unwrap();

        assert!(!doc_span_contains_caret(&doc, &md.headings[0].range, body_at));
        assert!(doc_is_in_literal_or_hr(&doc, &md, multi.find("---").unwrap() + 1));
        assert!(!doc_is_in_literal_or_hr(&doc, &md, after_rule));
        assert!(doc_is_in_literal_or_hr(&doc, &md, multi.find("x+1").unwrap()));
        assert!(!doc_is_in_literal_or_hr(&doc, &md, after_math));
    }
}
