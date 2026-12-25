//! 对齐 Typora 1.14.9 的词数、字符数与选区统计算法。

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

use super::{
    model::MarkdownOptions,
    parse::{front_matter_bounds, pulldown_options},
};
use crate::{Document, Selection};

/// 文档正文统计指标（词数按渲染后可见文本计，字符数按完整 Markdown 原文长度计）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DocStats {
    pub words: usize,
    pub chars: usize,
}

/// 当前选区统计指标。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SelectionStats {
    pub words: usize,
    pub chars: usize,
}

/// 对齐 Typora `a(e)` 中的东亚字符范围：`[\u3040-\uABFF\uD7A4-\uFAFF]` 及扩展区汉字。
fn is_typora_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3040..=0xABFF | 0xD7A4..=0xFAFF | 0x20000..=0x2FA1F
    )
}

/// 对齐 Typora 独立标点清理集合：`[(\u3000-\u303F)!-\/:-@\[-`{-~]`。
fn is_typora_punct(ch: char) -> bool {
    matches!(
        ch,
        '\u{3000}'..='\u{303F}' | '!'..='/' | ':'..='@' | '['..='`' | '{'..='~'
    )
}

/// 对齐 Typora `split` 分隔符集合：`[(\u3000-\u303F)\s!-,\\:-@\[-`{-~]`（保留 `-` `.` `/`）。
fn is_typora_split_sep(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '\u{3000}'..='\u{303F}' | '!'..=',' | ':'..='@' | '['..='`' | '{'..='~'
        )
}

fn is_js_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

/// 按 Typora 1.14.9 `a(e)` 分词规则单遍统计可见文本词数（零堆内存分配）。
pub fn count_typora_words(text: &str) -> usize {
    let mut cjk_count = 0usize;
    let mut latin_count = 0usize;
    let mut token_all_punct = true;
    let mut token_segments = 0usize;
    let mut in_segment = false;

    let flush_token = |all_punct: &mut bool, segments: &mut usize, in_seg: &mut bool, out: &mut usize| {
        if !*all_punct {
            *out += *segments;
        }
        *all_punct = true;
        *segments = 0;
        *in_seg = false;
    };

    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if is_typora_cjk(ch) {
            cjk_count += 1;
            flush_token(&mut token_all_punct, &mut token_segments, &mut in_segment, &mut latin_count);
        } else if (ch == '\'' || ch == '\u{2019}')
            && chars.peek().is_some_and(|&n| is_js_word_char(n))
        {
            while chars.peek().is_some_and(|&n| is_js_word_char(n)) {
                chars.next();
            }
            // `'word` 等同于非标点字符 `'b'`。
            token_all_punct = false;
            if !in_segment {
                in_segment = true;
                token_segments += 1;
            }
        } else if ch.is_whitespace() {
            flush_token(&mut token_all_punct, &mut token_segments, &mut in_segment, &mut latin_count);
        } else {
            if !is_typora_punct(ch) {
                token_all_punct = false;
            }
            if is_typora_split_sep(ch) {
                in_segment = false;
            } else if !in_segment {
                in_segment = true;
                token_segments += 1;
            }
        }
    }
    flush_token(&mut token_all_punct, &mut token_segments, &mut in_segment, &mut latin_count);

    cjk_count + latin_count
}

/// 对齐 Typora `editor.getMarkdown().length`：统计完整 Markdown 原文的字符数（含 Front Matter 与 `\n`）。
pub fn count_markdown_chars(text: &str) -> usize {
    if text.is_ascii() {
        let cr = text.as_bytes().iter().filter(|&&b| b == b'\r').count();
        return text.len() - cr;
    }
    text.chars()
        .filter(|&ch| ch != '\r')
        .map(char::len_utf16)
        .sum()
}

/// 大文档快速首开统计：直接按原文统计词数与字符数，不触发完整 Markdown 解析。
pub fn count_plain_stats(text: &str) -> DocStats {
    DocStats {
        words: count_typora_words(text),
        chars: count_markdown_chars(text),
    }
}

fn push_visible_piece(out: &mut String, need_sep: &mut bool, piece: &str) {
    if piece.is_empty() {
        return;
    }
    if *need_sep && !out.is_empty() && !out.ends_with(['\n', ' ']) && !piece.starts_with(['\n', ' '])
    {
        out.push('\n');
    }
    *need_sep = false;
    out.push_str(piece);
}

fn strip_html_tags(raw: &str, out: &mut String, need_sep: &mut bool) {
    let mut in_tag = false;
    let mut tag_buf = String::new();
    let mut text_buf = String::new();
    for ch in raw.chars() {
        if in_tag {
            if ch == '>' {
                in_tag = false;
                let tag_name = tag_buf
                    .trim()
                    .trim_start_matches('/')
                    .split_ascii_whitespace()
                    .next()
                    .unwrap_or("");
                let is_block_break = tag_name.eq_ignore_ascii_case("br")
                    || matches!(
                        tag_name.to_ascii_lowercase().as_str(),
                        "p" | "div"
                            | "li"
                            | "tr"
                            | "td"
                            | "th"
                            | "h1"
                            | "h2"
                            | "h3"
                            | "h4"
                            | "h5"
                            | "h6"
                            | "summary"
                            | "details"
                            | "blockquote"
                            | "section"
                            | "article"
                            | "header"
                            | "footer"
                    );
                if is_block_break {
                    push_visible_piece(out, need_sep, &text_buf);
                    text_buf.clear();
                    *need_sep = true;
                }
                tag_buf.clear();
            } else {
                tag_buf.push(ch);
            }
        } else if ch == '<' {
            in_tag = true;
            tag_buf.clear();
        } else {
            text_buf.push(ch);
        }
    }
    push_visible_piece(out, need_sep, &text_buf);
}

/// 提取与 Typora DOM 渲染一致的可见文本用于词数统计，剥离 Markdown 语法标记与链接/图片 URL。
pub fn extract_visible_text(
    text: &str,
    document_start: bool,
    markdown_options: MarkdownOptions,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut need_sep = false;
    let mut offset = 0;

    if document_start && let Some((body_start, close_start)) = front_matter_bounds(text) {
        let close_len = text[close_start..]
            .find('\n')
            .map_or(text.len() - close_start, |i| i + 1);
        offset = close_start + close_len;
        let fm_body = text[body_start..close_start].trim_end_matches(['\r', '\n']);
        push_visible_piece(&mut out, &mut need_sep, fm_body);
        need_sep = true;
    }

    let options: Options = pulldown_options(markdown_options);
    let guarded = super::guard::prepare_fences_and_edit_line(text, offset, 0, None);
    let (masked, formulas) = super::math::prepare(
        guarded.masked.as_ref(),
        offset,
        options,
        super::math::MathParseOptions::from(markdown_options),
        None,
    );
    let parser = Parser::new_ext(&masked, options);
    let mut formulas = formulas.iter().peekable();
    let mut in_image = 0usize;

    for (event, range) in parser.into_offset_iter() {
        let range = offset + range.start..offset + range.end;
        while let Some(formula) = formulas.peek().filter(|f| f.range.end <= range.start) {
            if formula.kind == super::MathKind::Display {
                need_sep = true;
                push_visible_piece(&mut out, &mut need_sep, &formula.tex_in(text));
                need_sep = true;
            }
            formulas.next();
        }
        match event {
            Event::Start(Tag::Image { .. }) => {
                in_image += 1;
            }
            Event::End(TagEnd::Image) => {
                in_image = in_image.saturating_sub(1);
            }
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(lang))) => {
                let first_token = lang
                    .split_whitespace()
                    .next()
                    .map(|w| w.trim_start_matches('{').trim_end_matches('}'));
                // ` ```math ` 在启用代码块公式时作为块级公式处理，语言标签不计入可见词数。
                if !lang.is_empty()
                    && !(markdown_options.code_block_math
                        && first_token.is_some_and(|w| w.eq_ignore_ascii_case("math")))
                {
                    push_visible_piece(&mut out, &mut need_sep, lang.as_ref());
                    need_sep = true;
                }
            }
            Event::End(
                TagEnd::CodeBlock
                | TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::BlockQuote(_)
                | TagEnd::Item
                | TagEnd::TableCell
                | TagEnd::TableRow
                | TagEnd::FootnoteDefinition,
            ) => {
                need_sep = true;
            }
            Event::Text(value) => {
                // 嵌套块公式用正文占位保留容器，统计时只接收随后输出的真实 TeX。
                if formulas.peek().is_some_and(|f| {
                    f.kind == super::MathKind::Display && f.range.contains(&range.start)
                }) {
                    continue;
                }
                if in_image == 0 {
                    if formulas.peek().is_some_and(|f| f.kind == super::MathKind::Inline && f.range.start < range.end) {
                        let mut cursor = range.start;
                        while let Some(formula) = formulas.peek().filter(|f| f.kind == super::MathKind::Inline && f.range.end <= range.end) {
                            push_visible_piece(&mut out, &mut need_sep, &text[cursor..formula.range.start]);
                            push_visible_piece(&mut out, &mut need_sep, &text[formula.content.clone()]);
                            cursor = formula.range.end;
                            formulas.next();
                        }
                        push_visible_piece(&mut out, &mut need_sep, &text[cursor..range.end]);
                    } else {
                        push_visible_piece(&mut out, &mut need_sep, value.as_ref());
                    }
                }
            }
            Event::Code(value) => {
                if in_image == 0 {
                    push_visible_piece(&mut out, &mut need_sep, value.as_ref());
                }
            }
            Event::FootnoteReference(label) => {
                if in_image == 0 {
                    push_visible_piece(&mut out, &mut need_sep, label.as_ref());
                }
            }
            Event::Html(raw) | Event::InlineHtml(raw) => {
                if in_image == 0 {
                    strip_html_tags(raw.as_ref(), &mut out, &mut need_sep);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                need_sep = true;
            }
            _ => {}
        }
    }

    for formula in formulas.filter(|f| f.kind == super::MathKind::Display) {
        need_sep = true;
        push_visible_piece(&mut out, &mut need_sep, &formula.tex_in(text));
    }
    out
}

/// 统计整篇文档的 Typora 口径词数与字符数。
pub fn count_doc_stats(text: &str, markdown_options: MarkdownOptions) -> DocStats {
    let visible = extract_visible_text(text, true, markdown_options);
    DocStats {
        words: count_typora_words(&visible),
        chars: count_markdown_chars(text),
    }
}

/// 统计当前选区的词数与字符数：实时预览按可见文本统计，源码模式按源码选区统计。
pub fn count_selection_stats(
    doc: &Document,
    selection: Selection,
    source_mode: bool,
    markdown_options: MarkdownOptions,
) -> Option<SelectionStats> {
    let range = selection.range();
    if range.is_empty() {
        return None;
    }
    let slice = doc.slice(range);
    if source_mode {
        Some(SelectionStats {
            words: count_typora_words(&slice),
            chars: count_markdown_chars(&slice),
        })
    } else {
        let visible = extract_visible_text(&slice, false, markdown_options);
        Some(SelectionStats {
            words: count_typora_words(&visible),
            chars: count_markdown_chars(&visible),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typora_word_count_handles_contractions_hyphens_and_cjk() {
        assert_eq!(count_typora_words("   \n\t "), 0);
        assert_eq!(count_typora_words("Hello world, 你好世界。"), 6);
        assert_eq!(count_typora_words("Hello world，你好世界！"), 7);
        assert_eq!(count_typora_words("don't it’s well-known v1.14.9"), 4);
        assert_eq!(count_typora_words("foo --- bar + baz"), 3);
    }

    #[test]
    fn markdown_syntax_urls_images_and_html_tags_do_not_inflate_words() {
        let text = "---\ntitle: Demo\n---\n\n# 1. 标题\n\n- [x] [Typora](https://typora.io \"官网\")\n\n![图片](https://placehold.co/600x150)\n\n<kbd>Ctrl</kbd> + <span style=\"color: #e74c3c;\">警告</span>\n";
        let stats = count_doc_stats(text, MarkdownOptions::default());
        // 可见文本词: title(1) Demo(2) 1.(3) 标(4) 题(5) Typora(6) Ctrl(7) 警(8) 告(9)
        assert_eq!(stats.words, 9);
        assert_eq!(stats.chars, text.chars().count());
    }

    #[test]
    fn selection_stats_differ_between_preview_and_source_mode() {
        let doc = Document::new("[Typora](https://typora.io)");
        let sel = Selection {
            anchor: 0,
            head: doc.len(),
        };
        let preview = count_selection_stats(&doc, sel, false, MarkdownOptions::default()).unwrap();
        assert_eq!(preview.words, 1);
        assert_eq!(preview.chars, 6);

        let source = count_selection_stats(&doc, sel, true, MarkdownOptions::default()).unwrap();
        assert_eq!(source.words, 3);
        assert_eq!(source.chars, doc.len());
    }
}
