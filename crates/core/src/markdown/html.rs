//! 标准 Markdown 到语义化 HTML 导出（供工具栏「复制为 HTML 代码」使用）。

use pulldown_cmark::{
    Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd,
};

use super::emoji::{is_emoji_code_byte, lookup_emoji};
use super::math::MathParseOptions;
use super::model::{Markdown, MarkdownOptions, MathKind, Span, Style};
use super::parse::{front_matter_bounds, pulldown_options};
use super::scanners::match_bare_url_end;

fn escape_html_text(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

fn escape_html_attr(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

#[derive(Clone, Copy)]
struct HighlightDelim {
    start: usize,
    end: usize,
    open: bool,
}

fn collect_highlight_delims(body: &str, options: MarkdownOptions) -> Vec<HighlightDelim> {
    if !options.highlight || !body.contains("==") {
        return Vec::new();
    }
    let parsed = Markdown::parse_with(body, options);
    let mut delims = Vec::new();
    for span in &parsed.inline_spans {
        if span.kind == Style::Highlight && body.get(span.open.clone()) == Some("==") {
            delims.push(HighlightDelim {
                start: span.open.start,
                end: span.open.end,
                open: true,
            });
            delims.push(HighlightDelim {
                start: span.close.start,
                end: span.close.end,
                open: false,
            });
        }
    }
    delims.sort_by_key(|d| (d.start, d.end));
    delims
}

struct HighlightOutput {
    delims: std::iter::Peekable<std::vec::IntoIter<HighlightDelim>>,
    depth: usize,
    open_mark: Option<(usize, usize)>,
}

impl HighlightOutput {
    fn new(body: &str, options: MarkdownOptions) -> Self {
        Self {
            delims: collect_highlight_delims(body, options).into_iter().peekable(),
            depth: 0,
            open_mark: None,
        }
    }

    fn open(&mut self, out: &mut String) {
        self.open_mark = Some((self.depth, out.len()));
        out.push_str("<mark>");
    }

    fn close(&mut self, out: &mut String) {
        if let Some((_, start)) = self.open_mark.take() {
            if out.len() == start + "<mark>".len() {
                out.truncate(start);
            } else {
                out.push_str("</mark>");
            }
        }
    }

    /// 高亮与容器边界交叉时，在标签两边分别输出配对的 `<mark>`。
    fn before_event(&mut self, out: &mut String, event: &Event<'_>, range: &Span) -> bool {
        let close = self.delims.peek().filter(|d| !d.open);
        let (split, resume_from) = match event {
            Event::Start(_) => {
                self.depth += 1;
                (close.is_some_and(|d| d.end <= range.end), range.start)
            }
            Event::End(_) => {
                let owns_mark = self.open_mark.is_some_and(|(depth, _)| depth == self.depth);
                self.depth -= 1;
                (owns_mark, range.end)
            }
            // 原生行内 HTML 按单个标签派发，不能通过 Markdown 容器深度判断边界。
            Event::InlineHtml(_) => (true, range.end),
            _ => (false, range.start),
        };
        let split = split && self.open_mark.is_some();
        let resume = split && close.is_some_and(|d| d.start >= resume_from);
        if split {
            self.close(out);
        }
        resume
    }
}

/// 将普通文本中的 `:emoji:` 与裸 URL 转换为对应 HTML 片段或 Unicode 符号并转义其余字符。
fn push_enhanced_text(
    out: &mut String,
    text: &str,
    options: MarkdownOptions,
    in_code: bool,
    in_link: bool,
) {
    if in_code {
        escape_html_text(out, text);
        return;
    }
    let mut i = 0;
    let bytes = text.as_bytes();
    while i < text.len() {
        if options.auto_link
            && !in_link
            && let Some(end) = match_bare_url_end(text, i)
        {
            let url = &text[i..end];
            out.push_str("<a href=\"");
            escape_html_attr(out, url);
            out.push_str("\">");
            escape_html_text(out, url);
            out.push_str("</a>");
            i = end;
            continue;
        }
        if bytes[i] == b':' {
            let tail = &text[i + 1..];
            let len = tail.bytes().take_while(|b| is_emoji_code_byte(*b)).count();
            if len > 0
                && tail[len..].starts_with(':')
                && let Some(glyph) = lookup_emoji(&tail[..len])
            {
                out.push_str(glyph);
                i += 1 + len + 1;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
        i += ch.len_utf8();
    }
}

/// 结合与编辑器一致的高亮定界符边界输出文本，支持跨粗体/行内代码/公式嵌套的 `<mark>...</mark>`。
#[allow(clippy::too_many_arguments)]
fn push_text_with_highlights(
    out: &mut String,
    text: &str,
    range: Span,
    body: &str,
    highlights: &mut HighlightOutput,
    options: MarkdownOptions,
    in_code: bool,
    in_link: bool,
) {
    if in_code {
        push_enhanced_text(out, text, options, in_code, in_link);
        return;
    }
    while let Some(d) = highlights.delims.next_if(|d| d.end <= range.start) {
        if !d.open {
            highlights.close(out);
        }
    }
    if !highlights
        .delims
        .peek()
        .is_some_and(|d| d.start >= range.start && d.end <= range.end)
        || body.get(range.clone()) != Some(text)
    {
        push_enhanced_text(out, text, options, false, in_link);
        return;
    }
    let mut cursor = range.start;
    while let Some(delim) = highlights
        .delims
        .next_if(|d| d.start >= cursor && d.end <= range.end)
    {
        if cursor < delim.start {
            push_enhanced_text(
                out,
                &text[cursor - range.start..delim.start - range.start],
                options,
                false,
                in_link,
            );
        }
        if delim.open {
            highlights.open(out);
        } else {
            highlights.close(out);
        }
        cursor = delim.end;
    }
    if cursor < range.end {
        push_enhanced_text(
            out,
            &text[cursor - range.start..],
            options,
            false,
            in_link,
        );
    }
}

fn align_attr(align: Alignment) -> Option<&'static str> {
    match align {
        Alignment::None => None,
        Alignment::Left => Some("left"),
        Alignment::Center => Some("center"),
        Alignment::Right => Some("right"),
    }
}

fn heading_num(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn alert_class(kind: BlockQuoteKind) -> &'static str {
    match kind {
        BlockQuoteKind::Note => "note",
        BlockQuoteKind::Tip => "tip",
        BlockQuoteKind::Important => "important",
        BlockQuoteKind::Warning => "warning",
        BlockQuoteKind::Caution => "caution",
    }
}

fn push_display_math<F>(out: &mut String, tex: &str, offset: usize, render_math: &mut F)
where
    F: FnMut(&str, MathKind, usize) -> Option<String>,
{
    if let Some(svg) = render_math(tex, MathKind::Display, offset) {
        out.push_str("<p class=\"md-math-block\">");
        out.push_str(&svg);
        out.push_str("</p>\n");
    } else {
        out.push_str("<p>$$");
        escape_html_text(out, tex);
        out.push_str("$$</p>\n");
    }
}

fn push_inline_math<F>(out: &mut String, tex: &str, offset: usize, render_math: &mut F)
where
    F: FnMut(&str, MathKind, usize) -> Option<String>,
{
    if let Some(svg) = render_math(tex, MathKind::Inline, offset) {
        out.push_str(&svg);
    } else {
        out.push('$');
        escape_html_text(out, tex);
        out.push('$');
    }
}

/// 将完整 Markdown 文档转换为标准 HTML 片段（公式输出为 LaTeX 源码）。
pub fn markdown_to_html(source: &str, options: MarkdownOptions) -> String {
    markdown_to_html_with_math(source, options, |_, _, _| None)
}

/// 将完整 Markdown 文档转换为标准 HTML 片段，允许调用方通过钩子把公式替换为内联 SVG。
pub fn markdown_to_html_with_math<F>(
    source: &str,
    options: MarkdownOptions,
    mut render_math: F,
) -> String
where
    F: FnMut(&str, MathKind, usize) -> Option<String>,
{
    let mut body = source;
    let mut body_offset = 0usize;
    if let Some((_, close_start)) = front_matter_bounds(source) {
        let after = source[close_start..]
            .find('\n')
            .map_or(source.len(), |i| close_start + i + 1);
        body = &source[after..];
        body_offset = after;
    }

    let parser_opts: Options = pulldown_options(options);
    let guarded = super::guard::prepare_fences_and_edit_line(body, 0, 0, None);
    let (masked, formulas) = super::math::prepare(
        guarded.masked.as_ref(),
        0,
        parser_opts,
        MathParseOptions::from(options),
        None,
    );

    let mut highlights = HighlightOutput::new(body, options);

    let mut out = String::with_capacity(body.len() * 2);
    let mut in_code_block = false;
    let mut in_math_fence = false;
    let mut math_fence_offset = 0usize;
    let mut math_fence_buf = String::new();
    let mut in_image = false;
    let mut in_link = false;
    let mut table_aligns: Vec<Alignment> = Vec::new();
    let mut table_head = false;
    let mut table_col = 0usize;
    let mut formulas_iter = formulas.iter().peekable();
    let mut display_placeholder_end = 0;
    let mut in_paragraph = false;
    let mut paragraph_open = false;

    for (event, range) in Parser::new_ext(&masked, parser_opts).into_offset_iter() {
        while let Some(formula) = formulas_iter.peek().filter(|f| f.range.end <= range.start) {
            if formula.kind == MathKind::Display {
                let tex = formula.tex_in(body);
                push_display_math(
                    &mut out,
                    tex.trim_matches(['\r', '\n']),
                    body_offset + formula.range.start,
                    &mut render_math,
                );
            }
            formulas_iter.next();
        }
        let is_break = matches!(event, Event::SoftBreak | Event::HardBreak);
        if (matches!(event, Event::Text(_)) && range.start < display_placeholder_end)
            || (is_break && range.start <= display_placeholder_end && display_placeholder_end > 0)
        {
            continue;
        }
        if matches!(event, Event::Text(_))
            && let Some(formula) = formulas_iter.peek().filter(|f| {
                f.kind == MathKind::Display && f.range.start == range.start
            })
        {
            // 在所属列表项或引用关闭之前输出公式，跳过保留容器用的正文占位。
            if paragraph_open {
                out.push_str("</p>\n");
                paragraph_open = false;
            }
            let tex = formula.tex_in(body);
            push_display_math(
                &mut out,
                tex.trim_matches(['\r', '\n']),
                body_offset + formula.range.start,
                &mut render_math,
            );
            display_placeholder_end = formula.range.end;
            formulas_iter.next();
            continue;
        }
        if in_paragraph && !paragraph_open && !matches!(event, Event::End(TagEnd::Paragraph)) {
            out.push_str("<p>");
            paragraph_open = true;
        }

        let resume_highlight = highlights.before_event(&mut out, &event, &range);
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {
                    in_paragraph = true;
                    if !formulas_iter.peek().is_some_and(|formula| {
                        formula.kind == MathKind::Display && formula.range.start == range.start
                    }) {
                        out.push_str("<p>");
                        paragraph_open = true;
                    }
                }
                Tag::Heading { level, .. } => {
                    let n = heading_num(level);
                    out.push_str(&format!("<h{n}>"));
                }
                Tag::BlockQuote(kind) => {
                    if let Some(kind) = kind {
                        out.push_str(&format!(
                            "<blockquote class=\"md-alert md-alert-{}\">\n",
                            alert_class(kind)
                        ));
                    } else {
                        out.push_str("<blockquote>\n");
                    }
                }
                Tag::CodeBlock(kind) => {
                    let math_fence = options.code_block_math
                        && matches!(
                            &kind,
                            CodeBlockKind::Fenced(lang)
                                if lang
                                    .split_whitespace()
                                    .next()
                                    .map(|w| w.trim_start_matches('{').trim_end_matches('}'))
                                    .is_some_and(|w| w.eq_ignore_ascii_case("math"))
                        );
                    if math_fence {
                        in_math_fence = true;
                        math_fence_offset = body_offset + range.start;
                        math_fence_buf.clear();
                    } else {
                        in_code_block = true;
                        match kind {
                            CodeBlockKind::Fenced(lang) if !lang.trim().is_empty() => {
                                let lang = lang.split_whitespace().next().unwrap_or("");
                                out.push_str("<pre><code class=\"language-");
                                escape_html_attr(&mut out, lang);
                                out.push_str("\">");
                            }
                            _ => out.push_str("<pre><code>"),
                        }
                    }
                }
                Tag::List(Some(1)) => out.push_str("<ol>\n"),
                Tag::List(Some(start)) => out.push_str(&format!("<ol start=\"{start}\">\n")),
                Tag::List(None) => out.push_str("<ul>\n"),
                Tag::Item => out.push_str("<li>"),
                Tag::Table(aligns) => {
                    table_aligns = aligns;
                    out.push_str("<table>\n");
                }
                Tag::TableHead => {
                    table_head = true;
                    table_col = 0;
                    out.push_str("<thead>\n<tr>\n");
                }
                Tag::TableRow => {
                    table_col = 0;
                    out.push_str("<tr>\n");
                }
                Tag::TableCell => {
                    let tag_name = if table_head { "th" } else { "td" };
                    let align = table_aligns.get(table_col).copied().and_then(align_attr);
                    if let Some(align) = align {
                        out.push_str(&format!("<{tag_name} style=\"text-align:{align};\">"));
                    } else {
                        out.push_str(&format!("<{tag_name}>"));
                    }
                    table_col += 1;
                }
                Tag::Emphasis => out.push_str("<em>"),
                Tag::Strong => out.push_str("<strong>"),
                Tag::Strikethrough => out.push_str("<del>"),
                Tag::Superscript => out.push_str("<sup>"),
                Tag::Subscript => out.push_str("<sub>"),
                Tag::Link {
                    dest_url, title, ..
                } => {
                    in_link = true;
                    out.push_str("<a href=\"");
                    escape_html_attr(&mut out, &dest_url);
                    out.push('"');
                    if !title.is_empty() {
                        out.push_str(" title=\"");
                        escape_html_attr(&mut out, &title);
                        out.push('"');
                    }
                    out.push('>');
                }
                Tag::Image {
                    dest_url, title, ..
                } => {
                    in_image = true;
                    out.push_str("<img src=\"");
                    escape_html_attr(&mut out, &dest_url);
                    out.push_str("\" alt=\"");
                    let _ = title;
                }
                Tag::FootnoteDefinition(label) => {
                    out.push_str("<div class=\"footnote\" id=\"fn-");
                    escape_html_attr(&mut out, &label);
                    out.push_str("\">");
                }
                Tag::HtmlBlock
                | Tag::DefinitionList
                | Tag::DefinitionListTitle
                | Tag::DefinitionListDefinition
                | Tag::MetadataBlock(_) => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => {
                    if paragraph_open {
                        out.push_str("</p>\n");
                        paragraph_open = false;
                    }
                    in_paragraph = false;
                }
                TagEnd::Heading(level) => {
                    let n = heading_num(level);
                    out.push_str(&format!("</h{n}>\n"));
                }
                TagEnd::BlockQuote(_) => out.push_str("</blockquote>\n"),
                TagEnd::CodeBlock => {
                    if in_math_fence {
                        in_math_fence = false;
                        let tex = math_fence_buf.trim_matches(['\r', '\n']);
                        push_display_math(&mut out, tex, math_fence_offset, &mut render_math);
                        math_fence_buf.clear();
                    } else {
                        in_code_block = false;
                        out.push_str("</code></pre>\n");
                    }
                }
                TagEnd::List(true) => out.push_str("</ol>\n"),
                TagEnd::List(false) => out.push_str("</ul>\n"),
                TagEnd::Item => out.push_str("</li>\n"),
                TagEnd::Table => out.push_str("</tbody>\n</table>\n"),
                TagEnd::TableHead => {
                    table_head = false;
                    out.push_str("</tr>\n</thead>\n<tbody>\n");
                }
                TagEnd::TableRow => out.push_str("</tr>\n"),
                TagEnd::TableCell => {
                    out.push_str(if table_head { "</th>\n" } else { "</td>\n" });
                }
                TagEnd::Emphasis => out.push_str("</em>"),
                TagEnd::Strong => out.push_str("</strong>"),
                TagEnd::Strikethrough => out.push_str("</del>"),
                TagEnd::Superscript => out.push_str("</sup>"),
                TagEnd::Subscript => out.push_str("</sub>"),
                TagEnd::Link => {
                    in_link = false;
                    out.push_str("</a>");
                }
                TagEnd::Image => {
                    in_image = false;
                    out.push_str("\" />");
                }
                TagEnd::FootnoteDefinition => out.push_str("</div>\n"),
                TagEnd::HtmlBlock
                | TagEnd::DefinitionList
                | TagEnd::DefinitionListTitle
                | TagEnd::DefinitionListDefinition
                | TagEnd::MetadataBlock(_) => {}
            },
            Event::Text(text) => {
                if in_math_fence {
                    math_fence_buf.push_str(&text);
                } else if in_image {
                    escape_html_attr(&mut out, &text);
                } else if !in_code_block
                    && formulas_iter
                        .peek()
                        .is_some_and(|f| f.kind == MathKind::Inline && f.range.start < range.end)
                {
                    let mut cursor = range.start;
                    while let Some(formula) = formulas_iter
                        .peek()
                        .filter(|f| f.kind == MathKind::Inline && f.range.end <= range.end)
                    {
                        if cursor < formula.range.start {
                            push_text_with_highlights(
                                &mut out,
                                &body[cursor..formula.range.start],
                                cursor..formula.range.start,
                                body,
                                &mut highlights,
                                options,
                                false,
                                in_link,
                            );
                        }
                        push_inline_math(
                            &mut out,
                            &body[formula.content.clone()],
                            body_offset + formula.range.start,
                            &mut render_math,
                        );
                        cursor = formula.range.end;
                        formulas_iter.next();
                    }
                    if cursor < range.end {
                        push_text_with_highlights(
                            &mut out,
                            &body[cursor..range.end],
                            cursor..range.end,
                            body,
                            &mut highlights,
                            options,
                            false,
                            in_link,
                        );
                    }
                } else {
                    push_text_with_highlights(
                        &mut out,
                        &text,
                        range,
                        body,
                        &mut highlights,
                        options,
                        in_code_block,
                        in_link,
                    );
                }
            }
            Event::Code(code) => {
                out.push_str("<code>");
                escape_html_text(&mut out, &code);
                out.push_str("</code>");
            }
            Event::InlineMath(math) => {
                push_inline_math(&mut out, &math, body_offset + range.start, &mut render_math);
            }
            Event::DisplayMath(math) => {
                if let Some(svg) = render_math(&math, MathKind::Display, body_offset + range.start)
                {
                    out.push_str(&svg);
                } else {
                    out.push_str("$$");
                    escape_html_text(&mut out, &math);
                    out.push_str("$$");
                }
            }
            Event::Html(html) | Event::InlineHtml(html) => out.push_str(&html),
            Event::FootnoteReference(label) => {
                out.push_str("<sup><a href=\"#fn-");
                escape_html_attr(&mut out, &label);
                out.push_str("\">");
                escape_html_text(&mut out, &label);
                out.push_str("</a></sup>");
            }
            Event::SoftBreak => out.push('\n'),
            Event::HardBreak => out.push_str("<br />\n"),
            Event::Rule => out.push_str("<hr />\n"),
            Event::TaskListMarker(checked) => {
                if checked {
                    out.push_str("<input type=\"checkbox\" disabled=\"\" checked=\"\" /> ");
                } else {
                    out.push_str("<input type=\"checkbox\" disabled=\"\" /> ");
                }
            }
        }
        if resume_highlight {
            highlights.open(&mut out);
        }
    }

    highlights.close(&mut out);
    for formula in formulas_iter.filter(|f| f.kind == MathKind::Display) {
        let tex = formula.tex_in(body);
        push_display_math(
            &mut out,
            tex.trim_matches(['\r', '\n']),
            body_offset + formula.range.start,
            &mut render_math,
        );
    }

    out.trim_end_matches('\n').to_owned()
}

/// 将文档指定选区切片转换为 HTML 代码。
pub fn slice_to_html(source: &str, range: Span, options: MarkdownOptions) -> String {
    slice_to_html_with_math(source, range, options, |_, _, _| None)
}

/// 将文档指定选区切片转换为 HTML 代码，允许调用方通过钩子把公式替换为内联 SVG。
pub fn slice_to_html_with_math<F>(
    source: &str,
    range: Span,
    options: MarkdownOptions,
    mut render_math: F,
) -> String
where
    F: FnMut(&str, MathKind, usize) -> Option<String>,
{
    let start = range.start.min(source.len());
    let end = range.end.min(source.len()).max(start);
    let slice = &source[start..end];
    markdown_to_html_with_math(slice, options, |tex, kind, rel_offset| {
        render_math(tex, kind, start + rel_offset)
    })
}

/// 将文档指定选区转换为干净无主题样式的语义 HTML（供「复制内容并简化格式」CF_HTML 剪贴板使用）。
pub fn slice_to_semantic_html(source: &str, range: Span, options: MarkdownOptions) -> String {
    slice_to_html(source, range, options)
}

/// 将表格转为带基础边框与列对齐的语义 HTML（供「复制表格」粘贴到 Word / Excel / 富文本编辑器）。
pub fn table_to_clipboard_html(table: &crate::Table, options: MarkdownOptions) -> String {
    let mut out = String::from(
        "<table style=\"border-collapse:collapse;border-spacing:0;\">\n",
    );
    for (row_idx, row) in table.rows.iter().enumerate() {
        if row_idx == 0 {
            out.push_str("<thead>\n");
        } else if row_idx == 1 {
            out.push_str("<tbody>\n");
        }
        out.push_str("<tr>\n");
        let tag = if row_idx == 0 { "th" } else { "td" };
        for (col_idx, cell) in row.iter().enumerate() {
            let align = table
                .alignment
                .get(col_idx)
                .copied()
                .and_then(align_attr);
            out.push('<');
            out.push_str(tag);
            out.push_str(" style=\"border:1px solid #ccc;padding:4px 8px;");
            if let Some(a) = align {
                out.push_str("text-align:");
                out.push_str(a);
                out.push(';');
            }
            out.push_str("\">");
            let inner_html = markdown_to_html(cell, options);
            let stripped = inner_html
                .strip_prefix("<p>")
                .and_then(|s| s.strip_suffix("</p>"))
                .unwrap_or(&inner_html);
            out.push_str(stripped);
            out.push_str("</");
            out.push_str(tag);
            out.push_str(">\n");
        }
        out.push_str("</tr>\n");
        if row_idx == 0 {
            out.push_str("</thead>\n");
        }
    }
    if table.rows.len() > 1 {
        out.push_str("</tbody>\n");
    }
    out.push_str("</table>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_common_markdown_constructs_to_html() {
        let src = "# 标题\n\n包含 **加粗** *斜体* `code` ==高亮== 与 :smile:。\n\n- [x] 完成\n- [ ] 待办\n\n> [!NOTE]\n> 提示内容";
        let html = markdown_to_html(src, MarkdownOptions::all());
        assert!(html.contains("<h1>标题</h1>"));
        assert!(html.contains("<strong>加粗</strong>"));
        assert!(html.contains("<em>斜体</em>"));
        assert!(html.contains("<code>code</code>"));
        assert!(html.contains("<mark>高亮</mark>"));
        assert!(html.contains("😄"));
        assert!(html.contains("<input type=\"checkbox\" disabled=\"\" checked=\"\" /> 完成"));
        assert!(html.contains("<blockquote class=\"md-alert md-alert-note\">"));
    }

    #[test]
    fn escapes_html_in_code_and_attributes() {
        let src = "```html\n<script>alert(1)</script>\n```\n\n[链接](https://example.com?a=1&b=\"2\")";
        let html = markdown_to_html(src, MarkdownOptions::default());
        assert!(html.contains("<pre><code class=\"language-html\">&lt;script&gt;alert(1)&lt;/script&gt;\n</code></pre>"));
        assert!(html.contains("<a href=\"https://example.com?a=1&amp;b=&quot;2&quot;\">链接</a>"));
    }

    #[test]
    fn converts_tables_and_rules_and_math() {
        let src = "| 左 | 右 |\n| :--- | ---: |\n| 1 | 2 |\n\n---\n\n$$\nx^2\n$$";
        let html = markdown_to_html(src, MarkdownOptions::all());
        assert!(html.contains("<table>"));
        assert!(html.contains("<th style=\"text-align:left;\">左</th>"));
        assert!(html.contains("<th style=\"text-align:right;\">右</th>"));
        assert!(html.contains("<hr />"));
        assert!(html.contains("<p>$$x^2$$</p>"));
    }

    #[test]
    fn table_to_clipboard_html_includes_borders_alignment_and_inline_markup() {
        let table = crate::Table::parse("| **列A** | 列B |\n| :--- | ---: |\n| `1` | 2 |\n").unwrap();
        let html = table_to_clipboard_html(&table, MarkdownOptions::all());
        assert!(html.contains("border-collapse:collapse"));
        assert!(html.contains("border:1px solid #ccc;padding:4px 8px;text-align:left;"));
        assert!(html.contains("<strong>列A</strong>"));
        assert!(html.contains("<code>1</code>"));
        assert!(html.contains("text-align:right;"));
    }

    #[test]
    fn slice_to_semantic_html_renders_selected_range() {
        let src = "前文 **加粗** 后文";
        let start = src.find("**").unwrap();
        let end = src.find(" 后文").unwrap();
        let html = slice_to_semantic_html(src, start..end, MarkdownOptions::all());
        assert_eq!(html, "<p><strong>加粗</strong></p>");
    }

    #[test]
    fn highlight_export_matches_typora_rules() {
        let src = "==高亮文本==、==高亮内嵌套 **加粗** 与 `code`==、===三个等号===、a == b == c、\\==转义==";
        let html = markdown_to_html(src, MarkdownOptions::all());
        assert!(html.contains("<mark>高亮文本</mark>"), "{html}");
        assert!(
            html.contains("<mark>高亮内嵌套 <strong>加粗</strong> 与 <code>code</code></mark>"),
            "{html}"
        );
        assert!(html.contains("<mark>=三个等号</mark>="), "{html}");
        assert!(html.contains("a == b == c"), "{html}");
        assert!(!html.contains("<mark> b </mark>"), "{html}");
        assert!(html.contains("==转义=="), "{html}");
    }

    #[test]
    fn highlight_export_splits_at_crossing_inline_boundaries() {
        for (source, expected) in [
            (
                "**==a** b==",
                "<p><strong><mark>a</mark></strong><mark> b</mark></p>",
            ),
            (
                "==**a== b**",
                "<p><strong><mark>a</mark> b</strong></p>",
            ),
            (
                "<span>==a</span> b==",
                "<p><span><mark>a</mark></span><mark> b</mark></p>",
            ),
        ] {
            assert_eq!(markdown_to_html(source, MarkdownOptions::all()), expected);
        }
    }
}
