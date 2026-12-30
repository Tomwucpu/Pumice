//! 原生 GPUI HTML 片段与多媒体卡片渲染器（无需内嵌浏览器）。

use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
    sync::Arc,
};

use gpui::{prelude::*, *};
use pumice_core::{IMAGE_DIM_MAX_PX, IMAGE_ZOOM_MAX, IMAGE_ZOOM_MIN, PictureSizing};

use super::{
    EditorView,
    html_edit::{HtmlSvgKey, hash_raw_svg, html_error_text},
    html_parse::{
        CssLength, HTML_BORDER_RADIUS_MAX, HTML_BORDER_WIDTH_MAX, HTML_BOX_HEIGHT_MAX,
        HTML_FONT_SIZE_MAX, HTML_FONT_SIZE_MIN, HTML_MAX_NESTING_DEPTH, HTML_SPACING_MAX,
        HtmlAlign, HtmlDisplay, HtmlElement, HtmlNode, HtmlStyle, HtmlText, HtmlTextSpan,
        HtmlTree, HtmlVAlign, strip_html_quote_prefixes,
    },
    picture::{self, PictureHost},
};
use crate::ui::{
    icons,
    theme::{EditorScale, Theme},
};

#[inline]
fn clamp_html_font_size(size: f32) -> f32 {
    if size.is_finite() {
        size.clamp(HTML_FONT_SIZE_MIN, HTML_FONT_SIZE_MAX)
    } else {
        HTML_FONT_SIZE_MIN
    }
}

#[derive(Clone, Copy)]
struct TextInherit {
    color: Hsla,
    bg: Option<Hsla>,
    font_size: f32,
    bold: bool,
    italic: bool,
    underline: bool,
    strikethrough: bool,
    mono: bool,
    align: Option<HtmlAlign>,
}

impl TextInherit {
    fn root(theme: Theme, scale: EditorScale) -> Self {
        Self {
            color: theme.text.primary.into(),
            bg: None,
            font_size: clamp_html_font_size(scale.body_size()),
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
            mono: false,
            align: None,
        }
    }

    /// 块级容器继承：不传播容器 `background` 到后代 `TextRun`，避免与盒子背景二次叠加。
    fn merge_block(&self, style: &HtmlStyle) -> Self {
        Self {
            color: style.color.map_or(self.color, |c| c.to_gpui().into()),
            bg: self.bg,
            font_size: clamp_html_font_size(style.font_size.unwrap_or(self.font_size)),
            bold: style.bold.unwrap_or(self.bold),
            italic: style.italic.unwrap_or(self.italic),
            underline: style.underline.unwrap_or(self.underline),
            strikethrough: style.strikethrough.unwrap_or(self.strikethrough),
            mono: self.mono,
            align: style.text_align.or(self.align),
        }
    }

    /// 行内元素继承：允许 `<span>` / `<mark>` / `<code>` 等行内样式叠加文本背景色。
    fn merge_inline(&self, style: &HtmlStyle) -> Self {
        Self {
            bg: style.background.map(|c| c.to_gpui().into()).or(self.bg),
            ..self.merge_block(style)
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum HtmlSelectionSource {
    None,
    SourceRel(Range<usize>),
}

#[derive(Clone)]
pub(super) struct HtmlTextSegmentLayout {
    pub bounds: Bounds<Pixels>,
    pub text: SharedString,
    pub lines: Vec<WrappedLine>,
    pub line_height: Pixels,
    pub align: TextAlign,
    pub src_map: Vec<HtmlTextSpan>,
    pub links: Vec<(Range<usize>, String)>,
    pub table_cell: Option<(usize, usize)>,
}

pub(super) type HtmlBlockSegments = Rc<RefCell<Vec<HtmlTextSegmentLayout>>>;

struct RenderCtx<'a> {
    editor: &'a EditorView,
    entity: &'a Entity<EditorView>,
    raw_src: &'a str,
    quote_depth: usize,
    svg_error: Option<String>,
    theme: Theme,
    avail_w: f32,
    measure_only: bool,
    editing: bool,
    block_start: usize,
    next_id: usize,
    selection: HtmlSelectionSource,
    selection_color: Hsla,
    layout_sink: HtmlBlockSegments,
    link_clicked: Rc<Cell<bool>>,
    current_table_cell: Option<(usize, usize)>,
}

impl<'a> RenderCtx<'a> {
    fn next_seed(&mut self) -> usize {
        self.next_id += 1;
        self.block_start.wrapping_mul(131).wrapping_add(self.next_id)
    }
}

/// 将解析后的 `HtmlTree` 渲染为原生 GPUI 元素，并收集可拖拽选区的文本段布局。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_html_tree(
    editor: &EditorView,
    entity: &Entity<EditorView>,
    tree: &HtmlTree,
    raw_src: &str,
    quote_depth: usize,
    block_start: usize,
    avail_w: f32,
    theme: Theme,
    measure_only: bool,
    editing: bool,
    selection: HtmlSelectionSource,
    selection_color: Hsla,
    link_clicked: Rc<Cell<bool>>,
    cx: &App,
) -> (AnyElement, HtmlBlockSegments, Option<String>) {
    let layout_sink = Rc::new(RefCell::new(Vec::new()));
    let mut ctx = RenderCtx {
        editor,
        entity,
        raw_src,
        quote_depth,
        svg_error: None,
        theme,
        avail_w: avail_w.max(64.0),
        measure_only,
        editing,
        block_start,
        next_id: 0,
        selection,
        selection_color,
        layout_sink: layout_sink.clone(),
        link_clicked,
        current_table_cell: None,
    };
    let inherit = TextInherit::root(theme, editor.scale);
    let children = render_node_list(&tree.nodes, inherit, 0, &mut ctx, cx);
    let el = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.))
        .children(children)
        .into_any_element();
    (el, layout_sink, ctx.svg_error)
}

fn is_inline_element(el: &HtmlElement) -> bool {
    if matches!(el.style.display, Some(HtmlDisplay::Block | HtmlDisplay::Flex)) {
        return false;
    }
    matches!(
        el.tag.as_str(),
        "span"
            | "strong"
            | "b"
            | "em"
            | "i"
            | "u"
            | "s"
            | "del"
            | "strike"
            | "code"
            | "mark"
            | "kbd"
            | "sup"
            | "sub"
            | "a"
            | "br"
            | "img"
            | "svg"
            | "small"
            | "big"
            | "abbr"
            | "ins"
            | "ruby"
            | "rt"
            | "rp"
            | "label"
    )
}

fn is_whitespace_text(node: &HtmlNode) -> bool {
    matches!(node, HtmlNode::Text(t) if t.text.trim().is_empty())
}

fn render_node_list(
    nodes: &[HtmlNode],
    inherit: TextInherit,
    depth: usize,
    ctx: &mut RenderCtx<'_>,
    cx: &App,
) -> Vec<AnyElement> {
    if depth >= HTML_MAX_NESTING_DEPTH {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut inline_buf: Vec<&HtmlNode> = Vec::new();

    for node in nodes {
        match node {
            HtmlNode::Text(_) => inline_buf.push(node),
            HtmlNode::Element(el) => {
                if el.style.display == Some(HtmlDisplay::None) {
                    continue;
                }
                if is_inline_element(el) {
                    inline_buf.push(node);
                } else {
                    flush_inline_run(&mut inline_buf, inherit, depth, ctx, cx, &mut out);
                    if let Some(rendered) = render_block_element(el, inherit, depth, ctx, cx) {
                        out.push(rendered);
                    }
                }
            }
        }
    }
    flush_inline_run(&mut inline_buf, inherit, depth, ctx, cx, &mut out);
    out
}

fn flush_inline_run(
    buf: &mut Vec<&HtmlNode>,
    inherit: TextInherit,
    depth: usize,
    ctx: &mut RenderCtx<'_>,
    cx: &App,
    out: &mut Vec<AnyElement>,
) {
    if buf.is_empty() {
        return;
    }
    let only_ws = buf.iter().all(|n| is_whitespace_text(n));
    if only_ws {
        buf.clear();
        return;
    }

    let contains_embedded = buf.iter().any(|n| node_contains_embed(n, depth));
    if contains_embedded {
        let non_ws_count = buf.iter().filter(|n| !is_whitespace_text(n)).count();
        let single_svg = non_ws_count == 1
            && buf
                .iter()
                .any(|n| matches!(n, HtmlNode::Element(el) if el.tag == "svg"));
        if single_svg
            && let Some(HtmlNode::Element(el)) = buf
                .drain(..)
                .find(|n| matches!(n, HtmlNode::Element(el) if el.tag == "svg"))
        {
            out.push(render_html_svg(el, inherit, false, ctx));
            return;
        }
        let mut row = div().w_full().flex().flex_wrap().items_center().gap(px(2.));
        if inherit.align == Some(HtmlAlign::Center) {
            row = row.justify_center();
        } else if inherit.align == Some(HtmlAlign::Right) {
            row = row.justify_end();
        }
        let mut parts = Vec::new();
        let mut text = InlineBuilder::new(ctx.theme);
        for node in buf.drain(..) {
            collect_inline_parts(node, inherit, None, depth, &mut text, &mut parts);
        }
        flush_inline_text(&mut text, &mut parts);
        let children = parts.into_iter().map(|part| match part {
            InlinePart::Text(text) => render_inline_part_text(text, inherit),
            InlinePart::Embed(el, style, href) => match el.tag.as_str() {
                "img" => render_html_img(el, style, true, ctx, cx),
                "ruby" => render_html_ruby(el, style),
                _ => render_inline_svg(el, style, href, ctx),
            },
        });
        out.push(row.children(children).into_any_element());
        return;
    }

    let nodes: Vec<&HtmlNode> = buf.drain(..).collect();
    out.push(render_inline_text_group(&nodes, inherit, depth, ctx));
}

fn node_contains_embed(node: &HtmlNode, depth: usize) -> bool {
    if depth >= HTML_MAX_NESTING_DEPTH {
        return false;
    }
    match node {
        HtmlNode::Text(_) => false,
        HtmlNode::Element(el) => {
            el.style.display != Some(HtmlDisplay::None)
                && el.tag != "rp"
                && (matches!(el.tag.as_str(), "img" | "ruby" | "svg")
                    || el
                        .children
                        .iter()
                        .any(|child| node_contains_embed(child, depth + 1)))
        }
    }
}

enum InlinePart<'a> {
    Text(InlineBuilder),
    Embed(&'a HtmlElement, TextInherit, Option<&'a str>),
}

/// 按源码顺序拆开文本段与嵌入元素，把外层行内样式传递给嵌套 SVG。
fn collect_inline_parts<'a>(
    node: &'a HtmlNode,
    inherit: TextInherit,
    href: Option<&'a str>,
    depth: usize,
    text: &mut InlineBuilder,
    parts: &mut Vec<InlinePart<'a>>,
) {
    if depth >= HTML_MAX_NESTING_DEPTH {
        return;
    }
    let HtmlNode::Element(el) = node else {
        text.collect(node, inherit, href, depth);
        return;
    };
    if el.style.display == Some(HtmlDisplay::None) || el.tag == "rp" {
        return;
    }
    match el.tag.as_str() {
        "br" => text.collect(node, inherit, href, depth),
        "img" | "ruby" | "svg" => {
            flush_inline_text(text, parts);
            parts.push(InlinePart::Embed(el, inherit, href));
        }
        _ => {
            let (style, href) = inline_style(el, inherit, href, text.theme);
            for child in &el.children {
                collect_inline_parts(child, style, href, depth + 1, text, parts);
            }
        }
    }
}

fn render_inline_svg(
    el: &HtmlElement,
    inherit: TextInherit,
    href: Option<&str>,
    ctx: &mut RenderCtx<'_>,
) -> AnyElement {
    let graphic = render_html_svg(el, inherit, true, ctx);
    let Some(url) = href.filter(|url| !url.trim().is_empty() && !ctx.measure_only) else {
        return graphic;
    };
    let url = url.to_owned();
    let owner = ctx.entity.clone();
    div()
        .id(("html-svg-link", ctx.next_seed()))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            owner.update(cx, |this, cx| open_html_link(this, &url, window, cx));
        })
        .child(graphic)
        .into_any_element()
}

fn inline_style<'a>(
    el: &'a HtmlElement,
    inherit: TextInherit,
    href: Option<&'a str>,
    theme: Theme,
) -> (TextInherit, Option<&'a str>) {
    let mut next = inherit.merge_inline(&el.style);
    let mut next_href = href;
    match el.tag.as_str() {
        "strong" | "b" => next.bold = true,
        "em" | "i" => next.italic = true,
        "u" | "ins" | "abbr" => next.underline = true,
        "s" | "del" | "strike" => next.strikethrough = true,
        "code" | "kbd" => {
            next.mono = true;
            if next.bg.is_none() {
                next.bg = Some(theme.markdown.inline_code_bg.into());
            }
        }
        "mark" => {
            if next.bg.is_none() {
                next.bg = Some(theme.markdown.mark_bg.into());
            }
            if el.style.color.is_none() {
                next.color = theme.markdown.mark_fg.into();
            }
        }
        "small" | "sup" | "sub" => {
            if el.style.font_size.is_none() {
                next.font_size = clamp_html_font_size((inherit.font_size * 0.82).max(10.5));
            }
        }
        "big" => {
            if el.style.font_size.is_none() {
                next.font_size = clamp_html_font_size(inherit.font_size * 1.18);
            }
        }
        "a" => {
            if let Some(url) = el.attr("href") {
                next_href = Some(url);
            }
        }
        _ => {}
    }
    (next, next_href)
}

struct InlineBuilder {
    text: String,
    runs: Vec<TextRun>,
    links: Vec<(Range<usize>, String)>,
    src_map: Vec<HtmlTextSpan>,
    theme: Theme,
}

impl InlineBuilder {
    fn new(theme: Theme) -> Self {
        Self {
            text: String::new(),
            runs: Vec::new(),
            links: Vec::new(),
            src_map: Vec::new(),
            theme,
        }
    }

    fn push_src_span(&mut self, local: Range<usize>, source: Range<usize>) {
        if local.is_empty() {
            return;
        }
        if let Some(prev) = self.src_map.last_mut()
            && prev.local.end == local.start
            && prev.source.end == source.start
            && prev.local.len() == prev.source.len()
            && local.len() == source.len()
        {
            prev.local.end = local.end;
            prev.source.end = source.end;
        } else {
            self.src_map.push(HtmlTextSpan { local, source });
        }
    }

    fn push_str(&mut self, s: &str, style: TextInherit, href: Option<&str>) {
        if s.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(s);
        let mut color = style.color;
        let mut underline = style.underline;
        if href.is_some() {
            color = self.theme.accent.primary.into();
            underline = true;
        }
        let mut run = TextRun {
            len: s.len(),
            font: font(if style.mono {
                self.theme.mono()
            } else {
                self.theme.font()
            }),
            color,
            background_color: style.bg,
            underline: underline.then(|| UnderlineStyle {
                thickness: px(1.),
                color: Some(color),
                wavy: false,
            }),
            strikethrough: style.strikethrough.then(|| StrikethroughStyle {
                thickness: px(1.),
                color: Some(color),
            }),
        };
        if style.bold {
            run.font.weight = FontWeight::BOLD;
        }
        if style.italic {
            run.font.style = FontStyle::Italic;
        }
        self.runs.push(run);
        if let Some(url) = href {
            let range = start..self.text.len();
            if let Some((prev_r, prev_u)) = self.links.last_mut()
                && prev_r.end == range.start
                && prev_u == url
            {
                prev_r.end = range.end;
            } else {
                self.links.push((range, url.to_owned()));
            }
        }
    }

    fn collect_mapped_text(&mut self, html_text: &HtmlText, style: TextInherit, href: Option<&str>) {
        let mut out = String::with_capacity(html_text.text.len());
        let mut pending_spans: Vec<(Range<usize>, Range<usize>)> = Vec::new();
        let mut prev_ws = self.text.is_empty() || self.text.ends_with([' ', '\n']);
        for span in &html_text.spans {
            let one_to_one = span.local.len() == span.source.len();
            let slice = &html_text.text[span.local.clone()];
            for (rel_idx, ch) in slice.char_indices() {
                let ch_src = if one_to_one {
                    let s = span.source.start + rel_idx;
                    s..s + ch.len_utf8()
                } else {
                    span.source.clone()
                };
                if ch.is_ascii_whitespace() {
                    if !prev_ws {
                        let l0 = out.len();
                        out.push(' ');
                        pending_spans.push((l0..out.len(), ch_src));
                        prev_ws = true;
                    }
                } else {
                    let l0 = out.len();
                    out.push(ch);
                    pending_spans.push((l0..out.len(), ch_src));
                    prev_ws = false;
                }
            }
        }
        let base = self.text.len();
        self.push_str(&out, style, href);
        for (local, source) in pending_spans {
            self.push_src_span(base + local.start..base + local.end, source);
        }
    }

    fn collect(&mut self, node: &HtmlNode, inherit: TextInherit, href: Option<&str>, depth: usize) {
        if depth >= HTML_MAX_NESTING_DEPTH {
            return;
        }
        match node {
            HtmlNode::Text(html_text) => {
                self.collect_mapped_text(html_text, inherit, href);
            }
            HtmlNode::Element(el) => {
                if el.style.display == Some(HtmlDisplay::None) || el.tag == "rp" {
                    return;
                }
                if el.tag == "br" {
                    let start = self.text.len();
                    self.push_str("\n", inherit, href);
                    self.push_src_span(start..self.text.len(), el.source.clone());
                    return;
                }
                let (next, next_href) = inline_style(el, inherit, href, self.theme);
                for child in &el.children {
                    self.collect(child, next, next_href, depth + 1);
                }
            }
        }
    }

    fn finish(&mut self) {
        let trimmed_len = self.text.trim_end_matches(' ').len();
        if trimmed_len < self.text.len() {
            self.text.truncate(trimmed_len);
            let mut used: usize = self.runs.iter().map(|r| r.len).sum();
            while used > trimmed_len {
                let Some(last) = self.runs.last_mut() else {
                    break;
                };
                let excess = used - trimmed_len;
                if last.len <= excess {
                    used -= last.len;
                    self.runs.pop();
                } else {
                    last.len -= excess;
                    break;
                }
            }
            self.links.retain_mut(|(r, _)| {
                r.end = r.end.min(trimmed_len);
                r.start < r.end
            });
            self.src_map.retain_mut(|s| {
                if s.local.end > trimmed_len {
                    let drop_bytes = s.local.end - trimmed_len;
                    if s.local.len() == s.source.len() {
                        s.source.end = s.source.end.saturating_sub(drop_bytes).max(s.source.start);
                    }
                    s.local.end = trimmed_len;
                }
                s.local.start < s.local.end
            });
        }
    }
}

fn flush_inline_text(builder: &mut InlineBuilder, parts: &mut Vec<InlinePart<'_>>) {
    builder.finish();
    if !builder.text.is_empty() {
        let theme = builder.theme;
        parts.push(InlinePart::Text(std::mem::replace(
            builder,
            InlineBuilder::new(theme),
        )));
    }
}

fn render_inline_part_text(builder: InlineBuilder, inherit: TextInherit) -> AnyElement {
    let line_height = px((inherit.font_size * 1.55).max(20.0));
    div()
        .text_size(px(inherit.font_size))
        .line_height(line_height)
        .text_color(inherit.color)
        .child(StyledText::new(builder.text).with_runs(builder.runs))
        .into_any_element()
}

fn collect_html_node_text(node: &HtmlNode, out: &mut String) {
    collect_html_node_text_depth(node, out, 0);
}

fn collect_html_node_text_depth(node: &HtmlNode, out: &mut String, depth: usize) {
    if depth >= HTML_MAX_NESTING_DEPTH {
        return;
    }
    match node {
        HtmlNode::Text(t) => out.push_str(&t.text),
        HtmlNode::Element(el) => {
            if el.tag == "rp" {
                return;
            }
            for child in &el.children {
                collect_html_node_text_depth(child, out, depth + 1);
            }
        }
    }
}

/// 将 HTML 块内的 `<ruby>` 渲染为上下叠排的原生注音组件（`<rp>` 忽略）。
fn render_html_ruby(el: &HtmlElement, inherit: TextInherit) -> AnyElement {
    let mut segs: Vec<(String, String)> = Vec::new();
    let mut cur_base = String::new();
    let mut cur_rt = String::new();
    for child in &el.children {
        match child {
            HtmlNode::Text(t) => {
                if !cur_rt.is_empty() {
                    segs.push((std::mem::take(&mut cur_base), std::mem::take(&mut cur_rt)));
                }
                cur_base.push_str(&t.text);
            }
            HtmlNode::Element(sub) => match sub.tag.as_str() {
                "rp" => {}
                "rt" => {
                    collect_html_node_text(child, &mut cur_rt);
                    segs.push((std::mem::take(&mut cur_base), std::mem::take(&mut cur_rt)));
                }
                _ => {
                    if !cur_rt.is_empty() {
                        segs.push((std::mem::take(&mut cur_base), std::mem::take(&mut cur_rt)));
                    }
                    collect_html_node_text(child, &mut cur_base);
                }
            },
        }
    }
    if !cur_base.is_empty() || !cur_rt.is_empty() {
        segs.push((cur_base, cur_rt));
    }
    let rt_size = (inherit.font_size * 0.56).max(9.0);
    let mut row = div().flex().items_end().gap(px(1.0));
    for (base, rt) in segs {
        row = row.child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .child(
                    div()
                        .text_size(px(rt_size))
                        .line_height(px(rt_size * 1.15))
                        .text_color(inherit.color.opacity(0.82))
                        .child(rt),
                )
                .child(
                    div()
                        .text_size(px(inherit.font_size))
                        .line_height(px((inherit.font_size * 1.35).max(18.0)))
                        .text_color(inherit.color)
                        .child(base),
                ),
        );
    }
    row.into_any_element()
}

fn render_inline_text_group(
    nodes: &[&HtmlNode],
    inherit: TextInherit,
    depth: usize,
    ctx: &mut RenderCtx<'_>,
) -> AnyElement {
    let mut builder = InlineBuilder {
        text: String::new(),
        runs: Vec::new(),
        links: Vec::new(),
        src_map: Vec::new(),
        theme: ctx.theme,
    };
    for node in nodes {
        builder.collect(node, inherit, None, depth);
    }
    builder.finish();
    if builder.text.is_empty() {
        return div().h_0().into_any_element();
    }

    let active_selection = match &ctx.selection {
        HtmlSelectionSource::None => None,
        HtmlSelectionSource::SourceRel(rel_range) => {
            source_range_to_rendered(&builder.src_map, rel_range.clone())
        }
    };
    let line_height = px((inherit.font_size * 1.55).max(20.0));
    let align = match inherit.align {
        Some(HtmlAlign::Center) => TextAlign::Center,
        Some(HtmlAlign::Right) => TextAlign::Right,
        _ => TextAlign::Left,
    };
    let selectable = SelectableHtmlText {
        text: builder.text.into(),
        runs: builder.runs,
        font_size: px(inherit.font_size),
        line_height,
        align,
        links: builder.links,
        src_map: builder.src_map,
        selection_color: ctx.selection_color,
        active_selection,
        measure_only: ctx.measure_only,
        layout_sink: ctx.layout_sink.clone(),
        table_cell: ctx.current_table_cell,
    };

    let mut wrap = div()
        .w_full()
        .cursor(CursorStyle::IBeam)
        .text_size(px(inherit.font_size))
        .line_height(line_height)
        .text_color(inherit.color);
    if inherit.align == Some(HtmlAlign::Center) {
        wrap = wrap.text_center();
    } else if inherit.align == Some(HtmlAlign::Right) {
        wrap = wrap.text_right();
    }
    wrap.child(selectable).into_any_element()
}

/// 将渲染文本偏移映射回相对 HTML 块起点的源码字节偏移。
pub(super) fn rendered_to_source(src_map: &[HtmlTextSpan], offset: usize) -> Option<usize> {
    let first = src_map.first()?;
    if offset <= first.local.start {
        return Some(first.source.start);
    }
    let last = src_map.last()?;
    if offset >= last.local.end {
        return Some(last.source.end);
    }
    for span in src_map {
        if offset >= span.local.start && offset <= span.local.end {
            if span.local.len() == span.source.len() {
                return Some(span.source.start + (offset - span.local.start));
            }
            return Some(if offset - span.local.start <= span.local.end - offset {
                span.source.start
            } else {
                span.source.end
            });
        }
    }
    Some(last.source.end)
}

/// 将相对 HTML 块起点的源码选区映射回渲染文本字节区间。
pub(super) fn source_range_to_rendered(
    src_map: &[HtmlTextSpan],
    rel_range: Range<usize>,
) -> Option<Range<usize>> {
    if rel_range.is_empty() {
        return None;
    }
    let mut min_r = usize::MAX;
    let mut max_r = 0usize;
    for span in src_map {
        if span.source.end <= rel_range.start || span.source.start >= rel_range.end {
            continue;
        }
        let (r_start, r_end) = if span.local.len() == span.source.len() {
            let s = span.local.start + rel_range.start.saturating_sub(span.source.start);
            let e = span.local.start + (rel_range.end.min(span.source.end) - span.source.start);
            (s, e)
        } else {
            (span.local.start, span.local.end)
        };
        if r_start < r_end {
            min_r = min_r.min(r_start);
            max_r = max_r.max(r_end);
        }
    }
    (min_r < max_r).then_some(min_r..max_r)
}

fn subline_align_x(align: TextAlign, bounds_w: Pixels, sub_w: Pixels) -> Pixels {
    match align {
        TextAlign::Center => (bounds_w - sub_w).max(px(0.)) * 0.5,
        TextAlign::Right => (bounds_w - sub_w).max(px(0.)),
        TextAlign::Left => px(0.),
    }
}

fn for_each_wrapped_subline_span(
    lines: &[WrappedLine],
    bounds: Bounds<Pixels>,
    line_height: Pixels,
    align: TextAlign,
    span: &Range<usize>,
    mut f: impl FnMut(Bounds<Pixels>),
) {
    let mut line_start = 0usize;
    let mut y = bounds.top();
    for line in lines {
        let unwrapped = &line.unwrapped_layout;
        let line_len = line.len();
        let line_end = line_start + line_len;
        let wraps = line.wrap_boundaries();
        let subline_count = wraps.len() + 1;
        if span.end > line_start && span.start < line_end {
            let local_start = span.start.saturating_sub(line_start);
            let local_end = (span.end - line_start).min(line_len);
            for sub_ix in 0..subline_count {
                let (sub_start_ix, sub_start_x) = if sub_ix == 0 {
                    (0, px(0.))
                } else {
                    let b = wraps[sub_ix - 1];
                    let g = &unwrapped.runs[b.run_ix].glyphs[b.glyph_ix];
                    (g.index, g.position.x)
                };
                let (sub_end_ix, sub_end_x) = if sub_ix < wraps.len() {
                    let b = wraps[sub_ix];
                    let g = &unwrapped.runs[b.run_ix].glyphs[b.glyph_ix];
                    (g.index, g.position.x)
                } else {
                    (unwrapped.len, unwrapped.width)
                };
                let seg_start = local_start.max(sub_start_ix);
                let seg_end = local_end.min(sub_end_ix);
                if seg_start >= seg_end {
                    continue;
                }
                let align_x = subline_align_x(align, bounds.size.width, sub_end_x - sub_start_x);
                let sub_y = y + line_height * sub_ix as f32;
                let x0 = bounds.left() + align_x + (unwrapped.x_for_index(seg_start) - sub_start_x);
                let x1 = bounds.left()
                    + align_x
                    + if seg_end == sub_end_ix {
                        sub_end_x - sub_start_x
                    } else {
                        unwrapped.x_for_index(seg_end) - sub_start_x
                    };
                f(Bounds::new(
                    point(x0, sub_y),
                    size((x1 - x0).max(px(1.)), line_height),
                ));
            }
        }
        y += line.size(line_height).height;
        // 换行符 `\n` 占 1 字节但不在 `WrappedLine::len()` 计数内。
        line_start = line_end + 1;
    }
}

pub(super) fn hit_html_segment(
    seg: &HtmlTextSegmentLayout,
    position: Point<Pixels>,
) -> (usize, Option<usize>) {
    let mut line_start = 0usize;
    let mut y = seg.bounds.top();
    let Some(last_ix) = seg.lines.len().checked_sub(1) else {
        return (0, rendered_to_source(&seg.src_map, 0));
    };
    let clamped_y = position
        .y
        .clamp(seg.bounds.top(), (seg.bounds.bottom() - px(1.)).max(seg.bounds.top()));
    for (ix, line) in seg.lines.iter().enumerate() {
        let h = line.size(seg.line_height).height;
        if clamped_y < y + h || ix == last_ix {
            let wraps = line.wrap_boundaries();
            let subline_count = wraps.len() + 1;
            let sub_ix = (((clamped_y - y) / seg.line_height).floor().max(0.) as usize)
                .min(subline_count.saturating_sub(1));
            let unwrapped = &line.unwrapped_layout;
            let (sub_start_ix, sub_start_x) = if sub_ix == 0 {
                (0, px(0.))
            } else {
                let b = wraps[sub_ix - 1];
                let g = &unwrapped.runs[b.run_ix].glyphs[b.glyph_ix];
                (g.index, g.position.x)
            };
            let (sub_end_ix, sub_end_x) = if sub_ix < wraps.len() {
                let b = wraps[sub_ix];
                let g = &unwrapped.runs[b.run_ix].glyphs[b.glyph_ix];
                (g.index, g.position.x)
            } else {
                (unwrapped.len, unwrapped.width)
            };
            let align_x = subline_align_x(seg.align, seg.bounds.size.width, sub_end_x - sub_start_x);
            let local_x = (position.x - seg.bounds.left() - align_x + sub_start_x)
                .clamp(sub_start_x, sub_end_x);
            let within = unwrapped
                .closest_index_for_x(local_x)
                .clamp(sub_start_ix, sub_end_ix);
            let rendered_offset = line_start + within;
            return (
                rendered_offset,
                rendered_to_source(&seg.src_map, rendered_offset),
            );
        }
        y += h;
        line_start += line.len() + 1;
    }
    (0, rendered_to_source(&seg.src_map, 0))
}

fn horiz_dist_to_bounds(x: Pixels, bounds: Bounds<Pixels>) -> Pixels {
    if x < bounds.left() {
        bounds.left() - x
    } else if x > bounds.right() {
        x - bounds.right()
    } else {
        px(0.)
    }
}

fn vert_dist_to_bounds(y: Pixels, bounds: Bounds<Pixels>) -> Pixels {
    if y < bounds.top() {
        bounds.top() - y
    } else if y > bounds.bottom() {
        y - bounds.bottom()
    } else {
        px(0.)
    }
}

pub(super) fn html_segments_bounds(segments: &[HtmlTextSegmentLayout]) -> Option<Bounds<Pixels>> {
    let mut iter = segments.iter().filter(|s| s.bounds.size.height > px(0.));
    let first = iter.next()?.bounds;
    let mut left = first.left();
    let mut top = first.top();
    let mut right = first.right();
    let mut bottom = first.bottom();
    for seg in iter {
        left = left.min(seg.bounds.left());
        top = top.min(seg.bounds.top());
        right = right.max(seg.bounds.right());
        bottom = bottom.max(seg.bounds.bottom());
    }
    Some(Bounds::new(
        point(left, top),
        size((right - left).max(px(0.)), (bottom - top).max(px(0.))),
    ))
}

/// 从折叠态 HTML 块（含 HTML `<table>`）的渲染段中提取与文档源码选区 `sel` 对应的可读文本。
///
/// 表格同行不同单元格以 `\t` 分隔，不同行或普通段落以 `\n` 分隔。
pub(super) fn extract_html_selection_text(
    segments: &[HtmlTextSegmentLayout],
    block_start: usize,
    sel: Range<usize>,
) -> Option<String> {
    if sel.is_empty() || segments.is_empty() {
        return None;
    }
    let rel_start = sel.start.saturating_sub(block_start);
    let rel_end = sel.end.saturating_sub(block_start);
    if rel_start >= rel_end {
        return None;
    }
    let mut out = String::new();
    let mut prev_cell: Option<(usize, usize)> = None;
    let mut has_any = false;
    for seg in segments {
        let Some(rendered) = source_range_to_rendered(&seg.src_map, rel_start..rel_end) else {
            continue;
        };
        let text = seg.text.as_ref();
        let s = rendered.start.min(text.len());
        let e = rendered.end.min(text.len());
        if s >= e || !text.is_char_boundary(s) || !text.is_char_boundary(e) {
            continue;
        }
        let slice = &text[s..e];
        if slice.is_empty() {
            continue;
        }
        if has_any {
            match (prev_cell, seg.table_cell) {
                (Some((pr, pc)), Some((r, c))) if pr == r && pc != c => out.push('\t'),
                _ => out.push('\n'),
            }
        }
        out.push_str(slice);
        prev_cell = seg.table_cell;
        has_any = true;
    }
    has_any.then_some(out)
}

pub(super) fn html_segment_word_source_range(
    seg: &HtmlTextSegmentLayout,
    block_start: usize,
    rendered_off: usize,
) -> Option<Range<usize>> {
    let text = seg.text.as_ref();
    if text.is_empty() {
        return None;
    }
    let mut local = rendered_off.min(text.len());
    while local > 0 && !text.is_char_boundary(local) {
        local -= 1;
    }
    let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let mut s = local;
    while s > 0 {
        let Some(ch) = text[..s].chars().next_back() else {
            break;
        };
        if !is_word(ch) {
            break;
        }
        s -= ch.len_utf8();
    }
    let mut e = local;
    while e < text.len() {
        let Some(ch) = text[e..].chars().next() else {
            break;
        };
        if !is_word(ch) {
            break;
        }
        e += ch.len_utf8();
    }
    if s == e && e < text.len() {
        e += text[e..].chars().next().map_or(0, char::len_utf8);
    }
    let src_s = block_start + rendered_to_source(&seg.src_map, s)?;
    let src_e = block_start + rendered_to_source(&seg.src_map, e)?;
    (src_s < src_e).then_some(src_s..src_e)
}

pub(super) fn html_segment_full_source_range(
    seg: &HtmlTextSegmentLayout,
    block_start: usize,
) -> Option<Range<usize>> {
    let first = seg.src_map.first()?;
    let last = seg.src_map.last()?;
    let start = block_start + first.source.start;
    let end = block_start + last.source.end;
    (start < end).then_some(start..end)
}

pub(super) fn hit_html_segments(
    segments: &[HtmlTextSegmentLayout],
    position: Point<Pixels>,
    nearest: bool,
) -> Option<(usize, usize, Option<usize>)> {
    if segments.is_empty() {
        return None;
    }
    if let Some((ix, seg)) = segments
        .iter()
        .enumerate()
        .find(|(_, seg)| seg.bounds.contains(&position))
    {
        let (off, src) = hit_html_segment(seg, position);
        return Some((ix, off, src));
    }
    // 同水平带内按 X 距离最近选取，防止 HTML <table> 单元格间隙总是回退到该行第 0 列。
    if let Some((ix, seg)) = segments
        .iter()
        .enumerate()
        .filter(|(_, seg)| seg.bounds.top() <= position.y && position.y <= seg.bounds.bottom())
        .min_by_key(|(_, seg)| horiz_dist_to_bounds(position.x, seg.bounds))
    {
        let (off, src) = hit_html_segment(seg, position);
        return Some((ix, off, src));
    }
    if !nearest {
        return None;
    }
    let (ix, seg) = segments.iter().enumerate().min_by_key(|(_, seg)| {
        (
            vert_dist_to_bounds(position.y, seg.bounds),
            horiz_dist_to_bounds(position.x, seg.bounds),
        )
    })?;
    let (off, src) = hit_html_segment(seg, position);
    Some((ix, off, src))
}

pub(super) fn hit_html_link(
    segments: &[HtmlTextSegmentLayout],
    position: Point<Pixels>,
) -> Option<String> {
    let seg = segments.iter().find(|seg| seg.bounds.contains(&position))?;
    if seg.links.is_empty() {
        return None;
    }
    let (off, _) = hit_html_segment(seg, position);
    seg.links
        .iter()
        .find(|(range, _)| range.contains(&off))
        .map(|(_, url)| url.clone())
}

struct SelectableHtmlText {
    text: SharedString,
    runs: Vec<TextRun>,
    font_size: Pixels,
    line_height: Pixels,
    align: TextAlign,
    links: Vec<(Range<usize>, String)>,
    src_map: Vec<HtmlTextSpan>,
    selection_color: Hsla,
    active_selection: Option<Range<usize>>,
    measure_only: bool,
    layout_sink: HtmlBlockSegments,
    table_cell: Option<(usize, usize)>,
}

struct SelectableHtmlPrepaint {
    lines: Vec<WrappedLine>,
    link_hitboxes: Vec<Hitbox>,
}

impl Element for SelectableHtmlText {
    type RequestLayoutState = Rc<RefCell<Option<Vec<WrappedLine>>>>;
    type PrepaintState = SelectableHtmlPrepaint;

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
        _: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let text = self.text.clone();
        let runs = self.runs.clone();
        let font_size = self.font_size;
        let line_height = self.line_height;
        let shaped_slot: Rc<RefCell<Option<Vec<WrappedLine>>>> = Rc::new(RefCell::new(None));
        let shaped_measure = shaped_slot.clone();
        let style = Style {
            size: Size {
                width: relative(1.).into(),
                height: Length::Auto,
            },
            ..Style::default()
        };
        let layout_id = window.request_measured_layout(
            style,
            move |known_dimensions, available_space, window, _| {
                let wrap_width = known_dimensions.width.or_else(|| match available_space.width {
                    AvailableSpace::Definite(w) => Some(w),
                    AvailableSpace::MinContent => Some(px(1.)),
                    AvailableSpace::MaxContent => None,
                });
                let lines = window
                    .text_system()
                    .shape_text(text.clone(), font_size, &runs, wrap_width, None)
                    .map(|lines| lines.into_iter().collect::<Vec<_>>())
                    .unwrap_or_default();
                let mut max_w = px(0.);
                let mut total_h = px(0.);
                for line in &lines {
                    let sz = line.size(line_height);
                    max_w = max_w.max(sz.width);
                    total_h += sz.height;
                }
                let width = wrap_width.unwrap_or(max_w);
                *shaped_measure.borrow_mut() = Some(lines);
                size(width, total_h.max(line_height))
            },
        );
        (layout_id, shaped_slot)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        shaped_slot: &mut Self::RequestLayoutState,
        window: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
        let lines = shaped_slot.borrow_mut().take().unwrap_or_default();
        let mut link_hitboxes = Vec::new();
        if !self.measure_only {
            for (range, _) in &self.links {
                for_each_wrapped_subline_span(
                    &lines,
                    bounds,
                    self.line_height,
                    self.align,
                    range,
                    |rect| {
                        link_hitboxes.push(window.insert_hitbox(rect, HitboxBehavior::Normal));
                    },
                );
            }
            self.layout_sink.borrow_mut().push(HtmlTextSegmentLayout {
                bounds,
                text: self.text.clone(),
                lines: lines.clone(),
                line_height: self.line_height,
                align: self.align,
                src_map: self.src_map.clone(),
                links: self.links.clone(),
                table_cell: self.table_cell,
            });
        }
        SelectableHtmlPrepaint {
            lines,
            link_hitboxes,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        for hitbox in &prepaint.link_hitboxes {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        }
        if let Some(sel) = &self.active_selection {
            for_each_wrapped_subline_span(
                &prepaint.lines,
                bounds,
                self.line_height,
                self.align,
                sel,
                |rect| {
                    window.paint_quad(fill(rect, self.selection_color));
                },
            );
        }
        let mut origin = bounds.origin;
        for line in &prepaint.lines {
            let _ = line.paint(origin, self.line_height, self.align, None, window, cx);
            origin.y += line.size(self.line_height).height;
        }
    }
}

impl IntoElement for SelectableHtmlText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

pub(super) fn open_html_link(
    editor: &mut EditorView,
    url: &str,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some(fragment) = trimmed.strip_prefix('#') {
        if let Some(pos) = editor.editor.parsed.heading_anchor(fragment) {
            editor.jump_top(pos, window, cx);
        }
        return;
    }
    if let Some(pumice_storage::ResolvedPicture::Local(path)) = editor.resolve_picture(trimmed) {
        let uri = format!("file:///{}", path.to_string_lossy().replace('\\', "/"));
        cx.open_url(&uri);
    } else {
        cx.open_url(trimmed);
    }
}

fn render_block_element(
    el: &HtmlElement,
    inherit: TextInherit,
    depth: usize,
    ctx: &mut RenderCtx<'_>,
    cx: &App,
) -> Option<AnyElement> {
    if el.style.display == Some(HtmlDisplay::None) || depth >= HTML_MAX_NESTING_DEPTH {
        return None;
    }
    match el.tag.as_str() {
        "video" => return Some(render_video_card(el, ctx, cx)),
        "audio" => return Some(render_audio_card(el, ctx)),
        "iframe" | "embed" | "object" => return Some(render_iframe_card(el, ctx)),
        "svg" => return Some(render_html_svg(el, inherit, false, ctx)),
        "hr" => {
            return Some(
                div()
                    .w_full()
                    .my(px(8.))
                    .h(px(1.))
                    .bg(ctx.theme.borders.subtle)
                    .into_any_element(),
            );
        }
        "table" => return Some(render_html_table(el, inherit, depth, ctx, cx)),
        "ul" | "ol" => return Some(render_html_list(el, el.tag == "ol", inherit, depth, ctx, cx)),
        _ => {}
    }

    let mut next = inherit.merge_block(&el.style);
    let mut container = div().w_full().flex().flex_col();

    match el.tag.as_str() {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = el.tag[1..].parse::<u8>().unwrap_or(3);
            let (sz, _) = ctx.editor.scale.heading(level);
            if el.style.font_size.is_none() {
                next.font_size = clamp_html_font_size(sz);
            }
            if el.style.bold.is_none() {
                next.bold = true;
            }
            container = container.pt(px(4.)).pb(px(2.));
        }
        "p" => {
            container = container.py(px(2.));
        }
        "center" => {
            next.align = Some(HtmlAlign::Center);
            container = container.items_center();
        }
        "blockquote" => {
            if el.style.color.is_none() {
                next.color = ctx.theme.text.secondary.into();
            }
            container = container
                .border_l(px(4.))
                .border_color(ctx.theme.borders.strong)
                .pl(px(14.))
                .py(px(2.));
        }
        "pre" => {
            next.mono = true;
            next.font_size = clamp_html_font_size(ctx.editor.scale.code_font_size());
            container = container
                .bg(ctx.theme.surfaces.code_bg)
                .border_1()
                .border_color(ctx.theme.borders.subtle)
                .rounded(px(4.))
                .px(px(12.))
                .py(px(10.));
        }
        "details" => {
            let block_start = ctx.block_start;
            let expanded = el.has_attr("open") ^ ctx.editor.is_details_toggled(block_start);
            let mut summary_el: Option<&HtmlElement> = None;
            let mut rest_nodes: Vec<HtmlNode> = Vec::new();
            for child in &el.children {
                if summary_el.is_none()
                    && let HtmlNode::Element(sub) = child
                    && sub.tag == "summary"
                {
                    summary_el = Some(sub);
                } else {
                    rest_nodes.push(child.clone());
                }
            }
            let mut summary_inherit = next;
            if let Some(sum) = summary_el {
                summary_inherit = next.merge_block(&sum.style);
                if sum.style.bold.is_none() {
                    summary_inherit.bold = true;
                }
            } else {
                summary_inherit.bold = true;
            }
            let summary_children = if let Some(sum) = summary_el {
                render_node_list(&sum.children, summary_inherit, depth + 1, ctx, cx)
            } else {
                vec![
                    div()
                        .text_size(px(summary_inherit.font_size))
                        .font_weight(FontWeight::BOLD)
                        .text_color(summary_inherit.color)
                        .child("详细信息")
                        .into_any_element(),
                ]
            };
            let owner = ctx.entity.clone();
            let summary_row = div()
                .id(("html-details-summary", block_start))
                .w_full()
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    owner.update(cx, |ed, cx| {
                        ed.toggle_details(block_start, cx);
                    });
                })
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(summary_inherit.font_size))
                        .text_color(ctx.theme.text.secondary)
                        .child(if expanded { "▾" } else { "▸" }),
                )
                .child(div().flex_1().min_w_0().children(summary_children));

            let mut container = apply_box_style(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .border_1()
                    .border_color(ctx.theme.borders.subtle)
                    .rounded(px(4.))
                    .px(px(12.))
                    .py(px(8.)),
                &el.style,
                ctx.avail_w,
            )
            .child(summary_row);
            if expanded {
                let body_children = render_node_list(&rest_nodes, next, depth + 1, ctx, cx);
                container = container.children(body_children);
            }
            return Some(container.into_any_element());
        }
        "summary" => {
            if el.style.bold.is_none() {
                next.bold = true;
            }
        }
        _ => {}
    }

    container = apply_box_style(container, &el.style, ctx.avail_w);
    if el.style.display == Some(HtmlDisplay::Flex) {
        container = container.flex_row().flex_wrap().items_center();
        if let Some(gap) = el.style.gap.filter(|g| g.is_finite()) {
            container = container.gap(px(gap.clamp(0.0, HTML_SPACING_MAX)));
        }
    } else if let Some(gap) = el.style.gap.filter(|g| g.is_finite()) {
        container = container.gap(px(gap.clamp(0.0, HTML_SPACING_MAX)));
    } else {
        container = container.gap(px(4.));
    }

    let children = render_node_list(&el.children, next, depth + 1, ctx, cx);
    Some(container.children(children).into_any_element())
}

fn apply_box_style(mut el: Div, style: &HtmlStyle, avail_w: f32) -> Div {
    let avail_w = if avail_w.is_finite() {
        avail_w.clamp(1.0, IMAGE_DIM_MAX_PX)
    } else {
        640.0
    };
    let safe_spacing = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, HTML_SPACING_MAX)
        } else {
            0.0
        }
    };
    let safe_border = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, HTML_BORDER_WIDTH_MAX)
        } else {
            0.0
        }
    };
    if let Some(bg) = style.background {
        el = el.bg(bg.to_gpui());
    }
    if let Some(r) = style.border_radius.filter(|v| v.is_finite()) {
        el = el.rounded(px(r.clamp(0.0, HTML_BORDER_RADIUS_MAX)));
    }
    if let Some(t) = style.padding.top {
        el = el.pt(px(safe_spacing(t)));
    }
    if let Some(r) = style.padding.right {
        el = el.pr(px(safe_spacing(r)));
    }
    if let Some(b) = style.padding.bottom {
        el = el.pb(px(safe_spacing(b)));
    }
    if let Some(l) = style.padding.left {
        el = el.pl(px(safe_spacing(l)));
    }
    if let Some(t) = style.margin.top {
        el = el.mt(px(safe_spacing(t)));
    }
    if let Some(r) = style.margin.right {
        el = el.mr(px(safe_spacing(r)));
    }
    if let Some(b) = style.margin.bottom {
        el = el.mb(px(safe_spacing(b)));
    }
    if let Some(l) = style.margin.left {
        el = el.ml(px(safe_spacing(l)));
    }
    if let Some((w, c)) = style.border_top {
        let w = safe_border(w);
        if w > 0.0 {
            el = el.border_t(px(w));
            if let Some(c) = c {
                el = el.border_color(c.to_gpui());
            }
        }
    }
    if let Some((w, c)) = style.border_right {
        let w = safe_border(w);
        if w > 0.0 {
            el = el.border_r(px(w));
            if let Some(c) = c {
                el = el.border_color(c.to_gpui());
            }
        }
    }
    if let Some((w, c)) = style.border_bottom {
        let w = safe_border(w);
        if w > 0.0 {
            el = el.border_b(px(w));
            if let Some(c) = c {
                el = el.border_color(c.to_gpui());
            }
        }
    }
    if let Some((w, c)) = style.border_left {
        let w = safe_border(w);
        if w > 0.0 {
            el = el.border_l(px(w));
            if let Some(c) = c {
                el = el.border_color(c.to_gpui());
            }
        }
    }
    if let Some(w) = style.width {
        let px_w = match w {
            CssLength::Px(v) if v.is_finite() => v.clamp(1.0, avail_w),
            CssLength::Percent(p) if p.is_finite() => {
                (avail_w * (p.clamp(0.0, 100.0) / 100.0)).clamp(1.0, avail_w)
            }
            _ => avail_w,
        };
        el = el.w(px(px_w));
    }
    if let Some(mw) = style.max_width {
        let px_w = match mw {
            CssLength::Px(v) if v.is_finite() => v.clamp(1.0, avail_w),
            CssLength::Percent(p) if p.is_finite() => {
                (avail_w * (p.clamp(0.0, 100.0) / 100.0)).clamp(1.0, avail_w)
            }
            _ => avail_w,
        };
        el = el.max_w(px(px_w));
    }
    if let Some(h) = style.height.filter(|v| v.is_finite() && *v > 0.0) {
        el = el.min_h(px(h.clamp(1.0, HTML_BOX_HEIGHT_MAX)));
    }
    el
}

fn render_html_list(
    el: &HtmlElement,
    ordered: bool,
    inherit: TextInherit,
    depth: usize,
    ctx: &mut RenderCtx<'_>,
    cx: &App,
) -> AnyElement {
    let next = inherit.merge_block(&el.style);
    let mut rows = Vec::new();
    let mut index = 1usize;
    for child in &el.children {
        let HtmlNode::Element(li) = child else {
            continue;
        };
        if li.tag != "li" {
            continue;
        }
        let li_inherit = next.merge_block(&li.style);
        let li_children = render_node_list(&li.children, li_inherit, depth + 1, ctx, cx);
        let line_h = px((li_inherit.font_size * 1.55).max(20.));
        let marker_el = if ordered {
            div()
                .min_w(px((li_inherit.font_size * 1.25).max(20.)))
                .h(line_h)
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_end()
                .font(ctx.theme.tabular_font())
                .text_size(px(li_inherit.font_size))
                .line_height(line_h)
                .whitespace_nowrap()
                .text_color(ctx.theme.text.secondary)
                .child(format!("{index}."))
                .into_any_element()
        } else {
            let bullet_size = px((li_inherit.font_size * 0.42).round().max(5.));
            div()
                .w(px(20.))
                .h(line_h)
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .size(bullet_size)
                        .rounded_full()
                        .bg(ctx.theme.text.secondary),
                )
                .into_any_element()
        };
        index += 1;
        rows.push(
            div()
                .w_full()
                .flex()
                .items_start()
                .gap(if ordered {
                    px(li_inherit.font_size * 0.4)
                } else {
                    px(8.)
                })
                .pl(px(8.))
                .child(marker_el)
                .child(div().flex_1().flex().flex_col().gap(px(2.)).children(li_children))
                .into_any_element(),
        );
    }
    apply_box_style(div().w_full().flex().flex_col().gap(px(4.)), &el.style, ctx.avail_w)
        .children(rows)
        .into_any_element()
}

const MAX_HTML_TABLE_SPAN: usize = 32;
const MAX_HTML_TABLE_COLS: usize = 64;
const MAX_HTML_TABLE_CELLS: usize = 2000;

/// HTML5 表格网格中单个单元格的精确落位信息（0-indexed 行/列与跨行/跨列数）。
#[derive(Clone, Debug)]
struct PlacedTableCell<'a> {
    el: &'a HtmlElement,
    tr_style: &'a HtmlStyle,
    row: usize,
    col: usize,
    rowspan: usize,
    colspan: usize,
    is_th: bool,
    border_top: bool,
    border_right: bool,
    border_bottom: bool,
    border_left: bool,
}

struct HtmlTableLayout<'a> {
    caption: Option<&'a HtmlElement>,
    rows: usize,
    cols: usize,
    cells: Vec<PlacedTableCell<'a>>,
}

/// 按 HTML5 非负整数解析规则提取前导 ASCII 数字（忽略首部空白与尾随非数字字符）。
fn parse_html_non_negative_int(raw: &str) -> Option<usize> {
    let trimmed = raw.trim_start();
    let digits = trimmed
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    (digits > 0)
        .then(|| trimmed[..digits].parse::<usize>().ok())
        .flatten()
}

/// 按 HTML5 规范解析 `colspan`（缺失、非法或 `0` 回退为 `1`，限制上限避免异常超大值）。
fn parse_html_colspan(el: &HtmlElement) -> usize {
    el.attr("colspan")
        .and_then(parse_html_non_negative_int)
        .filter(|&n| n >= 1)
        .unwrap_or(1)
        .min(MAX_HTML_TABLE_SPAN)
}

/// 按 HTML5 规范解析 `rowspan`：
/// - 缺失或非法回退为 `1`；
/// - `0` 跨至当前行组（`thead` / `tbody` / `tfoot`）末行；
/// - 正整数自动截断至当前行组剩余行数，防止跨行组溢出产生空幽灵行。
fn parse_html_rowspan(el: &HtmlElement, remaining_in_group: usize) -> usize {
    let remaining = remaining_in_group.max(1);
    match el.attr("rowspan").and_then(parse_html_non_negative_int) {
        Some(0) => remaining,
        Some(n) => n.min(remaining).min(MAX_HTML_TABLE_SPAN),
        None => 1,
    }
}

/// 按 HTML5 §4.9.12「Forming a table」算法解析 `<thead>`/`<tbody>`/`<tfoot>`/直接 `<tr>`
/// 与 `colspan`/`rowspan`，输出无重叠冲突的二维网格布局与折叠边框标记。
fn build_html_table_layout<'a>(table: &'a HtmlElement) -> HtmlTableLayout<'a> {
    let mut caption: Option<&'a HtmlElement> = None;
    let mut thead_groups: Vec<Vec<&'a HtmlElement>> = Vec::new();
    let mut body_groups: Vec<Vec<&'a HtmlElement>> = Vec::new();
    let mut tfoot_groups: Vec<Vec<&'a HtmlElement>> = Vec::new();
    let mut loose_trs: Vec<&'a HtmlElement> = Vec::new();

    let flush_loose = |loose: &mut Vec<&'a HtmlElement>, bodies: &mut Vec<Vec<&'a HtmlElement>>| {
        if !loose.is_empty() {
            bodies.push(std::mem::take(loose));
        }
    };

    for child in &table.children {
        let HtmlNode::Element(sec) = child else {
            continue;
        };
        match sec.tag.as_str() {
            "caption" => {
                if caption.is_none() {
                    caption = Some(sec);
                }
            }
            "tr" => loose_trs.push(sec),
            "thead" | "tbody" | "tfoot" => {
                flush_loose(&mut loose_trs, &mut body_groups);
                let rows: Vec<&'a HtmlElement> = sec
                    .children
                    .iter()
                    .filter_map(|sub| match sub {
                        HtmlNode::Element(tr) if tr.tag == "tr" => Some(tr),
                        _ => None,
                    })
                    .collect();
                if !rows.is_empty() {
                    match sec.tag.as_str() {
                        "thead" => thead_groups.push(rows),
                        "tbody" => body_groups.push(rows),
                        _ => tfoot_groups.push(rows),
                    }
                }
            }
            _ => {}
        }
    }
    flush_loose(&mut loose_trs, &mut body_groups);

    let ordered_groups: Vec<(bool, Vec<&'a HtmlElement>)> = thead_groups
        .into_iter()
        .map(|g| (true, g))
        .chain(body_groups.into_iter().map(|g| (false, g)))
        .chain(tfoot_groups.into_iter().map(|g| (false, g)))
        .collect();

    let total_rows: usize = ordered_groups.iter().map(|(_, g)| g.len()).sum();
    if total_rows == 0 {
        return HtmlTableLayout {
            caption,
            rows: 0,
            cols: 0,
            cells: Vec::new(),
        };
    }

    let mut occupied: Vec<Vec<bool>> = vec![Vec::new(); total_rows];
    let mut cells: Vec<PlacedTableCell<'a>> = Vec::new();
    let mut total_cols = 0usize;
    let mut global_row = 0usize;

    'groups: for (in_thead, group) in ordered_groups {
        let group_len = group.len();
        for (group_row_idx, tr) in group.into_iter().enumerate() {
            if cells.len() >= MAX_HTML_TABLE_CELLS {
                break 'groups;
            }
            let remaining = group_len - group_row_idx;
            let mut col = 0usize;
            for cell_node in &tr.children {
                if cells.len() >= MAX_HTML_TABLE_CELLS {
                    break 'groups;
                }
                let HtmlNode::Element(cell) = cell_node else {
                    continue;
                };
                if !matches!(cell.tag.as_str(), "th" | "td") {
                    continue;
                }
                while col < occupied[global_row].len() && occupied[global_row][col] {
                    col += 1;
                }
                if col >= MAX_HTML_TABLE_COLS {
                    break;
                }
                let colspan = parse_html_colspan(cell).min(MAX_HTML_TABLE_COLS - col);
                let rowspan = parse_html_rowspan(cell, remaining);
                let col_end = col + colspan;
                total_cols = total_cols.max(col_end).min(MAX_HTML_TABLE_COLS);
                for occ_row in &mut occupied[global_row..global_row + rowspan] {
                    if occ_row.len() < col_end {
                        occ_row.resize(col_end, false);
                    }
                    occ_row[col..col_end].fill(true);
                }
                cells.push(PlacedTableCell {
                    el: cell,
                    tr_style: &tr.style,
                    row: global_row,
                    col,
                    rowspan,
                    colspan,
                    is_th: in_thead || cell.tag == "th",
                    border_top: false,
                    border_right: false,
                    border_bottom: false,
                    border_left: false,
                });
                col = col_end;
            }
            global_row += 1;
        }
    }

    let placed_rows = cells
        .iter()
        .map(|c| c.row + c.rowspan)
        .max()
        .unwrap_or(0);
    let total_rows = placed_rows.min(total_rows);
    occupied.truncate(total_rows);

    for row in &mut occupied {
        if row.len() < total_cols {
            row.resize(total_cols, false);
        }
    }

    // 保留外层 `border_1()` 边框，单元格仅绘制内部格线（以及残缺空槽紧邻的边）。
    for cell in &mut cells {
        cell.border_right = cell.col + cell.colspan < total_cols;
        cell.border_bottom = cell.row + cell.rowspan < total_rows;
        cell.border_top = cell.row > 0
            && (cell.col..cell.col + cell.colspan).any(|c| !occupied[cell.row - 1][c]);
        cell.border_left = cell.col > 0
            && (cell.row..cell.row + cell.rowspan).any(|r| !occupied[r][cell.col - 1]);
    }

    HtmlTableLayout {
        caption,
        rows: total_rows,
        cols: total_cols,
        cells,
    }
}

fn render_html_table(
    el: &HtmlElement,
    inherit: TextInherit,
    depth: usize,
    ctx: &mut RenderCtx<'_>,
    cx: &App,
) -> AnyElement {
    let layout = build_html_table_layout(el);
    if layout.rows == 0 || layout.cols == 0 || layout.cells.is_empty() {
        return div().h_0().into_any_element();
    }

    let table_inherit = inherit.merge_block(&el.style);
    let pad_x = 10.0;
    let pad_y = 6.0;
    let min_cell_h = (table_inherit.font_size * 1.55).max(20.0) + pad_y * 2.0;
    let border_color = ctx.theme.borders.subtle;
    let grid_cols = layout.cols.min(u16::MAX as usize) as u16;

    let mut cell_els = Vec::with_capacity(layout.cells.len());
    let prev_cell = ctx.current_table_cell;
    let prev_avail_w = ctx.avail_w;

    for placed in &layout.cells {
        let cell = placed.el;
        let row_inherit = table_inherit.merge_block(placed.tr_style);
        let mut cell_inherit = row_inherit.merge_block(&cell.style);
        if placed.is_th && cell.style.bold.is_none() {
            cell_inherit.bold = true;
        }
        ctx.current_table_cell = Some((placed.row, placed.col));
        ctx.avail_w = (prev_avail_w * (placed.colspan as f32 / layout.cols as f32) - pad_x * 2.0)
            .max(32.0);
        let inner = render_node_list(&cell.children, cell_inherit, depth + 1, ctx, cx);

        let mut box_el = div()
            .col_start((placed.col + 1) as i16)
            .col_end((placed.col + placed.colspan + 1) as i16)
            .row_start((placed.row + 1) as i16)
            .row_end((placed.row + placed.rowspan + 1) as i16)
            .min_w_0()
            .min_h(px(min_cell_h))
            .flex()
            .flex_col()
            .px(px(pad_x))
            .py(px(pad_y))
            .when(placed.border_top, |d| d.border_t_1())
            .when(placed.border_right, |d| d.border_r_1())
            .when(placed.border_bottom, |d| d.border_b_1())
            .when(placed.border_left, |d| d.border_l_1())
            .border_color(border_color);

        if let Some(bg) = cell.style.background.or(placed.tr_style.background) {
            box_el = box_el.bg(bg.to_gpui());
        } else if placed.is_th {
            box_el = box_el.bg(ctx.theme.surfaces.panel_bg);
        }

        // HTML 表格单元格默认 `vertical-align: middle`，跨行合并单元格自然垂直居中。
        let valign = cell
            .style
            .vertical_align
            .or(placed.tr_style.vertical_align)
            .unwrap_or(HtmlVAlign::Middle);
        box_el = match valign {
            HtmlVAlign::Top => box_el.justify_start(),
            HtmlVAlign::Middle => box_el.justify_center(),
            HtmlVAlign::Bottom => box_el.justify_end(),
        };

        box_el = apply_box_style(box_el, &cell.style, ctx.avail_w);
        cell_els.push(box_el.children(inner).into_any_element());
    }

    ctx.current_table_cell = prev_cell;
    ctx.avail_w = prev_avail_w;

    let grid = apply_box_style(
        div()
            .w_full()
            .grid()
            .grid_cols(grid_cols)
            .rounded(px(4.))
            .overflow_hidden()
            .border_1()
            .border_color(border_color),
        &el.style,
        ctx.avail_w,
    )
    .children(cell_els);

    if let Some(cap) = layout.caption {
        let mut cap_inherit = table_inherit.merge_block(&cap.style);
        if cap.style.text_align.is_none() {
            cap_inherit.align = Some(HtmlAlign::Center);
        }
        let cap_children = render_node_list(&cap.children, cap_inherit, depth + 1, ctx, cx);
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .text_color(ctx.theme.text.secondary)
                    .children(cap_children),
            )
            .child(grid)
            .into_any_element()
    } else {
        grid.into_any_element()
    }
}

fn render_html_img(
    el: &HtmlElement,
    inherit: TextInherit,
    inline: bool,
    ctx: &mut RenderCtx<'_>,
    cx: &App,
) -> AnyElement {
    let target = el.attr("src").unwrap_or("");
    let alt = el.attr("alt").unwrap_or("");
    let status = picture::peek_picture_status(ctx.editor, target, cx);
    if status.is_source_only() {
        let raw_tag = ctx
            .raw_src
            .get(el.source.clone())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("<img src=\"{target}\" />"));
        let font_size = inherit.font_size;
        let line_height = (font_size * 1.45).max(ctx.editor.scale.body_line());
        return picture::render_picture_source_fallback(
            ctx.editor,
            target,
            raw_tag,
            &status,
            font_size,
            line_height,
            ctx.theme,
            ctx.measure_only,
        );
    }
    let sizing = PictureSizing {
        zoom: el.style.zoom,
        width: match el.style.width {
            Some(CssLength::Px(w)) => Some(w),
            _ => None,
        },
        height: el.style.height,
    };
    let seed = ctx.next_seed();
    let (_, _, image) = picture::render_embedded_picture(
        ctx.editor,
        seed,
        target,
        alt,
        sizing,
        ctx.avail_w,
        super::layout::PICTURE_MAX_H,
        inline,
        ctx.theme,
        ctx.measure_only,
        cx,
    );
    // 直接返回图片元素，避免外层未取整 `overflow_hidden` 裁掉 `paint_image` 边缘 1px 描边。
    image
}

fn rgba_to_hex(color: Rgba) -> String {
    let r = (color.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (color.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (color.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// 在后台光栅化尚未返回时，从 `<svg width/height/viewBox>` 估算稳定自然尺寸，避免首次渲染跳动。
fn estimate_svg_natural_size(el: &HtmlElement, inline: bool) -> (f32, f32) {
    let attr_w = match el.style.width {
        Some(CssLength::Px(w)) if w.is_finite() && w > 0.0 => Some(w),
        _ => None,
    };
    let attr_h = el.style.height.filter(|h| h.is_finite() && *h > 0.0);
    if let (Some(w), Some(h)) = (attr_w, attr_h) {
        return (w, h);
    }
    if let Some(vb) = el.attr("viewbox") {
        let nums: Vec<f64> = vb
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<f64>().ok())
            .collect();
        if nums.len() == 4
            && nums[2].is_finite()
            && nums[3].is_finite()
            && nums[2] > 0.0
            && nums[3] > 0.0
        {
            if let Ok((vw, vh)) = super::svg_raster::normalize_svg_logical_size(
                nums[2].min(f64::from(IMAGE_DIM_MAX_PX)) as f32,
                nums[3].min(f64::from(IMAGE_DIM_MAX_PX)) as f32,
            ) {
                return match (attr_w, attr_h) {
                    (Some(w), None) => (w, (vh * (w / vw)).max(1.0)),
                    (None, Some(h)) => ((vw * (h / vh)).max(1.0), h),
                    _ => (vw, vh),
                };
            }
        }
    }
    match (attr_w, attr_h) {
        (Some(w), None) => (w, (w * 0.5).max(1.0)),
        (None, Some(h)) => ((h * 2.0).max(1.0), h),
        _ if inline => (24.0, 24.0),
        _ => (200.0, 100.0),
    }
}

fn compute_svg_display_size(
    natural_w: f32,
    natural_h: f32,
    style: &HtmlStyle,
    avail_w: f32,
    inline: bool,
    zoom_scale: f32,
) -> (f32, f32) {
    let nat_w = if natural_w.is_finite() {
        f64::from(natural_w).max(1.0)
    } else {
        1.0
    };
    let nat_h = if natural_h.is_finite() {
        f64::from(natural_h).max(1.0)
    } else {
        1.0
    };
    let zoom_scale = if zoom_scale.is_finite() {
        f64::from(zoom_scale).max(0.25)
    } else {
        1.0
    };
    let max_w = if avail_w.is_finite() {
        f64::from(avail_w).max(16.0)
    } else {
        640.0
    };
    let dim_limit = f64::from(IMAGE_DIM_MAX_PX);
    let req_w = style.width.and_then(|w| match w {
        CssLength::Px(v) if v.is_finite() && v > 0.0 => Some(f64::from(v).clamp(1.0, dim_limit)),
        CssLength::Percent(p) if p.is_finite() && p > 0.0 => {
            Some((max_w * (f64::from(p).clamp(0.0, 100.0) / 100.0)).clamp(1.0, dim_limit))
        }
        _ => None,
    });
    let req_h = style
        .height
        .filter(|h| h.is_finite() && *h > 0.0)
        .map(|h| f64::from(h).clamp(1.0, dim_limit));
    let explicit_zoom = style
        .zoom
        .filter(|z| z.is_finite() && *z > 0.0)
        .map(|z| f64::from(z).clamp(f64::from(IMAGE_ZOOM_MIN), f64::from(IMAGE_ZOOM_MAX)));
    let has_explicit = req_w.is_some() || req_h.is_some() || explicit_zoom.is_some();

    let (mut w, mut h) = match (req_w, req_h) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, nat_h * (w / nat_w)),
        (None, Some(h)) => (nat_w * (h / nat_h), h),
        (None, None) => (nat_w, nat_h),
    };
    if let Some(z) = explicit_zoom {
        w *= z;
        h *= z;
    }
    if has_explicit {
        let cap_w = nat_w * f64::from(super::layout::PICTURE_MAX_UPSCALE);
        let cap_h = nat_h * f64::from(super::layout::PICTURE_MAX_UPSCALE);
        if req_w.is_some() && req_h.is_some() {
            w = w.min(cap_w);
            h = h.min(cap_h);
        } else {
            let down = (cap_w / w.max(1.0)).min(cap_h / h.max(1.0)).min(1.0);
            w *= down;
            h *= down;
        }
    }

    w *= zoom_scale;
    h *= zoom_scale;

    let max_h = if inline {
        f64::from(super::layout::PICTURE_INLINE_H) * zoom_scale
    } else {
        (f64::from(super::layout::PICTURE_BLOCK_MAX_H) * zoom_scale).max(64.0)
    };
    let scale = (max_w / w.max(1.0)).min(max_h / h.max(1.0)).min(1.0);
    let out_w = (w * scale).clamp(1.0, max_w);
    let out_h = (h * scale).clamp(1.0, max_h);
    (out_w as f32, out_h as f32)
}

fn render_html_svg(
    el: &HtmlElement,
    inherit: TextInherit,
    inline: bool,
    ctx: &mut RenderCtx<'_>,
) -> AnyElement {
    let Some(raw) = ctx.raw_src.get(el.outer_range.clone()) else {
        return render_svg_error(ctx, "SVG 源码区间无效".to_owned());
    };
    let xml = strip_html_quote_prefixes(raw, ctx.quote_depth, false);
    let raw_trimmed = xml.trim();
    let fg_hex = rgba_to_hex(inherit.color.into());
    let key = HtmlSvgKey {
        raw_hash: hash_raw_svg(raw_trimmed),
        raw_xml: Arc::from(raw_trimmed),
        fg_hex,
    };

    let zoom_scale = ctx.editor.scale.zoom_scale;
    let content = match ctx
        .editor
        .html
        .svg_renderer
        .get(&key, !ctx.measure_only, ctx.editing)
    {
        Some(Ok(graphic)) => {
            let (disp_w, disp_h) = compute_svg_display_size(
                graphic.width,
                graphic.height,
                &el.style,
                ctx.avail_w,
                inline,
                zoom_scale,
            );
            if ctx.measure_only {
                div().w(px(disp_w)).h(px(disp_h)).into_any_element()
            } else {
                picture::render_bounded_image(
                    ("html-svg", ctx.next_seed()),
                    graphic.image,
                    disp_w,
                    disp_h,
                    ObjectFit::Contain,
                )
            }
        }
        Some(Err(err)) => return render_svg_error(ctx, err),
        None => {
            let (nat_w, nat_h) = ctx
                .editor
                .html
                .svg_renderer
                .size_hint_for_raw(raw_trimmed)
                .unwrap_or_else(|| estimate_svg_natural_size(el, inline));
            let (disp_w, disp_h) = compute_svg_display_size(
                nat_w,
                nat_h,
                &el.style,
                ctx.avail_w,
                inline,
                zoom_scale,
            );
            div().w(px(disp_w)).h(px(disp_h)).into_any_element()
        }
    };

    if inline {
        content
    } else {
        let mut wrap = div().w_full().flex();
        wrap = match inherit.align {
            Some(HtmlAlign::Center) => wrap.justify_center(),
            Some(HtmlAlign::Right) => wrap.justify_end(),
            _ => wrap.justify_start(),
        };
        wrap.child(content).into_any_element()
    }
}

fn render_svg_error(ctx: &mut RenderCtx<'_>, error: String) -> AnyElement {
    // 编辑态利用首个光栅化错误进入现有预览宽限，折叠态仍可在对应图形位置显示错误。
    ctx.svg_error.get_or_insert_with(|| error.clone());
    html_error_text(error, ctx.theme)
}

fn extract_media_src<'a>(el: &'a HtmlElement) -> &'a str {
    if let Some(src) = el.attr("src").filter(|s| !s.trim().is_empty()) {
        return src;
    }
    for child in &el.children {
        if let HtmlNode::Element(sub) = child
            && sub.tag == "source"
            && let Some(src) = sub.attr("src").filter(|s| !s.trim().is_empty())
        {
            return src;
        }
    }
    ""
}

fn render_video_card(el: &HtmlElement, ctx: &mut RenderCtx<'_>, cx: &App) -> AnyElement {
    let src = extract_media_src(el);
    let poster = el.attr("poster").unwrap_or("");
    let mut chips = Vec::new();
    if el.has_attr("controls") {
        chips.push("controls".to_owned());
    }
    if el.has_attr("autoplay") {
        chips.push("autoplay".to_owned());
    }
    if el.has_attr("loop") {
        chips.push("loop".to_owned());
    }
    if el.has_attr("muted") {
        chips.push("muted".to_owned());
    }
    if let (Some(w), Some(h)) = (el.attr("width"), el.attr("height")) {
        chips.push(format!("{w}×{h}"));
    }

    let mut poster_loader = None;
    let poster_el = if !poster.trim().is_empty() {
        let status = picture::peek_picture_status(ctx.editor, poster, cx);
        if status.is_source_only() {
            if !ctx.measure_only && matches!(status, picture::PictureStatus::Loading) {
                poster_loader = picture::picture_loader_element(ctx.editor, poster);
            }
            None
        } else {
            let seed = ctx.next_seed();
            let (pw, ph, img) = picture::render_embedded_picture(
                ctx.editor,
                seed,
                poster,
                "video poster",
                PictureSizing::default(),
                (ctx.avail_w - 24.0).max(120.0),
                260.0,
                false,
                ctx.theme,
                ctx.measure_only,
                cx,
            );
            Some(
                div()
                    .relative()
                    .w(px(pw))
                    .h(px(ph))
                    .rounded(px(6.))
                    .overflow_hidden()
                    .child(img)
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .px(px(12.))
                                    .py(px(6.))
                                    .rounded(px(999.))
                                    .bg(hsla(0.0, 0.0, 0.08, 0.72))
                                    .text_size(px(13.))
                                    .text_color(gpui::white())
                                    .child("▶ 视频"),
                            ),
                    )
                    .into_any_element(),
            )
        }
    } else {
        None
    };

    let shell = render_media_shell("VIDEO", src, None, chips, poster_el, "打开视频", ctx);
    if let Some(loader) = poster_loader {
        div()
            .relative()
            .w_full()
            .child(loader)
            .child(shell)
            .into_any_element()
    } else {
        shell
    }
}

fn render_audio_card(el: &HtmlElement, ctx: &mut RenderCtx<'_>) -> AnyElement {
    let src = extract_media_src(el);
    let mut chips = Vec::new();
    if el.has_attr("controls") {
        chips.push("controls".to_owned());
    }
    if el.has_attr("autoplay") {
        chips.push("autoplay".to_owned());
    }
    if el.has_attr("loop") {
        chips.push("loop".to_owned());
    }
    render_media_shell("AUDIO", src, None, chips, None, "打开音频", ctx)
}

fn render_iframe_card(el: &HtmlElement, ctx: &mut RenderCtx<'_>) -> AnyElement {
    let src = el.attr("src").unwrap_or("");
    let title = el.attr("title").filter(|s| !s.trim().is_empty());
    let mut chips = Vec::new();
    if let (Some(w), Some(h)) = (el.attr("width"), el.attr("height")) {
        chips.push(format!("{w}×{h}"));
    }
    let badge = if el.tag == "iframe" {
        "IFRAME"
    } else {
        "EMBED"
    };
    render_media_shell(badge, src, title, chips, None, "在浏览器中打开", ctx)
}

fn render_media_shell(
    badge: &'static str,
    src: &str,
    title: Option<&str>,
    chips: Vec<String>,
    preview: Option<AnyElement>,
    open_label: &'static str,
    ctx: &mut RenderCtx<'_>,
) -> AnyElement {
    let seed = ctx.next_seed();
    let theme = ctx.theme;
    let display_src = if src.trim().is_empty() {
        "（未指定媒体 src）".to_owned()
    } else {
        src.to_owned()
    };

    let mut header = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .min_w_0()
                .flex_1()
                .child(icons::icon(icons::FILE, 15., theme.accent.primary))
                .child(
                    div()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(theme.surfaces.code_bg)
                        .border_1()
                        .border_color(theme.borders.subtle)
                        .font_family(theme.mono())
                        .text_size(px(11.))
                        .text_color(theme.accent.primary)
                        .child(badge),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(13.))
                        .text_color(theme.text.primary)
                        .child(title.unwrap_or(&display_src).to_owned()),
                ),
        );

    if !src.trim().is_empty() {
        let owner = ctx.entity.clone();
        let target = src.to_owned();
        let clicked = ctx.link_clicked.clone();
        header = header.child(
            div()
                .id(("html-media-open", seed))
                .px(px(8.))
                .py(px(3.))
                .rounded(px(4.))
                .bg(theme.surfaces.code_bg)
                .border_1()
                .border_color(theme.borders.subtle)
                .text_size(px(11.5))
                .text_color(theme.accent.primary)
                .cursor_pointer()
                .hover(move |el| el.bg(theme.states.hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    clicked.set(true);
                    let url = target.clone();
                    owner.update(cx, |this, cx| {
                        open_html_link(this, &url, window, cx);
                    });
                })
                .child(open_label),
        );
    }

    let mut card = div()
        .w_full()
        .rounded(px(6.))
        .border_1()
        .border_color(theme.borders.subtle)
        .bg(theme.surfaces.panel_bg)
        .p(px(10.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(header);

    if let Some(preview_el) = preview {
        card = card.child(div().w_full().flex().justify_center().child(preview_el));
    }

    if title.is_some() || !chips.is_empty() {
        let mut meta = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.));
        if title.is_some() {
            meta = meta.child(
                div()
                    .font_family(theme.mono())
                    .text_size(px(11.5))
                    .text_color(theme.text.muted)
                    .child(display_src),
            );
        }
        for chip in chips {
            meta = meta.child(
                div()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(4.))
                    .bg(theme.surfaces.code_bg)
                    .font_family(theme.mono())
                    .text_size(px(11.))
                    .text_color(theme.text.secondary)
                    .child(chip),
            );
        }
        card = card.child(meta);
    }

    card.into_any_element()
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use gpui::{Bounds, SharedString, TextAlign, point, px, size};

    use super::{
        HtmlNode, HtmlStyle, HtmlTextSegmentLayout, HtmlTextSpan, InlineBuilder, TextInherit,
        extract_html_selection_text, hit_html_segments, html_segment_full_source_range,
        html_segment_word_source_range, rendered_to_source, source_range_to_rendered,
    };
    use crate::features::editor::html_parse::{HtmlColor, parse_html_fragment};
    use crate::ui::theme::presets::dark;

    #[test]
    fn block_inherit_does_not_leak_background_to_text_runs() {
        let theme = dark();
        let root = TextInherit::root(theme, super::EditorScale::default());
        let block_style = HtmlStyle {
            background: Some(HtmlColor::rgba(52, 152, 219, 0.1)),
            ..HtmlStyle::default()
        };
        let merged_block = root.merge_block(&block_style);
        assert!(merged_block.bg.is_none());

        let merged_inline = merged_block.merge_inline(&block_style);
        assert!(merged_inline.bg.is_some());
    }

    #[test]
    fn bidirectional_source_mapping_across_inline_tags_and_entities() {
        let html = r#"<div style="background-color: rgba(52, 152, 219, 0.1);">
  <strong>自定义 HTML 容器测试：</strong> Typora &amp; Rust
</div>"#;
        let tree = parse_html_fragment(html).expect("解析失败");
        let HtmlNode::Element(div_el) = &tree.nodes[0] else {
            panic!("expected div");
        };
        let mut builder = InlineBuilder {
            text: String::new(),
            runs: Vec::new(),
            links: Vec::new(),
            src_map: Vec::new(),
            theme: dark(),
        };
        for child in &div_el.children {
            builder.collect(
                child,
                TextInherit::root(dark(), super::EditorScale::default()),
                None,
                0,
            );
        }
        builder.finish();
        assert_eq!(builder.text, "自定义 HTML 容器测试： Typora & Rust");
        let sel_start = builder.text.find("容器").unwrap();
        let sel_end = builder.text.find("Rust").unwrap() + "Rust".len();
        let src_start = rendered_to_source(&builder.src_map, sel_start).unwrap();
        let src_end = rendered_to_source(&builder.src_map, sel_end).unwrap();
        assert_eq!(
            &html[src_start..src_end],
            "容器测试：</strong> Typora &amp; Rust"
        );
        let mapped_back = source_range_to_rendered(&builder.src_map, src_start..src_end).unwrap();
        assert_eq!(mapped_back, sel_start..sel_end);
    }

    #[test]
    fn hit_html_segments_picks_horizontally_closest_cell_in_table_row() {
        let make_seg = |left: f32, top: f32, text: &'static str, src: Range<usize>, cell: (usize, usize)| {
            HtmlTextSegmentLayout {
                bounds: Bounds::new(point(px(left), px(top)), size(px(80.), px(24.))),
                text: SharedString::from(text),
                lines: Vec::new(),
                line_height: px(24.),
                align: TextAlign::Left,
                src_map: vec![HtmlTextSpan {
                    local: 0..text.len(),
                    source: src,
                }],
                links: Vec::new(),
                table_cell: Some(cell),
            }
        };
        let segs = vec![
            make_seg(100., 20., "A1", 10..12, (0, 0)),
            make_seg(200., 20., "B1", 20..22, (0, 1)),
            make_seg(300., 20., "C1", 30..32, (0, 2)),
        ];
        // 落在第 1 列与第 2 列之间的水平间隙（靠近 C1 左侧）时应命中第 2 列而非跳回第 0 列
        let (ix, _, _) = hit_html_segments(&segs, point(px(295.), px(30.)), false).unwrap();
        assert_eq!(ix, 2);
        // 落在整行右侧空白页边距时应命中该行最后一列
        let (ix_right, _, _) = hit_html_segments(&segs, point(px(480.), px(30.)), false).unwrap();
        assert_eq!(ix_right, 2);
        // 落在整行左侧空白页边距时应命中该行第一列
        let (ix_left, _, _) = hit_html_segments(&segs, point(px(10.), px(30.)), false).unwrap();
        assert_eq!(ix_left, 0);
    }

    #[test]
    fn extract_html_selection_text_formats_table_cells_with_tabs_and_newlines() {
        let html = "<table><tr><td>Alpha</td><td>Beta</td></tr><tr><td>Gamma</td><td>Delta</td></tr></table>";
        let base = 100usize;
        let seg = |word: &'static str, cell: (usize, usize)| {
            let start = html.find(word).unwrap();
            HtmlTextSegmentLayout {
                bounds: Bounds::default(),
                text: SharedString::from(word),
                lines: Vec::new(),
                line_height: px(24.),
                align: TextAlign::Left,
                src_map: vec![HtmlTextSpan {
                    local: 0..word.len(),
                    source: start..(start + word.len()),
                }],
                links: Vec::new(),
                table_cell: Some(cell),
            }
        };
        let segs = vec![
            seg("Alpha", (0, 0)),
            seg("Beta", (0, 1)),
            seg("Gamma", (1, 0)),
            seg("Delta", (1, 1)),
        ];
        let s = base + html.find("lpha").unwrap();
        let e = base + html.find("Del").unwrap() + 3;
        let extracted = extract_html_selection_text(&segs, base, s..e).unwrap();
        assert_eq!(extracted, "lpha\tBeta\nGamma\tDel");

        // 验证双击选词与三击选格映射
        let word = html_segment_word_source_range(&segs[0], base, 2).unwrap();
        assert_eq!(&html[(word.start - base)..(word.end - base)], "Alpha");
        let full = html_segment_full_source_range(&segs[1], base).unwrap();
        assert_eq!(&html[(full.start - base)..(full.end - base)], "Beta");
    }

    #[test]
    fn html_table_layout_places_colspan_and_rowspan_matching_typora_html5_grid() {
        let html = r#"<table>
  <thead>
    <tr>
      <th>模块</th>
      <th colspan="2">跨列合并表头</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td rowspan="2">跨行合并</td>
      <td>单元格 A</td>
      <td>单元格 B</td>
    </tr>
    <tr>
      <td>单元格 C</td>
      <td>单元格 D</td>
    </tr>
  </tbody>
</table>"#;
        let tree = parse_html_fragment(html).expect("应成功解析 HTML 表格");
        let HtmlNode::Element(table) = &tree.nodes[0] else {
            panic!("expected table");
        };
        let layout = super::build_html_table_layout(table);
        assert_eq!((layout.rows, layout.cols), (3, 3));
        let summary: Vec<(String, usize, usize, usize, usize, bool, bool, bool, bool, bool)> = layout
            .cells
            .iter()
            .map(|c| {
                let mut text = String::new();
                for ch in &c.el.children {
                    super::collect_html_node_text(ch, &mut text);
                }
                (
                    text.trim().to_owned(),
                    c.row,
                    c.col,
                    c.rowspan,
                    c.colspan,
                    c.is_th,
                    c.border_top,
                    c.border_right,
                    c.border_bottom,
                    c.border_left,
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("模块".into(), 0, 0, 1, 1, true, false, true, true, false),
                ("跨列合并表头".into(), 0, 1, 1, 2, true, false, false, true, false),
                ("跨行合并".into(), 1, 0, 2, 1, false, false, true, false, false),
                ("单元格 A".into(), 1, 1, 1, 1, false, false, true, true, false),
                ("单元格 B".into(), 1, 2, 1, 1, false, false, false, true, false),
                ("单元格 C".into(), 2, 1, 1, 1, false, false, true, false, false),
                ("单元格 D".into(), 2, 2, 1, 1, false, false, false, false, false),
            ]
        );
    }

    #[test]
    fn html_table_layout_handles_combined_spans_rowspan_zero_row_groups_and_ragged_borders() {
        // 1. 同时跨行列 + tfoot 源码前置重排 + thead 超大 rowspan 不溢出 tbody + rowspan="0" 跨到行组末尾。
        let html = r#"<table>
  <caption>汇总表</caption>
  <tfoot><tr><td colspan="3">表尾</td></tr></tfoot>
  <thead><tr><th rowspan="9">表头</th><th colspan="2">双列</th></tr></thead>
  <tbody>
    <tr><td rowspan="0">通栏</td><td colspan="2">第一行</td></tr>
    <tr><td>左下</td><td>右下</td></tr>
  </tbody>
</table>"#;
        let tree = parse_html_fragment(html).unwrap();
        let HtmlNode::Element(table) = &tree.nodes[0] else {
            panic!("expected table");
        };
        let layout = super::build_html_table_layout(table);
        assert!(layout.caption.is_some());
        assert_eq!((layout.rows, layout.cols), (4, 3));
        // thead 的 rowspan="9" 被截断为 1；tbody 的 rowspan="0" 跨 2 行；tfoot 排在第 3 行（末行）。
        let coords: Vec<(usize, usize, usize, usize)> = layout
            .cells
            .iter()
            .map(|c| (c.row, c.col, c.rowspan, c.colspan))
            .collect();
        assert_eq!(
            coords,
            vec![
                (0, 0, 1, 1),
                (0, 1, 1, 2),
                (1, 0, 2, 1),
                (1, 1, 1, 2),
                (2, 1, 1, 1),
                (2, 2, 1, 1),
                (3, 0, 1, 3),
            ]
        );

        // 2. 残缺行表格：第 1 行仅 1 列，第 2 行第 2 列上方为空槽，应补画顶边。
        let ragged = "<table><tr><td>A</td></tr><tr><td>B</td><td>C</td></tr></table>";
        let tree_r = parse_html_fragment(ragged).unwrap();
        let HtmlNode::Element(table_r) = &tree_r.nodes[0] else {
            panic!("expected table");
        };
        let layout_r = super::build_html_table_layout(table_r);
        assert_eq!((layout_r.rows, layout_r.cols), (2, 2));
        assert!(layout_r.cells[2].border_top, "上方为空槽的单元格应补画顶边");
        assert!(!layout_r.cells[2].border_left);

        // 3. 空表格安全返回 0×0，不触发 panic。
        let empty = "<table></table>";
        let tree_e = parse_html_fragment(empty).unwrap();
        let HtmlNode::Element(table_e) = &tree_e.nodes[0] else {
            panic!("expected table");
        };
        let layout_e = super::build_html_table_layout(table_e);
        assert_eq!((layout_e.rows, layout_e.cols), (0, 0));
        assert!(layout_e.cells.is_empty());
    }

    #[test]
    fn raw_svg_normalization_and_resvg_rasterization() {
        use super::super::svg_raster::{FontState, RasterBounds, prepare_svg_source, rasterize_sandboxed_svg_bytes};

        // 缺少命名空间时补齐，并用根元素的继承色解析绘制属性。
        let raw = r#"<svg width="80" height="40" viewBox="0 0 80 40"><rect width="80" height="40" fill="currentColor"/></svg>"#;
        let prepared = prepare_svg_source(raw, Some("#12ab34"));
        assert!(prepared.contains(r#"xmlns="http://www.w3.org/2000/svg""#));
        assert!(prepared.contains(r##"color="#12ab34""##));
        assert!(prepared.contains(r#"fill="currentColor""#));

        // 2. 已有 xmlns 时不重复注入。
        let with_ns = r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><circle cx="10" cy="10" r="8"/></svg>"#;
        let prepared_ns = prepare_svg_source(with_ns, Some("#ffffff"));
        assert_eq!(prepared_ns.matches("xmlns=").count(), 1);

        // 3. 隔离配置成功光栅化缺 xmlns 的裸 SVG 为有效 RenderImage。
        let mut fonts = FontState::new_sandboxed();
        let (raster, (w, h)) = rasterize_sandboxed_svg_bytes(
            raw.as_bytes(),
            Some("#12ab34"),
            RasterBounds::picture_svg_for_dpi(2.0),
            &mut fonts,
        )
        .expect("裸 SVG 应成功光栅化");
        assert_eq!((w, h), (80.0, 40.0));
        assert_eq!(raster.image.size(0).width.0, 160);
        assert_eq!(raster.image.size(0).height.0, 80);

        // 4. 非法 SVG 返回可读错误而非 panic。
        let err = rasterize_sandboxed_svg_bytes(
            b"<svg><rect></svg>",
            Some("#000000"),
            RasterBounds::picture_svg_for_dpi(2.0),
            &mut fonts,
        )
        .err()
        .expect("非法 SVG 应返回错误");
        assert!(err.contains("SVG 解析失败"));

        // 5. 尺寸钳制区分行内与块级上限。
        let style = HtmlStyle::default();
        let (_, inline_h) = super::compute_svg_display_size(200.0, 200.0, &style, 600.0, true, 1.0);
        assert!((inline_h - super::super::layout::PICTURE_INLINE_H).abs() < 0.01);
        let (block_w, block_h) =
            super::compute_svg_display_size(1200.0, 600.0, &style, 600.0, false, 1.0);
        assert!((block_w - 600.0).abs() < 0.01);
        assert!((block_h - 300.0).abs() < 0.01);
    }

    #[test]
    fn current_color_preserves_svg_text_and_author_colors() {
        let raw = r#"<svg width="20" height="10" color="red"><rect id="currentColor" width="10" height="10" fill="currentColor"/><g style="color:blue"><rect x="10" width="10" height="10" fill="currentColor"/></g><text>currentColor</text></svg>"#;
        let prepared = super::super::svg_raster::prepare_svg_source(raw, Some("#12ab34"));
        assert!(prepared.contains(r#"id="currentColor""#));
        assert!(prepared.contains("<text>currentColor</text>"));
        let tree = resvg::usvg::Tree::from_str(&prepared, &Default::default()).unwrap();
        let mut pixmap = resvg::tiny_skia::Pixmap::new(20, 10).unwrap();
        resvg::render(&tree, Default::default(), &mut pixmap.as_mut());
        let red = pixmap.pixel(4, 4).unwrap();
        let blue = pixmap.pixel(14, 4).unwrap();
        assert_eq!((red.red(), red.green(), red.blue()), (255, 0, 0));
        assert_eq!((blue.red(), blue.green(), blue.blue()), (0, 0, 255));
    }

    #[test]
    fn quoted_svg_keeps_dimensions_and_original_outer_range() {
        let src = "<svg\r\n> >   width=\"80\" height=\"40\" viewBox=\"0 0 80 40\">\r\n>> <rect width=\"10\" height=\"10\"/>\r\n> > </svg>";
        let masked = super::strip_html_quote_prefixes(src, 2, true);
        let tree = parse_html_fragment(&masked).unwrap();
        let HtmlNode::Element(svg) = &tree.nodes[0] else {
            panic!("未找到 SVG 元素");
        };
        assert_eq!(&src[svg.outer_range.clone()], src);
        let xml = super::strip_html_quote_prefixes(&src[svg.outer_range.clone()], 2, false);
        assert!(!xml.contains("\n>"));
        let mut fonts = super::super::svg_raster::FontState::new_sandboxed();
        let (_, (w, h)) = super::super::svg_raster::rasterize_sandboxed_svg_bytes(
            xml.as_bytes(),
            Some("#123456"),
            super::super::svg_raster::RasterBounds::picture_svg_for_dpi(2.0),
            &mut fonts,
        )
        .unwrap();
        assert_eq!((w, h), (80.0, 40.0));
    }

    #[test]
    fn nested_inline_svg_keeps_order_inherited_color_and_link() {
        let tree = parse_html_fragment(r##"前<span style="color:#f00"><a href="#section"><svg width="20" height="10"/></a></span>后"##).unwrap();
        let theme = dark();
        let inherit = TextInherit::root(theme, super::EditorScale::default());
        let mut text = InlineBuilder::new(theme);
        let mut parts = Vec::new();
        for node in &tree.nodes {
            super::collect_inline_parts(node, inherit, None, 0, &mut text, &mut parts);
        }
        super::flush_inline_text(&mut text, &mut parts);
        let [
            super::InlinePart::Text(before),
            super::InlinePart::Embed(svg, style, href),
            super::InlinePart::Text(after),
        ] = parts.as_slice()
        else {
            panic!("嵌套 SVG 应出现在前后文本之间");
        };
        assert_eq!(before.text, "前");
        assert_eq!(after.text, "后");
        assert_eq!(svg.tag, "svg");
        assert_eq!(*href, Some("#section"));
        let color = super::rgba_to_hex(style.color.into());
        assert_eq!(color, "#ff0000");
    }

    #[test]
    fn html_guardrails_clamp_table_spans_big_chain_and_svg_display_size() {
        // 1. colspan="999999" 钳制至 32 列，宽表总列上限 64。
        let huge_span = parse_html_fragment(
            r#"<table><tr><td colspan="999999">A</td></tr></table>"#,
        )
        .unwrap();
        let HtmlNode::Element(table) = &huge_span.nodes[0] else {
            panic!("expected table");
        };
        let layout = super::build_html_table_layout(table);
        assert_eq!(layout.cols, super::MAX_HTML_TABLE_SPAN);
        assert_eq!(layout.cells[0].colspan, super::MAX_HTML_TABLE_SPAN);

        let mut wide_html = String::from("<table><tr>");
        for i in 0..100 {
            wide_html.push_str(&format!("<td>{i}</td>"));
        }
        wide_html.push_str("</tr></table>");
        let wide_tree = parse_html_fragment(&wide_html).unwrap();
        let HtmlNode::Element(wide_table) = &wide_tree.nodes[0] else {
            panic!("expected table");
        };
        let wide_layout = super::build_html_table_layout(wide_table);
        assert_eq!(wide_layout.cols, super::MAX_HTML_TABLE_COLS);
        assert_eq!(wide_layout.cells.len(), super::MAX_HTML_TABLE_COLS);

        // 2. 连续 20 层 <big> 与 <small> 均被钳制在 8..=96px。
        let theme = dark();
        let mut big_inherit = TextInherit::root(theme, super::EditorScale::default());
        let big_el = super::HtmlElement {
            tag: "big".into(),
            source: 0..0,
            outer_range: 0..0,
            attrs: Vec::new(),
            style: HtmlStyle::default(),
            children: Vec::new(),
        };
        for _ in 0..20 {
            big_inherit = super::inline_style(&big_el, big_inherit, None, theme).0;
        }
        assert!(big_inherit.font_size <= super::HTML_FONT_SIZE_MAX);

        let mut small_inherit = TextInherit::root(theme, super::EditorScale::default());
        let small_el = super::HtmlElement {
            tag: "small".into(),
            source: 0..0,
            outer_range: 0..0,
            attrs: Vec::new(),
            style: HtmlStyle::default(),
            children: Vec::new(),
        };
        for _ in 0..20 {
            small_inherit = super::inline_style(&small_el, small_inherit, None, theme).0;
        }
        assert!(small_inherit.font_size >= super::HTML_FONT_SIZE_MIN);

        // 3. compute_svg_display_size：支持 3200px 块级长 SVG、4x 显式放大护栏与极端值零 NaN。
        let (tall_w, tall_h) = super::compute_svg_display_size(
            800.0,
            3000.0,
            &HtmlStyle::default(),
            800.0,
            false,
            1.0,
        );
        assert_eq!((tall_w, tall_h), (800.0, 3000.0));

        let extreme_style = HtmlStyle {
            width: Some(super::CssLength::Px(f32::INFINITY)),
            height: Some(1e38),
            zoom: Some(1e38),
            ..HtmlStyle::default()
        };
        let (ew, eh) =
            super::compute_svg_display_size(50.0, 50.0, &extreme_style, 800.0, false, 1.0);
        assert!(ew.is_finite() && eh.is_finite());
        assert!(ew <= 200.01 && eh <= 200.01, "50x50 显式放大不得超 4x: ({ew}, {eh})");
    }
}
