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
    pub in_front_matter: bool,
    pub in_footnote_or_link_def: bool,
    pub can_cut: bool,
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
            in_front_matter: false,
            in_footnote_or_link_def: false,
            can_cut: false,
            inline_disabled: false,
            block_disabled: false,
        }
    }
}

/// O(log N) 零拷贝判断光标是否落在文档块级范围内，语义与 `pumice_core::span_contains_caret` 一致。
pub(super) fn doc_span_contains_caret(doc: &pumice_core::Document, span: &Range<usize>, at: usize) -> bool {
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

/// 零拷贝判断光标是否落在字面块（代码块、公式块、HTML 块、Front Matter）或水平分割线内。
fn doc_is_in_literal_or_hr(doc: &pumice_core::Document, md: &Markdown, at: usize) -> bool {
    md.code_blocks
        .iter()
        .any(|cb| doc_span_contains_caret(doc, &cb.range, at))
        || md
            .math
            .iter()
            .any(|m| m.kind == MathKind::Display && doc_span_contains_caret(doc, &m.range, at))
        || md
            .html_blocks
            .iter()
            .any(|hb| doc_span_contains_caret(doc, &hb.range, at))
        || md
            .front_matter
            .as_ref()
            .is_some_and(|r| doc_span_contains_caret(doc, r, at))
        || md
            .blocks
            .iter()
            .any(|b| b.kind == BlockKind::Rule && doc_span_contains_caret(doc, &b.range, at))
}

impl EditorView {
    /// 供底部浮动工具栏读取当前光标处的块类型与行内/块级激活态（兼容实时/源码/表格态）。
    pub fn toolbar_snapshot(&self, _cx: &App) -> EditorToolbarSnapshot {
        let (doc, sel) = self.editor.view();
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
            ..Default::default()
        };

        if !self.editor.source && self.table.selected.is_some() {
            snap.block = ToolbarBlockKind::Table;
            snap.in_table = true;
            snap.block_disabled = true;
            if let Some(md) = self.editor.view_syntax() {
                let end_probe = if end > at { end - 1 } else { at };
                for span in &md.inline_spans {
                    let hit = if at == end {
                        span.owner.start <= at && at <= span.owner.end
                    } else {
                        span.owner.start <= at && end_probe < span.owner.end
                    };
                    if hit {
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
                }
            }
            return snap;
        }

        let syntax = self.editor.view_syntax();
        let mut inside_literal_or_hr = false;
        if let Some(md) = syntax {
            snap.in_front_matter = md
                .front_matter
                .as_ref()
                .is_some_and(|r| doc_span_contains_caret(doc, r, at));
            snap.in_footnote_or_link_def = md
                .footnote_defs
                .iter()
                .any(|d| doc_span_contains_caret(doc, &d.range, at))
                || md
                    .link_defs
                    .iter()
                    .any(|d| doc_span_contains_caret(doc, &d.range, at));

            let end_probe = if end > at { end - 1 } else { at };
            inside_literal_or_hr = doc_is_in_literal_or_hr(doc, md, at)
                || (end > at && doc_is_in_literal_or_hr(doc, md, end_probe));
            if !inside_literal_or_hr {
                let check_inline = |kind: MarkdownStyle| -> bool {
                    md.inline_spans.iter().any(|s| {
                        s.kind == kind && s.owner.start <= at && end <= s.owner.end
                    })
                };
                snap.bold = check_inline(MarkdownStyle::Strong);
                snap.italic = check_inline(MarkdownStyle::Emphasis);
                snap.underline = check_inline(MarkdownStyle::Underline);
                snap.code = check_inline(MarkdownStyle::Code);
                snap.strike = check_inline(MarkdownStyle::Strike);
                snap.highlight = check_inline(MarkdownStyle::Highlight);
                snap.superscript = check_inline(MarkdownStyle::Superscript);
                snap.subscript = check_inline(MarkdownStyle::Subscript);
                snap.link = check_inline(MarkdownStyle::Link);
            }

            if md
                .code_blocks
                .iter()
                .any(|cb| doc_span_contains_caret(doc, &cb.range, at))
            {
                snap.block = ToolbarBlockKind::Code;
            } else if md.math.iter().any(|m| {
                m.kind == MathKind::Display && doc_span_contains_caret(doc, &m.range, at)
            }) {
                snap.block = ToolbarBlockKind::Math;
            } else if md
                .tables
                .iter()
                .any(|t| doc_span_contains_caret(doc, t, at))
            {
                snap.block = ToolbarBlockKind::Table;
                snap.in_table = true;
                snap.block_disabled = true;
            } else if let Some(h) = md
                .headings
                .iter()
                .find(|h| doc_span_contains_caret(doc, &h.range, at))
            {
                snap.block = ToolbarBlockKind::Heading(h.level);
            } else if md
                .blocks
                .iter()
                .any(|b| b.kind == BlockKind::Rule && doc_span_contains_caret(doc, &b.range, at))
            {
                snap.block = ToolbarBlockKind::Rule;
            }

            // 仅在非字面块内检查引用块与 GFM Alert 警告块。
            if !inside_literal_or_hr
                && let Some(qb) = md
                    .blocks
                    .iter()
                    .find(|b| b.kind == BlockKind::Quote && doc_span_contains_caret(doc, &b.range, at))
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
