//! 容错 HTML 片段解析器与内联 CSS 子集解析（支持 `#hex`、`rgb()`/`rgba()` 与常用排版样式）。

use std::{borrow::Cow, ops::Range};

use pumice_core::{IMAGE_DIM_MAX_PX, IMAGE_ZOOM_MAX, IMAGE_ZOOM_MIN};

/// HTML DOM 最大嵌套深度（超出后平铺挂载，防止恶意深层嵌套导致渲染递归栈溢出）。
pub(super) const HTML_MAX_NESTING_DEPTH: usize = 64;
/// HTML/CSS 字号安全范围（px，对标 Typora 兼容档，防爆炸字号毁坏字形图集）。
pub(super) const HTML_FONT_SIZE_MIN: f32 = 8.0;
pub(super) const HTML_FONT_SIZE_MAX: f32 = 96.0;
/// 普通 HTML 容器盒显式高度上限（px）。
pub(super) const HTML_BOX_HEIGHT_MAX: f32 = 1600.0;
/// 内外边距与 Flex 间距上限（px）。
pub(super) const HTML_SPACING_MAX: f32 = 160.0;
/// 边框宽度上限（px）。
pub(super) const HTML_BORDER_WIDTH_MAX: f32 = 24.0;
/// 圆角半径上限（px）。
pub(super) const HTML_BORDER_RADIUS_MAX: f32 = 64.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct HtmlColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: f32,
}

impl HtmlColor {
    pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub fn to_gpui(self) -> gpui::Rgba {
        gpui::Rgba {
            r: self.r as f32 / 255.0,
            g: self.g as f32 / 255.0,
            b: self.b as f32 / 255.0,
            a: self.a.clamp(0.0, 1.0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum CssLength {
    Px(f32),
    Percent(f32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct EdgeSizes {
    pub top: Option<f32>,
    pub right: Option<f32>,
    pub bottom: Option<f32>,
    pub left: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HtmlAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HtmlVAlign {
    Top,
    Middle,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HtmlDisplay {
    None,
    Block,
    Inline,
    Flex,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct HtmlStyle {
    pub color: Option<HtmlColor>,
    pub background: Option<HtmlColor>,
    pub padding: EdgeSizes,
    pub margin: EdgeSizes,
    pub border_top: Option<(f32, Option<HtmlColor>)>,
    pub border_right: Option<(f32, Option<HtmlColor>)>,
    pub border_bottom: Option<(f32, Option<HtmlColor>)>,
    pub border_left: Option<(f32, Option<HtmlColor>)>,
    pub border_radius: Option<f32>,
    pub font_size: Option<f32>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub strikethrough: Option<bool>,
    pub text_align: Option<HtmlAlign>,
    pub vertical_align: Option<HtmlVAlign>,
    pub width: Option<CssLength>,
    pub max_width: Option<CssLength>,
    pub height: Option<f32>,
    pub zoom: Option<f32>,
    pub display: Option<HtmlDisplay>,
    pub gap: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct HtmlTextSpan {
    pub local: Range<usize>,
    pub source: Range<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct HtmlText {
    pub text: String,
    pub spans: Vec<HtmlTextSpan>,
}

impl HtmlText {
    pub fn push_mapped(&mut self, s: &str, source: Range<usize>) {
        if s.is_empty() {
            return;
        }
        let local_start = self.text.len();
        self.text.push_str(s);
        let local_end = self.text.len();
        if let Some(prev) = self.spans.last_mut()
            && prev.local.end == local_start
            && prev.source.end == source.start
            && prev.local.len() == prev.source.len()
            && (local_end - local_start) == source.len()
        {
            prev.local.end = local_end;
            prev.source.end = source.end;
        } else {
            self.spans.push(HtmlTextSpan {
                local: local_start..local_end,
                source,
            });
        }
    }

    pub fn append(&mut self, other: HtmlText) {
        for span in other.spans {
            self.push_mapped(&other.text[span.local], span.source);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct HtmlElement {
    pub tag: String,
    pub source: Range<usize>,
    /// 元素从开标签 `<` 至匹配闭标签 `</tag>`（或自闭合 `/>` / EOF）的完整原始字节区间。
    pub outer_range: Range<usize>,
    pub attrs: Vec<(String, String)>,
    pub style: HtmlStyle,
    pub children: Vec<HtmlNode>,
}

impl HtmlElement {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn has_attr(&self, name: &str) -> bool {
        self.attrs.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum HtmlNode {
    Element(HtmlElement),
    Text(HtmlText),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct HtmlTree {
    pub nodes: Vec<HtmlNode>,
}

fn is_void_tag(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

pub(super) fn decode_html_entities(input: &str) -> String {
    decode_html_entities_mapped(input, 0).text
}

pub(super) fn decode_html_entities_mapped(input: &str, base: usize) -> HtmlText {
    let mut mapped = HtmlText {
        text: String::with_capacity(input.len()),
        spans: Vec::new(),
    };
    if !input.contains('&') {
        mapped.push_mapped(input, base..base + input.len());
        return mapped;
    }
    let mut i = 0;
    while let Some(rel) = input[i..].find('&') {
        let amp = i + rel;
        if amp > i {
            mapped.push_mapped(&input[i..amp], base + i..base + amp);
        }
        if let Some(semi_rel) = input[amp..].find(';')
            && semi_rel <= 16
        {
            let entity = &input[amp + 1..amp + semi_rel];
            if let Some(decoded) = decode_entity_name(entity) {
                let end = amp + semi_rel + 1;
                mapped.push_mapped(&decoded, base + amp..base + end);
                i = end;
                continue;
            }
        }
        mapped.push_mapped("&", base + amp..base + amp + 1);
        i = amp + 1;
    }
    if i < input.len() {
        mapped.push_mapped(&input[i..], base + i..base + input.len());
    }
    mapped
}

fn decode_entity_name(entity: &str) -> Option<String> {
    let fixed = match entity {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => "\u{00A0}",
        "ndash" => "–",
        "mdash" => "—",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "hellip" => "…",
        _ => "",
    };
    if !fixed.is_empty() {
        return Some(fixed.to_owned());
    }
    if let Some(hex) = entity
        .strip_prefix("#x")
        .or_else(|| entity.strip_prefix("#X"))
    {
        let code = u32::from_str_radix(hex, 16).ok()?;
        return char::from_u32(code).map(|ch| ch.to_string());
    }
    if let Some(dec) = entity.strip_prefix('#') {
        let code = dec.parse::<u32>().ok()?;
        return char::from_u32(code).map(|ch| ch.to_string());
    }
    None
}

/// 只剥离 Markdown 容器层的引用记号，保留 SVG 内同一行的额外缩进和大于号。
pub(super) fn strip_html_quote_prefixes(
    input: &str,
    quote_depth: usize,
    preserve_offsets: bool,
) -> Cow<'_, str> {
    if quote_depth == 0 || !input.contains('\n') {
        return Cow::Borrowed(input);
    }
    let mut output = String::with_capacity(input.len());
    let mut lines = input.split_inclusive('\n');
    output.push_str(lines.next().unwrap_or_default());
    for line in lines {
        let mut skip = 0;
        for _ in 0..quote_depth {
            let indent = line[skip..].bytes().take_while(|&b| b == b' ').count();
            let bytes = line.as_bytes();
            if indent > 3 || bytes.get(skip + indent) != Some(&b'>') {
                break;
            }
            skip += indent + 1;
            if matches!(bytes.get(skip), Some(b' ' | b'\t')) {
                skip += 1;
            }
        }
        if preserve_offsets {
            output.extend(std::iter::repeat_n(' ', skip));
        }
        output.push_str(&line[skip..]);
    }
    Cow::Owned(output)
}

pub(super) fn parse_html_fragment(input: &str) -> Result<HtmlTree, String> {
    if input.trim().is_empty() {
        return Err("空 HTML 块".into());
    }
    let bytes = input.as_bytes();
    let mut stack: Vec<HtmlElement> = vec![HtmlElement {
        tag: "__root__".into(),
        source: 0..input.len(),
        outer_range: 0..input.len(),
        attrs: Vec::new(),
        style: HtmlStyle::default(),
        children: Vec::new(),
    }];
    let mut i = 0;
    while i < bytes.len() {
        let Some(rel) = input[i..].find('<') else {
            let text = decode_html_entities_mapped(&input[i..], i);
            push_text_node(&mut stack.last_mut().unwrap().children, text);
            break;
        };
        if rel > 0 {
            let text = decode_html_entities_mapped(&input[i..i + rel], i);
            push_text_node(&mut stack.last_mut().unwrap().children, text);
        }
        let tag_start = i + rel;
        let tail = &input[tag_start..];
        if tail.starts_with("<!--") {
            let Some(end_rel) = tail.find("-->") else {
                return Err("HTML 注释未闭合".into());
            };
            i = tag_start + end_rel + 3;
            continue;
        }
        if tail.starts_with("<!") {
            let Some(end_rel) = find_tag_end(tail) else {
                return Err("HTML 声明未闭合".into());
            };
            i = tag_start + end_rel + 1;
            continue;
        }
        let Some(end_rel) = find_tag_end(tail) else {
            return Err("HTML 标签未闭合（缺少 `>`）".into());
        };
        let raw_tag = &tail[1..end_rel];
        i = tag_start + end_rel + 1;

        let trimmed = raw_tag.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(close_name) = trimmed.strip_prefix('/') {
            let close_tag = close_name
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if !close_tag.is_empty()
                && let Some(pos) = stack.iter().rposition(|el| el.tag == close_tag)
                && pos > 0
            {
                while stack.len() > pos {
                    let mut closed = stack.pop().unwrap();
                    closed.outer_range.end = if stack.len() == pos { i } else { tag_start };
                    stack.last_mut().unwrap().children.push(HtmlNode::Element(closed));
                }
            }
            continue;
        }

        let self_closing_slash = trimmed.ends_with('/');
        let inner = if self_closing_slash {
            trimmed[..trimmed.len() - 1].trim_end()
        } else {
            trimmed
        };
        let (tag_name, attrs) = parse_open_tag(inner);
        if tag_name.is_empty() {
            continue;
        }

        // `<script>` / `<style>` 原文在编辑器中不执行、不透出为正文文本。
        if matches!(tag_name.as_str(), "script" | "style") && !self_closing_slash {
            let close_needle = format!("</{tag_name}");
            let lower_rest = input[i..].to_ascii_lowercase();
            if let Some(rel_close) = lower_rest.find(&close_needle) {
                let after = &input[i + rel_close + close_needle.len()..];
                if let Some(gt) = after.find('>') {
                    i = i + rel_close + close_needle.len() + gt + 1;
                } else {
                    return Err(format!("<{tag_name}> 标签未闭合"));
                }
            }
            continue;
        }

        let mut style = HtmlStyle::default();
        for (k, v) in &attrs {
            match k.as_str() {
                "style" => apply_inline_css(&mut style, v),
                "align" => {
                    style.text_align = match v.trim().to_ascii_lowercase().as_str() {
                        "center" => Some(HtmlAlign::Center),
                        "right" => Some(HtmlAlign::Right),
                        "left" => Some(HtmlAlign::Left),
                        _ => style.text_align,
                    };
                }
                "valign" => {
                    style.vertical_align = match v.trim().to_ascii_lowercase().as_str() {
                        "top" => Some(HtmlVAlign::Top),
                        "middle" | "center" => Some(HtmlVAlign::Middle),
                        "bottom" => Some(HtmlVAlign::Bottom),
                        _ => style.vertical_align,
                    };
                }
                "width" => {
                    if let Some(len) = parse_attr_length(v) {
                        style.width = Some(len);
                    }
                }
                "height" => {
                    if let Some(CssLength::Px(h)) = parse_attr_length(v) {
                        style.height = Some(h);
                    }
                }
                "bgcolor" => {
                    if let Some(c) = parse_css_color(v) {
                        style.background = Some(c);
                    }
                }
                _ => {}
            }
        }

        // `<svg>` 保留完整原始 XML 区间（不小写化 `viewBox`/`linearGradient` 等大小写敏感属性），
        // 且不把内部 `<text>` 等矢量节点拆解为普通 HTML 文本节点。
        if tag_name == "svg" && !self_closing_slash {
            let Some(svg_end) = find_matching_svg_close(input, i) else {
                return Err("<svg> 标签未闭合".into());
            };
            let elem = HtmlElement {
                tag: tag_name,
                source: tag_start..i,
                outer_range: tag_start..svg_end,
                attrs,
                style,
                children: Vec::new(),
            };
            stack.last_mut().unwrap().children.push(HtmlNode::Element(elem));
            i = svg_end;
            continue;
        }

        // HTML5 容错：`<ruby>` 内省略闭合 `</rt>` / `</rp>` 时，遇下一个 `<rt>` / `<rp>` / `<rb>` 自动闭合前一个。
        if matches!(tag_name.as_str(), "rt" | "rp" | "rb")
            && stack
                .last()
                .is_some_and(|top| matches!(top.tag.as_str(), "rt" | "rp"))
            && stack.iter().any(|el| el.tag == "ruby")
        {
            let mut closed = stack.pop().unwrap();
            closed.outer_range.end = tag_start;
            stack.last_mut().unwrap().children.push(HtmlNode::Element(closed));
        }

        // HTML5 容错：同表内省略 `</td>` / `</th>` / `</tr>` / `</thead>` / `<tbody>` / `<tfoot>` 等闭合标签时自动收束。
        close_implicit_table_tags(&mut stack, &tag_name, tag_start);

        let elem = HtmlElement {
            tag: tag_name.clone(),
            source: tag_start..i,
            outer_range: tag_start..i,
            attrs,
            style,
            children: Vec::new(),
        };
        // 超出最大嵌套深度后平铺挂到当前最深有效容器，保留文本可见性同时杜绝递归栈溢出。
        if self_closing_slash || is_void_tag(&tag_name) || stack.len() >= HTML_MAX_NESTING_DEPTH {
            stack.last_mut().unwrap().children.push(HtmlNode::Element(elem));
        } else {
            stack.push(elem);
        }
    }

    while stack.len() > 1 {
        let mut unclosed = stack.pop().unwrap();
        unclosed.outer_range.end = input.len();
        stack.last_mut().unwrap().children.push(HtmlNode::Element(unclosed));
    }
    Ok(HtmlTree {
        nodes: stack.pop().unwrap().children,
    })
}

fn close_implicit_table_tags(stack: &mut Vec<HtmlElement>, tag_name: &str, tag_start: usize) {
    let Some(table_pos) = stack.iter().rposition(|el| el.tag == "table") else {
        return;
    };
    let close_to = match tag_name {
        "td" | "th" => {
            let floor = stack[table_pos..]
                .iter()
                .rposition(|el| matches!(el.tag.as_str(), "table" | "tr" | "thead" | "tbody" | "tfoot"))
                .map_or(table_pos, |rel| table_pos + rel);
            stack[floor + 1..]
                .iter()
                .position(|el| matches!(el.tag.as_str(), "td" | "th"))
                .map(|rel| floor + 1 + rel)
        }
        "tr" => {
            let floor = stack[table_pos..]
                .iter()
                .rposition(|el| matches!(el.tag.as_str(), "table" | "thead" | "tbody" | "tfoot"))
                .map_or(table_pos, |rel| table_pos + rel);
            stack[floor + 1..]
                .iter()
                .position(|el| el.tag == "tr")
                .map(|rel| floor + 1 + rel)
        }
        "thead" | "tbody" | "tfoot" => stack[table_pos + 1..]
            .iter()
            .position(|el| {
                matches!(
                    el.tag.as_str(),
                    "thead" | "tbody" | "tfoot" | "tr" | "colgroup" | "caption"
                )
            })
            .map(|rel| table_pos + 1 + rel),
        "colgroup" => stack[table_pos + 1..]
            .iter()
            .position(|el| matches!(el.tag.as_str(), "colgroup" | "caption"))
            .map(|rel| table_pos + 1 + rel),
        "caption" => stack[table_pos + 1..]
            .iter()
            .position(|el| el.tag == "caption")
            .map(|rel| table_pos + 1 + rel),
        _ => None,
    };
    if let Some(pos) = close_to {
        while stack.len() > pos {
            let mut closed = stack.pop().unwrap();
            closed.outer_range.end = tag_start;
            stack.last_mut().unwrap().children.push(HtmlNode::Element(closed));
        }
    }
}

fn push_text_node(children: &mut Vec<HtmlNode>, text: HtmlText) {
    if text.text.is_empty() {
        return;
    }
    if let Some(HtmlNode::Text(prev)) = children.last_mut() {
        prev.append(text);
    } else {
        children.push(HtmlNode::Text(text));
    }
}

/// 从 `<svg ...>` 开标签结束位置 `from` 起查找配对 `</svg>` 闭标签末尾偏移（跳过注释、引号与嵌套 `<svg>`）。
fn find_matching_svg_close(input: &str, from: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut depth = 1usize;
    let mut i = from;
    while i < bytes.len() {
        let rel = input[i..].find('<')?;
        let pos = i + rel;
        let tail = &input[pos..];
        if tail.starts_with("<!--") {
            let end = tail[4..].find("-->")?;
            i = pos + 4 + end + 3;
            continue;
        }
        if tail.starts_with("<![CDATA[") {
            let end = tail[9..].find("]]>")?;
            i = pos + 9 + end + 3;
            continue;
        }
        let end_rel = find_tag_end(tail)?;
        let raw_tag = tail[1..end_rel].trim();
        let next_i = pos + end_rel + 1;
        if let Some(close_rest) = raw_tag.strip_prefix('/') {
            let close_name = close_rest
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
                .count();
            if close_rest[..close_name].eq_ignore_ascii_case("svg") {
                depth -= 1;
                if depth == 0 {
                    return Some(next_i);
                }
            }
        } else if !raw_tag.starts_with('!') && !raw_tag.starts_with('?') {
            let self_closing = raw_tag.ends_with('/');
            let name_len = raw_tag
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
                .count();
            if name_len == 3
                && raw_tag[..3].eq_ignore_ascii_case("svg")
                && raw_tag
                    .as_bytes()
                    .get(3)
                    .is_none_or(|&b| b.is_ascii_whitespace() || b == b'/')
                && !self_closing
            {
                depth += 1;
            }
        }
        i = next_i;
    }
    None
}

pub(super) fn find_tag_end(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    let mut quote: Option<u8> = None;
    for (idx, &b) in bytes.iter().enumerate().skip(1) {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if matches!(b, b'"' | b'\'') {
            quote = Some(b);
        } else if b == b'>' {
            return Some(idx);
        }
    }
    None
}

pub(super) fn parse_open_tag(inner: &str) -> (String, Vec<(String, String)>) {
    let bytes = inner.as_bytes();
    let name_len = bytes
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(**b, b'-' | b'_'))
        .count();
    let tag_name = inner[..name_len].to_ascii_lowercase();
    let mut attrs = Vec::new();
    let mut i = name_len;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let key = inner[key_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let val = if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
                let q = bytes[i];
                i += 1;
                let v_start = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                let raw = &inner[v_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                decode_html_entities(raw)
            } else {
                let v_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                decode_html_entities(&inner[v_start..i])
            };
            if !key.is_empty() {
                attrs.push((key, val));
            }
        } else if !key.is_empty() {
            attrs.push((key, String::new()));
        }
    }
    (tag_name, attrs)
}

fn apply_inline_css(style: &mut HtmlStyle, css: &str) {
    for decl in css.split(';') {
        let Some((raw_k, raw_v)) = decl.split_once(':') else {
            continue;
        };
        let key = raw_k.trim().to_ascii_lowercase();
        let val = raw_v.trim();
        if val.is_empty() {
            continue;
        }
        match key.as_str() {
            "color" => {
                if let Some(c) = parse_css_color(val) {
                    style.color = Some(c);
                }
            }
            "background-color" | "background" => {
                if let Some(c) = parse_css_color(val) {
                    style.background = Some(c);
                }
            }
            "padding" => apply_box_edges(&mut style.padding, val),
            "padding-top" => {
                style.padding.top = parse_clamped_spacing(val).or(style.padding.top)
            }
            "padding-right" => {
                style.padding.right = parse_clamped_spacing(val).or(style.padding.right)
            }
            "padding-bottom" => {
                style.padding.bottom = parse_clamped_spacing(val).or(style.padding.bottom)
            }
            "padding-left" => {
                style.padding.left = parse_clamped_spacing(val).or(style.padding.left)
            }
            "margin" => apply_box_edges(&mut style.margin, val),
            "margin-top" => style.margin.top = parse_clamped_spacing(val).or(style.margin.top),
            "margin-right" => {
                style.margin.right = parse_clamped_spacing(val).or(style.margin.right)
            }
            "margin-bottom" => {
                style.margin.bottom = parse_clamped_spacing(val).or(style.margin.bottom)
            }
            "margin-left" => style.margin.left = parse_clamped_spacing(val).or(style.margin.left),
            "border" => {
                if let Some(b) = parse_border_value(val) {
                    style.border_top = Some(b);
                    style.border_right = Some(b);
                    style.border_bottom = Some(b);
                    style.border_left = Some(b);
                }
            }
            "border-top" => style.border_top = parse_border_value(val).or(style.border_top),
            "border-right" => style.border_right = parse_border_value(val).or(style.border_right),
            "border-bottom" => {
                style.border_bottom = parse_border_value(val).or(style.border_bottom)
            }
            "border-left" => style.border_left = parse_border_value(val).or(style.border_left),
            "border-radius" => {
                if let Some(r) = parse_px_value(val) {
                    style.border_radius = Some(r.clamp(0.0, HTML_BORDER_RADIUS_MAX));
                }
            }
            "font-size" => {
                if let Some(sz) = parse_px_value(val).filter(|&v| v > 0.0) {
                    style.font_size = Some(sz.clamp(HTML_FONT_SIZE_MIN, HTML_FONT_SIZE_MAX));
                }
            }
            "font-weight" => {
                let lower = val.to_ascii_lowercase();
                if lower == "bold" || lower == "bolder" || lower.parse::<u16>().is_ok_and(|w| w >= 600) {
                    style.bold = Some(true);
                } else if lower == "normal" || lower.parse::<u16>().is_ok_and(|w| w < 600) {
                    style.bold = Some(false);
                }
            }
            "font-style" => {
                let lower = val.to_ascii_lowercase();
                if matches!(lower.as_str(), "italic" | "oblique") {
                    style.italic = Some(true);
                } else if lower == "normal" {
                    style.italic = Some(false);
                }
            }
            "text-decoration" | "text-decoration-line" => {
                let lower = val.to_ascii_lowercase();
                if lower.contains("underline") {
                    style.underline = Some(true);
                }
                if lower.contains("line-through") {
                    style.strikethrough = Some(true);
                }
            }
            "text-align" => {
                style.text_align = match val.to_ascii_lowercase().as_str() {
                    "center" => Some(HtmlAlign::Center),
                    "right" | "end" => Some(HtmlAlign::Right),
                    "left" | "start" => Some(HtmlAlign::Left),
                    _ => style.text_align,
                };
            }
            "vertical-align" => {
                style.vertical_align = match val.to_ascii_lowercase().as_str() {
                    "top" | "text-top" => Some(HtmlVAlign::Top),
                    "middle" => Some(HtmlVAlign::Middle),
                    "bottom" | "text-bottom" => Some(HtmlVAlign::Bottom),
                    _ => style.vertical_align,
                };
            }
            "width" => style.width = parse_css_length(val).or(style.width),
            "max-width" => style.max_width = parse_css_length(val).or(style.max_width),
            "height" => style.height = parse_px_value(val).or(style.height),
            "zoom" => {
                let v = val.trim();
                let parsed = if let Some(num) = v.strip_suffix('%') {
                    num.trim().parse::<f64>().ok().map(|p| p / 100.0)
                } else {
                    v.parse::<f64>().ok()
                };
                if let Some(z) = parsed.filter(|z| z.is_finite() && *z > 0.0) {
                    style.zoom =
                        Some(z.clamp(f64::from(IMAGE_ZOOM_MIN), f64::from(IMAGE_ZOOM_MAX)) as f32);
                }
            }
            "gap" => style.gap = parse_clamped_spacing(val).or(style.gap),
            "display" => {
                style.display = match val.to_ascii_lowercase().as_str() {
                    "none" => Some(HtmlDisplay::None),
                    "block" => Some(HtmlDisplay::Block),
                    "inline" | "inline-block" => Some(HtmlDisplay::Inline),
                    "flex" => Some(HtmlDisplay::Flex),
                    _ => style.display,
                };
            }
            _ => {}
        }
    }
}

fn parse_clamped_spacing(val: &str) -> Option<f32> {
    parse_px_value(val).map(|n| n.clamp(0.0, HTML_SPACING_MAX))
}

fn apply_box_edges(edges: &mut EdgeSizes, val: &str) {
    let nums: Vec<f32> = val
        .split_whitespace()
        .filter_map(parse_clamped_spacing)
        .collect();
    match nums.as_slice() {
        [all] => {
            edges.top = Some(*all);
            edges.right = Some(*all);
            edges.bottom = Some(*all);
            edges.left = Some(*all);
        }
        [v, h] => {
            edges.top = Some(*v);
            edges.bottom = Some(*v);
            edges.right = Some(*h);
            edges.left = Some(*h);
        }
        [t, h, b] => {
            edges.top = Some(*t);
            edges.right = Some(*h);
            edges.left = Some(*h);
            edges.bottom = Some(*b);
        }
        [t, r, b, l, ..] => {
            edges.top = Some(*t);
            edges.right = Some(*r);
            edges.bottom = Some(*b);
            edges.left = Some(*l);
        }
        _ => {}
    }
}

fn parse_border_value(val: &str) -> Option<(f32, Option<HtmlColor>)> {
    if val.eq_ignore_ascii_case("none") || val.trim() == "0" {
        return Some((0.0, None));
    }
    let mut width = None;
    let mut color = None;
    // 先把 `rgb(...)` / `rgba(...)` 整体提取，避免内部空格被拆分。
    let mut rest = val.to_owned();
    if let Some(idx) = rest.to_ascii_lowercase().find("rgb")
        && let Some(end) = rest[idx..].find(')')
    {
        let fn_str = &rest[idx..idx + end + 1];
        color = parse_css_color(fn_str);
        rest.replace_range(idx..idx + end + 1, " ");
    }
    for part in rest.split_whitespace() {
        if width.is_none()
            && let Some(w) = parse_px_value(part)
        {
            width = Some(w.clamp(0.0, HTML_BORDER_WIDTH_MAX));
        } else if color.is_none()
            && let Some(c) = parse_css_color(part)
        {
            color = Some(c);
        }
    }
    width.map(|w| (w, color))
}

fn parse_px_value(val: &str) -> Option<f32> {
    let v = val.trim().to_ascii_lowercase();
    if v == "0" {
        return Some(0.0);
    }
    let (num, factor) = if let Some(num) = v.strip_suffix("px") {
        (num.trim(), 1.0_f64)
    } else if let Some(num) = v.strip_suffix("rem").or_else(|| v.strip_suffix("em")) {
        (num.trim(), 16.0_f64)
    } else {
        return None;
    };
    let parsed = num.parse::<f64>().ok()?;
    if !parsed.is_finite() || parsed < 0.0 {
        return None;
    }
    let px = parsed * factor;
    if !px.is_finite() || px < 0.0 {
        return None;
    }
    Some(px.clamp(0.0, f64::from(IMAGE_DIM_MAX_PX)) as f32)
}

fn parse_css_length(val: &str) -> Option<CssLength> {
    let v = val.trim();
    if let Some(pct) = v.strip_suffix('%') {
        return pct
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .map(|n| CssLength::Percent(n.clamp(0.0, 100.0) as f32));
    }
    parse_px_value(v).map(CssLength::Px)
}

fn parse_attr_length(val: &str) -> Option<CssLength> {
    let v = val.trim();
    if let Some(len) = parse_css_length(v) {
        return Some(len);
    }
    v.parse::<f64>()
        .ok()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| CssLength::Px(n.clamp(0.0, f64::from(IMAGE_DIM_MAX_PX)) as f32))
}

pub(super) fn parse_css_color(val: &str) -> Option<HtmlColor> {
    let v = val.trim();
    if let Some(hex) = v.strip_prefix('#') {
        let bytes = hex.as_bytes();
        return match bytes.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                Some(HtmlColor::rgba(r, g, b, 1.0))
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some(HtmlColor::rgba(r, g, b, 1.0))
            }
            8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let a = u8::from_str_radix(&hex[6..8], 16).ok()? as f32 / 255.0;
                Some(HtmlColor::rgba(r, g, b, a))
            }
            _ => None,
        };
    }
    let lower = v.to_ascii_lowercase();
    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))
        .and_then(|s| s.strip_suffix(')'))
    {
        let normalized = inner.replace('/', ",");
        let parts: Vec<&str> = if normalized.contains(',') {
            normalized.split(',').map(str::trim).collect()
        } else {
            normalized.split_whitespace().collect()
        };
        if parts.len() >= 3 {
            let r = parse_u8_channel(parts[0])?;
            let g = parse_u8_channel(parts[1])?;
            let b = parse_u8_channel(parts[2])?;
            let a = if let Some(alpha) = parts.get(3) {
                parse_alpha(alpha)?
            } else {
                1.0
            };
            return Some(HtmlColor::rgba(r, g, b, a));
        }
        return None;
    }
    named_css_color(&lower)
}

fn parse_u8_channel(part: &str) -> Option<u8> {
    if let Some(pct) = part.strip_suffix('%') {
        let p = pct.trim().parse::<f32>().ok()?;
        return Some(((p / 100.0) * 255.0).round().clamp(0.0, 255.0) as u8);
    }
    part.trim()
        .parse::<f32>()
        .ok()
        .map(|n| n.round().clamp(0.0, 255.0) as u8)
}

fn parse_alpha(part: &str) -> Option<f32> {
    if let Some(pct) = part.strip_suffix('%') {
        return pct
            .trim()
            .parse::<f32>()
            .ok()
            .map(|p| (p / 100.0).clamp(0.0, 1.0));
    }
    part.trim().parse::<f32>().ok().map(|a| a.clamp(0.0, 1.0))
}

fn named_css_color(name: &str) -> Option<HtmlColor> {
    let (r, g, b, a) = match name {
        "transparent" => (0, 0, 0, 0.0),
        "black" => (0, 0, 0, 1.0),
        "white" => (255, 255, 255, 1.0),
        "red" => (255, 0, 0, 1.0),
        "green" => (0, 128, 0, 1.0),
        "blue" => (0, 0, 255, 1.0),
        "yellow" => (255, 255, 0, 1.0),
        "orange" => (255, 165, 0, 1.0),
        "purple" => (128, 0, 128, 1.0),
        "pink" => (255, 192, 203, 1.0),
        "cyan" | "aqua" => (0, 255, 255, 1.0),
        "gray" | "grey" => (128, 128, 128, 1.0),
        "lightgray" | "lightgrey" => (211, 211, 211, 1.0),
        "darkgray" | "darkgrey" => (169, 169, 169, 1.0),
        "silver" => (192, 192, 192, 1.0),
        "navy" => (0, 0, 128, 1.0),
        "teal" => (0, 128, 128, 1.0),
        "maroon" => (128, 0, 0, 1.0),
        "olive" => (128, 128, 0, 1.0),
        "lime" => (0, 255, 0, 1.0),
        _ => return None,
    };
    Some(HtmlColor::rgba(r, g, b, a))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_welcome_callout_box_with_rgba_and_border_left() {
        let html = r#"<div style="padding: 12px 16px; border-left: 4px solid #3498db; background-color: rgba(52, 152, 219, 0.1); border-radius: 4px;">
  <strong>自定义 HTML 容器测试：</strong> Typora 允许直接混写原生的 HTML 块级元素。
</div>"#;
        let tree = parse_html_fragment(html).expect("应成功解析欢迎页 HTML 卡片");
        assert_eq!(tree.nodes.len(), 1);
        let HtmlNode::Element(el) = &tree.nodes[0] else {
            panic!("预期顶层 div 元素");
        };
        assert_eq!(el.tag, "div");
        assert_eq!(el.style.padding.top, Some(12.0));
        assert_eq!(el.style.padding.left, Some(16.0));
        assert_eq!(
            el.style.border_left,
            Some((4.0, Some(HtmlColor::rgba(0x34, 0x98, 0xdb, 1.0))))
        );
        assert_eq!(
            el.style.background,
            Some(HtmlColor::rgba(52, 152, 219, 0.1))
        );
        assert_eq!(el.style.border_radius, Some(4.0));
    }

    #[test]
    fn tolerates_void_tags_and_reports_unclosed_angle_bracket() {
        let html = "<div>hello<br>world<img src=\"a.png\" width=\"120\"></div>";
        let tree = parse_html_fragment(html).expect("应容错无斜杠 void 标签");
        let HtmlNode::Element(el) = &tree.nodes[0] else {
            panic!("expected div");
        };
        assert_eq!(el.children.len(), 4);

        assert!(parse_html_fragment("<div style=\"color: red\"").is_err());
    }

    #[test]
    fn parses_multimedia_and_table_and_link_attributes() {
        let html = r#"
<video poster="cover.png" width="640" height="360" controls muted>
  <source src="demo.mp4" type="video/mp4">
</video>
<audio src="track.mp3" controls></audio>
<iframe src="https://example.com/embed" title="示例嵌入" width="100%" height="300"></iframe>
<table><tr><th>列</th></tr><tr><td><a href="https://example.com">链接</a></td></tr></table>
"#;
        let tree = parse_html_fragment(html).expect("应成功解析多媒体与表格 HTML");
        let elements: Vec<&HtmlElement> = tree
            .nodes
            .iter()
            .filter_map(|n| match n {
                HtmlNode::Element(el) => Some(el),
                HtmlNode::Text(_) => None,
            })
            .collect();
        assert_eq!(elements.len(), 4);
        assert_eq!(elements[0].tag, "video");
        assert_eq!(elements[0].attr("poster"), Some("cover.png"));
        assert!(elements[0].has_attr("controls"));
        assert_eq!(elements[1].tag, "audio");
        assert_eq!(elements[2].tag, "iframe");
        assert_eq!(elements[2].style.width, Some(CssLength::Percent(100.0)));
        assert_eq!(elements[3].tag, "table");
    }

    #[test]
    fn maps_text_and_entities_to_exact_source_ranges() {
        let html = r#"<div><strong>测试</strong> &amp; <span>示例</span></div>"#;
        let tree = parse_html_fragment(html).expect("应成功解析带实体与标签的 HTML");
        let HtmlNode::Element(div_el) = &tree.nodes[0] else {
            panic!("expected div");
        };
        let HtmlNode::Element(strong_el) = &div_el.children[0] else {
            panic!("expected strong");
        };
        let HtmlNode::Text(strong_text) = &strong_el.children[0] else {
            panic!("expected strong text");
        };
        assert_eq!(strong_text.text, "测试");
        assert_eq!(
            &html[strong_text.spans[0].source.clone()],
            "测试"
        );

        let HtmlNode::Text(mid_text) = &div_el.children[1] else {
            panic!("expected middle text");
        };
        assert_eq!(mid_text.text, " & ");
        let amp_span = mid_text
            .spans
            .iter()
            .find(|s| &mid_text.text[s.local.clone()] == "&")
            .expect("应包含 & 实体映射");
        assert_eq!(&html[amp_span.source.clone()], "&amp;");
    }

    #[test]
    fn ruby_auto_closes_implicit_rt_and_rp_tags() {
        let html = "<ruby>漢<rt>かん<rt>字<rt>じ</ruby>";
        let tree = parse_html_fragment(html).expect("应成功解析省略闭合 </rt> 的 ruby");
        let HtmlNode::Element(ruby) = &tree.nodes[0] else {
            panic!("expected ruby");
        };
        assert_eq!(ruby.tag, "ruby");
        let rt_count = ruby
            .children
            .iter()
            .filter(|n| matches!(n, HtmlNode::Element(el) if el.tag == "rt"))
            .count();
        assert_eq!(rt_count, 3);
    }

    #[test]
    fn parses_table_span_and_vertical_align_attributes() {
        let html = r#"<table><tr><td colspan="2" rowspan="3" valign="top">A</td><td style="vertical-align: bottom;">B</td></tr></table>"#;
        let tree = parse_html_fragment(html).expect("应成功解析带 span 与垂直对齐的表格");
        let HtmlNode::Element(table) = &tree.nodes[0] else {
            panic!("expected table");
        };
        let HtmlNode::Element(tr) = &table.children[0] else {
            panic!("expected tr");
        };
        let HtmlNode::Element(td_a) = &tr.children[0] else {
            panic!("expected td A");
        };
        let HtmlNode::Element(td_b) = &tr.children[1] else {
            panic!("expected td B");
        };
        assert_eq!(td_a.attr("colspan"), Some("2"));
        assert_eq!(td_a.attr("rowspan"), Some("3"));
        assert_eq!(td_a.style.vertical_align, Some(HtmlVAlign::Top));
        assert_eq!(td_b.style.vertical_align, Some(HtmlVAlign::Bottom));
    }

    #[test]
    fn implicitly_closes_omitted_table_cell_row_and_group_tags_without_breaking_nesting() {
        let html = r#"<table><thead><tr><th>H1<th>H2<tbody><tr><td><table><tr><td>内1<td>内2</table><td>外2<tr><td>A<td>B</table>"#;
        let tree = parse_html_fragment(html).expect("应容错省略闭合标签的 HTML 表格");
        let HtmlNode::Element(outer) = &tree.nodes[0] else {
            panic!("expected outer table");
        };
        let groups: Vec<&str> = outer
            .children
            .iter()
            .filter_map(|n| match n {
                HtmlNode::Element(el) => Some(el.tag.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(groups, ["thead", "tbody"]);
        let HtmlNode::Element(tbody) = outer
            .children
            .iter()
            .find(|n| matches!(n, HtmlNode::Element(el) if el.tag == "tbody"))
            .unwrap()
        else {
            unreachable!();
        };
        let trs: Vec<&HtmlElement> = tbody
            .children
            .iter()
            .filter_map(|n| match n {
                HtmlNode::Element(el) if el.tag == "tr" => Some(el),
                _ => None,
            })
            .collect();
        assert_eq!(trs.len(), 2);
        assert_eq!(
            trs[0]
                .children
                .iter()
                .filter(|n| matches!(n, HtmlNode::Element(el) if el.tag == "td"))
                .count(),
            2
        );
        assert_eq!(
            trs[1]
                .children
                .iter()
                .filter(|n| matches!(n, HtmlNode::Element(el) if el.tag == "td"))
                .count(),
            2
        );
    }

    #[test]
    fn svg_preserves_outer_range_case_sensitive_attrs_and_isolates_text_nodes() {
        let html = r#"<div>前文<svg width="120" height="60" viewBox="0 0 120 60" preserveAspectRatio="xMidYMid meet"><defs><linearGradient id="g1"><stop offset="0%" stop-color="currentColor"/></linearGradient></defs><text x="10" y="30">不应泄漏</text></svg>后文</div>"#;
        let tree = parse_html_fragment(html).expect("应成功解析内嵌 SVG");
        let HtmlNode::Element(div_el) = &tree.nodes[0] else {
            panic!("expected div");
        };
        assert_eq!(div_el.children.len(), 3);
        let HtmlNode::Element(svg_el) = &div_el.children[1] else {
            panic!("expected svg");
        };
        assert_eq!(svg_el.tag, "svg");
        assert!(svg_el.children.is_empty(), "SVG 内部节点不得拆解为 HTML 文本节点");
        let raw_svg = &html[svg_el.outer_range.clone()];
        assert!(raw_svg.starts_with("<svg "));
        assert!(raw_svg.ends_with("</svg>"));
        assert!(raw_svg.contains("viewBox=\"0 0 120 60\""));
        assert!(raw_svg.contains("preserveAspectRatio=\"xMidYMid meet\""));
        assert!(raw_svg.contains("<linearGradient"));
        assert!(raw_svg.contains("currentColor"));

        // 嵌套 SVG 与自闭合 SVG 均准确闭合，未闭合 SVG 返回错误。
        let nested = "<svg width=\"20\" height=\"20\"><svg width=\"10\" height=\"10\"></svg></svg>";
        let t_nested = parse_html_fragment(nested).expect("嵌套 svg 应匹配外层闭合标签");
        let HtmlNode::Element(outer) = &t_nested.nodes[0] else {
            panic!("expected outer svg");
        };
        assert_eq!(&nested[outer.outer_range.clone()], nested);

        let self_close = "<svg width=\"12\" height=\"12\"/>";
        let t_sc = parse_html_fragment(self_close).expect("自闭合 svg 应成功解析");
        let HtmlNode::Element(sc_el) = &t_sc.nodes[0] else {
            panic!("expected self-closing svg");
        };
        assert_eq!(&self_close[sc_el.outer_range.clone()], self_close);

        assert!(parse_html_fragment("<svg width=\"20\" height=\"20\"><rect/>").is_err());
    }

    #[test]
    fn clamps_extreme_css_values_rejects_negatives_and_caps_nesting_depth() {
        let html = r#"<div style="font-size: 999999px; padding: 999999px; margin: 999999px; gap: 999999px; border: 999999px solid red; border-radius: 999999px; width: 999999px; max-width: 500%; height: 999999px; zoom: 99999%;">ok</div>"#;
        let tree = parse_html_fragment(html).unwrap();
        let HtmlNode::Element(el) = &tree.nodes[0] else {
            panic!("expected div");
        };
        assert_eq!(el.style.font_size, Some(HTML_FONT_SIZE_MAX));
        assert_eq!(el.style.padding.top, Some(HTML_SPACING_MAX));
        assert_eq!(el.style.margin.left, Some(HTML_SPACING_MAX));
        assert_eq!(el.style.gap, Some(HTML_SPACING_MAX));
        assert_eq!(el.style.border_top.map(|(w, _)| w), Some(HTML_BORDER_WIDTH_MAX));
        assert_eq!(el.style.border_radius, Some(HTML_BORDER_RADIUS_MAX));
        assert_eq!(el.style.width, Some(CssLength::Px(IMAGE_DIM_MAX_PX)));
        assert_eq!(el.style.max_width, Some(CssLength::Percent(100.0)));
        assert_eq!(el.style.height, Some(IMAGE_DIM_MAX_PX));
        assert_eq!(el.style.zoom, Some(IMAGE_ZOOM_MAX));

        // 负值与非有限值拒绝，极小字号钳制至下限。
        let neg = r#"<div style="font-size: -10px; padding: -20px; margin: -5px; border-radius: -4px; zoom: -2; width: NaNpx;">x</div>"#;
        let tree_neg = parse_html_fragment(neg).unwrap();
        let HtmlNode::Element(el_neg) = &tree_neg.nodes[0] else {
            panic!("expected div");
        };
        assert_eq!(el_neg.style.font_size, None);
        assert_eq!(el_neg.style.padding.top, None);
        assert_eq!(el_neg.style.margin.top, None);
        assert_eq!(el_neg.style.border_radius, None);
        assert_eq!(el_neg.style.zoom, None);
        assert_eq!(el_neg.style.width, None);

        let tiny = r#"<span style="font-size: 2px; zoom: 1e38;">tiny</span>"#;
        let tree_tiny = parse_html_fragment(tiny).unwrap();
        let HtmlNode::Element(el_tiny) = &tree_tiny.nodes[0] else {
            panic!("expected span");
        };
        assert_eq!(el_tiny.style.font_size, Some(HTML_FONT_SIZE_MIN));
        assert_eq!(el_tiny.style.zoom, Some(IMAGE_ZOOM_MAX));

        // 200 层嵌套 <div> 限制深度且保留深层正文文本，不栈溢出。
        let mut deep = String::new();
        for _ in 0..200 {
            deep.push_str("<div>");
        }
        deep.push_str("深层正文");
        for _ in 0..200 {
            deep.push_str("</div>");
        }
        let deep_tree = parse_html_fragment(&deep).expect("200 层嵌套应安全解析");
        fn measure_depth(nodes: &[HtmlNode]) -> (usize, bool) {
            let mut max_d = 0;
            let mut found = false;
            for n in nodes {
                match n {
                    HtmlNode::Text(t) => {
                        if t.text.contains("深层正文") {
                            found = true;
                        }
                    }
                    HtmlNode::Element(e) => {
                        let (cd, cf) = measure_depth(&e.children);
                        max_d = max_d.max(1 + cd);
                        found |= cf;
                    }
                }
            }
            (max_d, found)
        }
        let (max_depth, found_text) = measure_depth(&deep_tree.nodes);
        assert!(max_depth <= HTML_MAX_NESTING_DEPTH, "got depth {max_depth}");
        assert!(found_text, "深层文本应平铺保留可见");
    }
}
