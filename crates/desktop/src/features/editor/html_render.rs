//! 原生 GPUI HTML 片段与多媒体卡片渲染器（无需内嵌浏览器）。

use std::{cell::Cell, rc::Rc};

use gpui::{prelude::*, *};
use pumice_core::PictureSizing;

use super::{
    EditorView,
    html_parse::{CssLength, HtmlAlign, HtmlDisplay, HtmlElement, HtmlNode, HtmlStyle, HtmlTree},
    picture::{self, PictureHost},
};
use crate::ui::{
    icons,
    theme::{Theme, metrics},
};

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
    fn root(theme: Theme) -> Self {
        Self {
            color: theme.text.primary.into(),
            bg: None,
            font_size: metrics::BODY_SIZE,
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
            mono: false,
            align: None,
        }
    }

    fn merge(&self, style: &HtmlStyle) -> Self {
        Self {
            color: style.color.map_or(self.color, |c| c.to_gpui().into()),
            bg: style.background.map(|c| c.to_gpui().into()).or(self.bg),
            font_size: style.font_size.unwrap_or(self.font_size),
            bold: style.bold.unwrap_or(self.bold),
            italic: style.italic.unwrap_or(self.italic),
            underline: style.underline.unwrap_or(self.underline),
            strikethrough: style.strikethrough.unwrap_or(self.strikethrough),
            mono: self.mono,
            align: style.text_align.or(self.align),
        }
    }
}

struct RenderCtx<'a> {
    editor: &'a EditorView,
    entity: &'a Entity<EditorView>,
    theme: Theme,
    avail_w: f32,
    measure_only: bool,
    block_start: usize,
    next_id: usize,
    link_clicked: Rc<Cell<bool>>,
}

impl<'a> RenderCtx<'a> {
    fn next_seed(&mut self) -> usize {
        self.next_id += 1;
        self.block_start.wrapping_mul(131).wrapping_add(self.next_id)
    }
}

/// 将解析后的 `HtmlTree` 渲染为原生 GPUI 元素；`link_clicked` 用于区分链接/按钮点击与源码编辑点击。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_html_tree(
    editor: &EditorView,
    entity: &Entity<EditorView>,
    tree: &HtmlTree,
    block_start: usize,
    avail_w: f32,
    theme: Theme,
    measure_only: bool,
    link_clicked: Rc<Cell<bool>>,
    cx: &App,
) -> AnyElement {
    let mut ctx = RenderCtx {
        editor,
        entity,
        theme,
        avail_w: avail_w.max(64.0),
        measure_only,
        block_start,
        next_id: 0,
        link_clicked,
    };
    let inherit = TextInherit::root(theme);
    let children = render_node_list(&tree.nodes, inherit, &mut ctx, cx);
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.))
        .children(children)
        .into_any_element()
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
            | "small"
            | "label"
    )
}

fn is_whitespace_text(node: &HtmlNode) -> bool {
    matches!(node, HtmlNode::Text(t) if t.trim().is_empty())
}

fn render_node_list(
    nodes: &[HtmlNode],
    inherit: TextInherit,
    ctx: &mut RenderCtx<'_>,
    cx: &App,
) -> Vec<AnyElement> {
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
                    flush_inline_run(&mut inline_buf, inherit, ctx, cx, &mut out);
                    if let Some(rendered) = render_block_element(el, inherit, ctx, cx) {
                        out.push(rendered);
                    }
                }
            }
        }
    }
    flush_inline_run(&mut inline_buf, inherit, ctx, cx, &mut out);
    out
}

fn flush_inline_run(
    buf: &mut Vec<&HtmlNode>,
    inherit: TextInherit,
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

    let contains_img = buf.iter().any(|n| node_contains_tag(n, "img"));
    if contains_img {
        let mut row = div().w_full().flex().flex_wrap().items_center().gap(px(4.));
        if inherit.align == Some(HtmlAlign::Center) {
            row = row.justify_center();
        } else if inherit.align == Some(HtmlAlign::Right) {
            row = row.justify_end();
        }
        let mut text_seg: Vec<&HtmlNode> = Vec::new();
        for node in buf.drain(..) {
            if let HtmlNode::Element(el) = node
                && el.tag == "img"
            {
                if !text_seg.is_empty() && !text_seg.iter().all(|n| is_whitespace_text(n)) {
                    row = row.child(render_inline_text_group(&text_seg, inherit, ctx));
                }
                text_seg.clear();
                row = row.child(render_html_img(el, true, ctx, cx));
            } else {
                text_seg.push(node);
            }
        }
        if !text_seg.is_empty() && !text_seg.iter().all(|n| is_whitespace_text(n)) {
            row = row.child(render_inline_text_group(&text_seg, inherit, cx_unused(ctx)));
        }
        out.push(row.into_any_element());
        return;
    }

    let nodes: Vec<&HtmlNode> = buf.drain(..).collect();
    out.push(render_inline_text_group(&nodes, inherit, ctx));
}

fn cx_unused<'a, 'b>(ctx: &'a mut RenderCtx<'b>) -> &'a mut RenderCtx<'b> {
    ctx
}

fn node_contains_tag(node: &HtmlNode, tag: &str) -> bool {
    match node {
        HtmlNode::Text(_) => false,
        HtmlNode::Element(el) => {
            el.tag == tag || el.children.iter().any(|c| node_contains_tag(c, tag))
        }
    }
}

struct InlineBuilder {
    text: String,
    runs: Vec<TextRun>,
    links: Vec<(std::ops::Range<usize>, String)>,
    theme: Theme,
}

impl InlineBuilder {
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
        let run = TextRun {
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
        let mut run = run;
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

    fn collect(&mut self, node: &HtmlNode, inherit: TextInherit, href: Option<&str>) {
        match node {
            HtmlNode::Text(raw) => {
                let normalized = normalize_inline_ws(raw, self.text.is_empty() || self.text.ends_with([' ', '\n']));
                self.push_str(&normalized, inherit, href);
            }
            HtmlNode::Element(el) => {
                if el.style.display == Some(HtmlDisplay::None) {
                    return;
                }
                if el.tag == "br" {
                    self.push_str("\n", inherit, href);
                    return;
                }
                let mut next = inherit.merge(&el.style);
                let mut next_href = href;
                match el.tag.as_str() {
                    "strong" | "b" => next.bold = true,
                    "em" | "i" => next.italic = true,
                    "u" => next.underline = true,
                    "s" | "del" | "strike" => next.strikethrough = true,
                    "code" | "kbd" => {
                        next.mono = true;
                        if next.bg.is_none() {
                            next.bg = Some(self.theme.markdown.inline_code_bg.into());
                        }
                    }
                    "mark" => {
                        if next.bg.is_none() {
                            next.bg = Some(self.theme.markdown.mark_bg.into());
                        }
                        if el.style.color.is_none() {
                            next.color = self.theme.markdown.mark_fg.into();
                        }
                    }
                    "small" | "sup" | "sub" => {
                        if el.style.font_size.is_none() {
                            next.font_size = (inherit.font_size * 0.82).max(10.5);
                        }
                    }
                    "a" => {
                        if let Some(url) = el.attr("href") {
                            next_href = Some(url);
                        }
                    }
                    _ => {}
                }
                for child in &el.children {
                    self.collect(child, next, next_href);
                }
            }
        }
    }
}

fn normalize_inline_ws(raw: &str, trim_leading: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_ws = trim_leading;
    for ch in raw.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn render_inline_text_group(
    nodes: &[&HtmlNode],
    inherit: TextInherit,
    ctx: &mut RenderCtx<'_>,
) -> AnyElement {
    let mut builder = InlineBuilder {
        text: String::new(),
        runs: Vec::new(),
        links: Vec::new(),
        theme: ctx.theme,
    };
    for node in nodes {
        builder.collect(node, inherit, None);
    }
    let trimmed_len = builder.text.trim_end_matches(' ').len();
    if trimmed_len < builder.text.len() {
        builder.text.truncate(trimmed_len);
        let mut used: usize = builder.runs.iter().map(|r| r.len).sum();
        while used > trimmed_len {
            let Some(last) = builder.runs.last_mut() else {
                break;
            };
            let excess = used - trimmed_len;
            if last.len <= excess {
                used -= last.len;
                builder.runs.pop();
            } else {
                last.len -= excess;
                break;
            }
        }
        builder.links.retain_mut(|(r, _)| {
            r.end = r.end.min(trimmed_len);
            r.start < r.end
        });
    }
    if builder.text.is_empty() {
        return div().h_0().into_any_element();
    }

    let styled = StyledText::new(builder.text).with_runs(builder.runs);
    let seed = ctx.next_seed();
    let content: AnyElement = if builder.links.is_empty() {
        styled.into_any_element()
    } else {
        let ranges: Vec<_> = builder.links.iter().map(|(r, _)| r.clone()).collect();
        let urls: Vec<_> = builder.links.iter().map(|(_, u)| u.clone()).collect();
        let owner = ctx.entity.clone();
        let clicked = ctx.link_clicked.clone();
        InteractiveText::new(("html-links", seed), styled)
            .on_click(ranges, move |ix, window, cx| {
                if let Some(url) = urls.get(ix).cloned() {
                    clicked.set(true);
                    owner.update(cx, |this, cx| {
                        open_html_link(this, &url, window, cx);
                    });
                }
            })
            .into_any_element()
    };

    let mut wrap = div()
        .w_full()
        .text_size(px(inherit.font_size))
        .line_height(px((inherit.font_size * 1.55).max(20.0)))
        .text_color(inherit.color);
    if inherit.align == Some(HtmlAlign::Center) {
        wrap = wrap.text_center();
    } else if inherit.align == Some(HtmlAlign::Right) {
        wrap = wrap.text_right();
    }
    wrap.child(content).into_any_element()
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
    ctx: &mut RenderCtx<'_>,
    cx: &App,
) -> Option<AnyElement> {
    if el.style.display == Some(HtmlDisplay::None) {
        return None;
    }
    match el.tag.as_str() {
        "video" => return Some(render_video_card(el, ctx, cx)),
        "audio" => return Some(render_audio_card(el, ctx)),
        "iframe" | "embed" | "object" => return Some(render_iframe_card(el, ctx)),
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
        "table" => return Some(render_html_table(el, inherit, ctx, cx)),
        "ul" | "ol" => return Some(render_html_list(el, el.tag == "ol", inherit, ctx, cx)),
        _ => {}
    }

    let mut next = inherit.merge(&el.style);
    let mut container = div().w_full().flex().flex_col();

    match el.tag.as_str() {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = el.tag[1..].parse::<u8>().unwrap_or(3);
            let (sz, _) = ctx.theme.heading(level);
            if el.style.font_size.is_none() {
                next.font_size = f32::from(sz);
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
            next.font_size = metrics::CODE_FONT_SIZE;
            container = container
                .bg(ctx.theme.surfaces.code_bg)
                .border_1()
                .border_color(ctx.theme.borders.subtle)
                .rounded(px(4.))
                .px(px(12.))
                .py(px(10.));
        }
        "details" => {
            container = container
                .border_1()
                .border_color(ctx.theme.borders.subtle)
                .rounded(px(4.))
                .px(px(12.))
                .py(px(8.));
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
        if let Some(gap) = el.style.gap {
            container = container.gap(px(gap));
        }
    } else if let Some(gap) = el.style.gap {
        container = container.gap(px(gap));
    } else {
        container = container.gap(px(4.));
    }

    let children = render_node_list(&el.children, next, ctx, cx);
    Some(container.children(children).into_any_element())
}

fn apply_box_style(mut el: Div, style: &HtmlStyle, avail_w: f32) -> Div {
    if let Some(bg) = style.background {
        el = el.bg(bg.to_gpui());
    }
    if let Some(r) = style.border_radius {
        el = el.rounded(px(r));
    }
    if let Some(t) = style.padding.top {
        el = el.pt(px(t));
    }
    if let Some(r) = style.padding.right {
        el = el.pr(px(r));
    }
    if let Some(b) = style.padding.bottom {
        el = el.pb(px(b));
    }
    if let Some(l) = style.padding.left {
        el = el.pl(px(l));
    }
    if let Some(t) = style.margin.top {
        el = el.mt(px(t));
    }
    if let Some(r) = style.margin.right {
        el = el.mr(px(r));
    }
    if let Some(b) = style.margin.bottom {
        el = el.mb(px(b));
    }
    if let Some(l) = style.margin.left {
        el = el.ml(px(l));
    }
    if let Some((w, c)) = style.border_top
        && w > 0.0
    {
        el = el.border_t(px(w));
        if let Some(c) = c {
            el = el.border_color(c.to_gpui());
        }
    }
    if let Some((w, c)) = style.border_right
        && w > 0.0
    {
        el = el.border_r(px(w));
        if let Some(c) = c {
            el = el.border_color(c.to_gpui());
        }
    }
    if let Some((w, c)) = style.border_bottom
        && w > 0.0
    {
        el = el.border_b(px(w));
        if let Some(c) = c {
            el = el.border_color(c.to_gpui());
        }
    }
    if let Some((w, c)) = style.border_left
        && w > 0.0
    {
        el = el.border_l(px(w));
        if let Some(c) = c {
            el = el.border_color(c.to_gpui());
        }
    }
    if let Some(w) = style.width {
        let px_w = match w {
            CssLength::Px(v) => v.min(avail_w),
            CssLength::Percent(p) => (avail_w * (p / 100.0)).min(avail_w),
        };
        el = el.w(px(px_w.max(1.0)));
    }
    if let Some(mw) = style.max_width {
        let px_w = match mw {
            CssLength::Px(v) => v.min(avail_w),
            CssLength::Percent(p) => (avail_w * (p / 100.0)).min(avail_w),
        };
        el = el.max_w(px(px_w.max(1.0)));
    }
    if let Some(h) = style.height {
        el = el.min_h(px(h.max(1.0)));
    }
    el
}

fn render_html_list(
    el: &HtmlElement,
    ordered: bool,
    inherit: TextInherit,
    ctx: &mut RenderCtx<'_>,
    cx: &App,
) -> AnyElement {
    let next = inherit.merge(&el.style);
    let mut rows = Vec::new();
    let mut index = 1usize;
    for child in &el.children {
        let HtmlNode::Element(li) = child else {
            continue;
        };
        if li.tag != "li" {
            continue;
        }
        let marker = if ordered {
            format!("{index}.")
        } else {
            "•".into()
        };
        index += 1;
        let li_inherit = next.merge(&li.style);
        let li_children = render_node_list(&li.children, li_inherit, ctx, cx);
        rows.push(
            div()
                .w_full()
                .flex()
                .items_start()
                .gap(px(8.))
                .pl(px(8.))
                .child(
                    div()
                        .w(px(20.))
                        .flex_shrink_0()
                        .text_size(px(li_inherit.font_size))
                        .text_color(ctx.theme.text.secondary)
                        .child(marker),
                )
                .child(div().flex_1().flex().flex_col().gap(px(2.)).children(li_children))
                .into_any_element(),
        );
    }
    apply_box_style(div().w_full().flex().flex_col().gap(px(4.)), &el.style, ctx.avail_w)
        .children(rows)
        .into_any_element()
}

fn render_html_table(
    el: &HtmlElement,
    inherit: TextInherit,
    ctx: &mut RenderCtx<'_>,
    cx: &App,
) -> AnyElement {
    let mut tr_nodes: Vec<(&HtmlElement, bool)> = Vec::new();
    for child in &el.children {
        if let HtmlNode::Element(sec) = child {
            match sec.tag.as_str() {
                "tr" => tr_nodes.push((sec, false)),
                "thead" => {
                    for sub in &sec.children {
                        if let HtmlNode::Element(tr) = sub
                            && tr.tag == "tr"
                        {
                            tr_nodes.push((tr, true));
                        }
                    }
                }
                "tbody" | "tfoot" => {
                    for sub in &sec.children {
                        if let HtmlNode::Element(tr) = sub
                            && tr.tag == "tr"
                        {
                            tr_nodes.push((tr, false));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut row_els = Vec::new();
    for (tr, in_thead) in tr_nodes {
        let mut cell_els = Vec::new();
        for cell_node in &tr.children {
            let HtmlNode::Element(cell) = cell_node else {
                continue;
            };
            if !matches!(cell.tag.as_str(), "th" | "td") {
                continue;
            }
            let is_th = in_thead || cell.tag == "th";
            let mut cell_inherit = inherit.merge(&cell.style);
            if is_th && cell.style.bold.is_none() {
                cell_inherit.bold = true;
            }
            let inner = render_node_list(&cell.children, cell_inherit, ctx, cx);
            let mut box_el = div()
                .flex_1()
                .px(px(10.))
                .py(px(6.))
                .border_1()
                .border_color(ctx.theme.borders.subtle);
            if is_th && cell.style.background.is_none() {
                box_el = box_el.bg(ctx.theme.surfaces.panel_bg);
            }
            box_el = apply_box_style(box_el, &cell.style, ctx.avail_w);
            cell_els.push(box_el.children(inner).into_any_element());
        }
        if !cell_els.is_empty() {
            row_els.push(div().w_full().flex().children(cell_els).into_any_element());
        }
    }
    apply_box_style(
        div()
            .w_full()
            .flex()
            .flex_col()
            .rounded(px(4.))
            .overflow_hidden()
            .border_1()
            .border_color(ctx.theme.borders.subtle),
        &el.style,
        ctx.avail_w,
    )
    .children(row_els)
    .into_any_element()
}

fn render_html_img(
    el: &HtmlElement,
    inline: bool,
    ctx: &mut RenderCtx<'_>,
    cx: &App,
) -> AnyElement {
    let target = el.attr("src").unwrap_or("");
    let alt = el.attr("alt").unwrap_or("");
    let sizing = PictureSizing {
        zoom: None,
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
    div().rounded(px(4.)).overflow_hidden().child(image).into_any_element()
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

    let poster_el = if !poster.trim().is_empty() {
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
    } else {
        None
    };

    render_media_shell("VIDEO", src, None, chips, poster_el, "打开视频", ctx)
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
