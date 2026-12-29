//! 对齐 Typora 1.14.9 的词数、字符数与选区统计算法。

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

use super::{
    model::{Markdown, MarkdownOptions, MathKind, MathSpan, Span},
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

/// 流式 Typora 1.14.9 `a(e)` 分词计数器（零堆分配，与 `count_typora_words` 完全等价）。
#[derive(Default)]
pub(super) struct TyporaWordCounter {
    cjk_count: usize,
    latin_count: usize,
    token_all_punct: bool,
    token_segments: usize,
    in_segment: bool,
    pending_apos: Option<char>,
    in_apos_word: bool,
    initialized: bool,
}

impl TyporaWordCounter {
    #[inline]
    pub(super) fn new() -> Self {
        Self {
            token_all_punct: true,
            initialized: true,
            ..Self::default()
        }
    }

    #[inline]
    fn ensure_init(&mut self) {
        if !self.initialized {
            self.token_all_punct = true;
            self.initialized = true;
        }
    }

    #[inline]
    fn flush_token(&mut self) {
        if !self.token_all_punct {
            self.latin_count += self.token_segments;
        }
        self.token_all_punct = true;
        self.token_segments = 0;
        self.in_segment = false;
    }

    #[inline]
    fn push_normal_char(&mut self, ch: char) {
        if is_typora_cjk(ch) {
            self.cjk_count += 1;
            self.flush_token();
        } else if ch.is_whitespace() {
            self.flush_token();
        } else {
            if !is_typora_punct(ch) {
                self.token_all_punct = false;
            }
            if is_typora_split_sep(ch) {
                self.in_segment = false;
            } else if !self.in_segment {
                self.in_segment = true;
                self.token_segments += 1;
            }
        }
    }

    pub(super) fn push_str(&mut self, text: &str) {
        self.ensure_init();
        for ch in text.chars() {
            if self.in_apos_word {
                if is_js_word_char(ch) {
                    continue;
                }
                self.in_apos_word = false;
            }
            if let Some(apos) = self.pending_apos.take() {
                if is_js_word_char(ch) {
                    self.token_all_punct = false;
                    if !self.in_segment {
                        self.in_segment = true;
                        self.token_segments += 1;
                    }
                    self.in_apos_word = true;
                    continue;
                }
                self.push_normal_char(apos);
            }
            if ch == '\'' || ch == '\u{2019}' {
                self.pending_apos = Some(ch);
            } else {
                self.push_normal_char(ch);
            }
        }
    }

    #[inline]
    pub(super) fn push_sep(&mut self) {
        self.ensure_init();
        self.in_apos_word = false;
        if let Some(apos) = self.pending_apos.take() {
            self.push_normal_char(apos);
        }
        self.flush_token();
    }

    pub(super) fn finish(mut self) -> usize {
        self.push_sep();
        self.cjk_count + self.latin_count
    }
}

/// 在单趟 `pulldown-cmark` 解析循环内同步统计可见词数，消除二次全量解析与可见文本堆拷贝。
pub(super) struct VisibleWordCollector {
    counter: TyporaWordCounter,
    need_sep: bool,
    in_image: usize,
    formula_idx: usize,
    code_block_math: bool,
}

impl VisibleWordCollector {
    pub(super) fn new(code_block_math: bool) -> Self {
        Self {
            counter: TyporaWordCounter::new(),
            need_sep: false,
            in_image: 0,
            formula_idx: 0,
            code_block_math,
        }
    }

    pub(super) fn push_piece(&mut self, piece: &str) {
        if piece.is_empty() {
            return;
        }
        if self.need_sep {
            self.counter.push_sep();
            self.need_sep = false;
        }
        self.counter.push_str(piece);
    }

    pub(super) fn mark_sep(&mut self) {
        self.need_sep = true;
    }

    fn strip_html_tags(&mut self, raw: &str) {
        let mut in_tag = false;
        let mut tag_buf = String::new();
        let bytes = raw.as_bytes();
        let mut text_start = 0usize;
        for (idx, ch) in raw.char_indices() {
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
                        self.need_sep = true;
                    }
                    tag_buf.clear();
                    text_start = idx + 1;
                } else {
                    tag_buf.push(ch);
                }
            } else if ch == '<' {
                if idx > text_start {
                    self.push_piece(&raw[text_start..idx]);
                }
                in_tag = true;
                tag_buf.clear();
            }
        }
        if !in_tag && text_start < bytes.len() {
            self.push_piece(&raw[text_start..]);
        }
    }

    pub(super) fn feed_event(
        &mut self,
        event: &Event<'_>,
        range: &Span,
        text: &str,
        formulas: &[MathSpan],
    ) {
        while let Some(formula) = formulas
            .get(self.formula_idx)
            .filter(|f| f.range.end <= range.start)
        {
            if formula.kind == MathKind::Display {
                self.need_sep = true;
                self.push_piece(&formula.tex_in(text));
                self.need_sep = true;
            }
            self.formula_idx += 1;
        }
        match event {
            Event::Start(Tag::Image { .. }) => {
                self.in_image += 1;
            }
            Event::End(TagEnd::Image) => {
                self.in_image = self.in_image.saturating_sub(1);
            }
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(lang))) => {
                let first_token = lang
                    .split_whitespace()
                    .next()
                    .map(|w| w.trim_start_matches('{').trim_end_matches('}'));
                if !lang.is_empty()
                    && !(self.code_block_math
                        && first_token.is_some_and(|w| w.eq_ignore_ascii_case("math")))
                {
                    self.push_piece(lang.as_ref());
                    self.need_sep = true;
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
                self.need_sep = true;
            }
            Event::Text(value) => {
                if formulas.get(self.formula_idx).is_some_and(|f| {
                    f.kind == MathKind::Display && f.range.contains(&range.start)
                }) {
                    return;
                }
                if self.in_image == 0 {
                    if formulas.get(self.formula_idx).is_some_and(|f| {
                        f.kind == MathKind::Inline && f.range.start < range.end
                    }) {
                        let mut cursor = range.start;
                        while let Some(formula) = formulas
                            .get(self.formula_idx)
                            .filter(|f| f.kind == MathKind::Inline && f.range.end <= range.end)
                        {
                            if let Some(before) = text.get(cursor..formula.range.start) {
                                self.push_piece(before);
                            }
                            if let Some(content) = text.get(formula.content.clone()) {
                                self.push_piece(content);
                            }
                            cursor = formula.range.end;
                            self.formula_idx += 1;
                        }
                        if let Some(after) = text.get(cursor..range.end) {
                            self.push_piece(after);
                        }
                    } else {
                        self.push_piece(value.as_ref());
                    }
                }
            }
            Event::Code(value) => {
                if self.in_image == 0 {
                    self.push_piece(value.as_ref());
                }
            }
            Event::FootnoteReference(label) => {
                if self.in_image == 0 {
                    self.push_piece(label.as_ref());
                }
            }
            Event::Html(raw) | Event::InlineHtml(raw) => {
                if self.in_image == 0 {
                    self.strip_html_tags(raw.as_ref());
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                self.need_sep = true;
            }
            _ => {}
        }
    }

    pub(super) fn finish(mut self, text: &str, formulas: &[MathSpan]) -> usize {
        for formula in formulas
            .get(self.formula_idx..)
            .unwrap_or(&[])
            .iter()
            .filter(|f| f.kind == MathKind::Display)
        {
            self.need_sep = true;
            self.push_piece(&formula.tex_in(text));
        }
        self.counter.finish()
    }
}

/// 按 Typora 1.14.9 `a(e)` 分词规则单遍统计可见文本词数（零堆内存分配）。
pub fn count_typora_words(text: &str) -> usize {
    let mut counter = TyporaWordCounter::new();
    counter.push_str(text);
    counter.finish()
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

/// 按未启用编辑行守护的事件流统计 Typora 口径可见词数。
pub(super) fn count_visible_words(
    text: &str,
    document_start: bool,
    markdown_options: MarkdownOptions,
) -> usize {
    let visible = extract_visible_text(text, document_start, markdown_options);
    count_typora_words(&visible)
}

/// 统计整篇文档的 Typora 口径词数与字符数。
pub fn count_doc_stats(text: &str, markdown_options: MarkdownOptions) -> DocStats {
    DocStats {
        words: count_visible_words(text, true, markdown_options),
        chars: count_markdown_chars(text),
    }
}

/// 直接复用已完成的 `Markdown` 解析结果统计词数与字符数，避免再次触发全量 `pulldown-cmark` 解析。
pub fn count_doc_stats_from_markdown(text: &str, markdown: &Markdown) -> DocStats {
    DocStats {
        words: markdown.word_count,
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

    #[test]
    fn stats_from_markdown_matches_full_count_doc_stats() {
        let samples = [
            "---\ntitle: Demo\nauthor: Pumice\n---\n\n# 1. 标题\n\n- [x] [Typora](https://typora.io \"官网\")\n\n![图片](https://placehold.co/600x150)\n\n<kbd>Ctrl</kbd> + <span style=\"color: #e74c3c;\">警告</span>\n\n欧拉公式 $e^{i\\pi} + 1 = 0$ 与 don't well-known。\n\n$$\n\\sum_{i=1}^n x_i\n$$\n\n```math\na + b\n```\n\n```rust\nfn main() {}\n```\n\n脚注[^1]。\n\n[^1]: 脚注正文。\n",
            "段落含 <div>块内文本<br>换行</div>、HTML <!-- 注释不计词 --> 与 `inline_code`。",
            "word\n1. \n\nsomething",
        ];
        let opts = MarkdownOptions::all();
        for text in samples {
            let md = Markdown::parse_with(text, opts);
            assert_eq!(
                count_doc_stats_from_markdown(text, &md),
                count_doc_stats(text, opts)
            );
        }
    }

    #[test]
    fn stats_from_guarded_markdown_match_full_count_doc_stats() {
        let opts = MarkdownOptions::all();
        let text = "word\n---\n\nsomething";
        let guarded = Markdown::parse_live(text, opts, Some(1));
        let expected = count_doc_stats(text, opts);
        assert!(guarded.headings.is_empty());
        assert_eq!(expected.words, 2);
        assert_eq!(count_doc_stats_from_markdown(text, &guarded), expected);

        for (text, line) in [
            ("****\n\nword", 0),
            ("```rust\nfn main() {}\n```\n", 2),
            ("$$\na + b\n$$\n", 0),
        ] {
            let guarded = Markdown::parse_live(text, opts, Some(line));
            assert_eq!(
                count_doc_stats_from_markdown(text, &guarded),
                count_doc_stats(text, opts),
                "text={text:?}, line={line}"
            );
        }
    }
}
