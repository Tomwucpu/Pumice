//! 图片 Markdown 与 HTML `<img>` 源码解析与无损改写（缩放、语法互转、目标路径替换）。

use super::model::{IMAGE_ZOOM_MAX_PERCENT, IMAGE_ZOOM_MIN_PERCENT};

/// 统一解析后的图片源码结构。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageParts {
    /// 原文是否为 HTML `<img>` 语法。
    pub is_html: bool,
    /// 图片源地址（已解码 HTML 实体或剥离 Markdown `<...>` 尖括号）。
    pub src: String,
    /// 替代文本 `alt`。
    pub alt: String,
    /// 可选标题 `title`。
    pub title: Option<String>,
    /// 可选内联 `style` 属性值。
    pub style: Option<String>,
    /// 除 `src`/`alt`/`title`/`style` 外的其余 HTML 属性（保留顺序）。
    pub extra_attrs: Vec<(String, Option<String>)>,
}

impl ImageParts {
    /// 提取当前 `style` 中的 `zoom` 百分比（例如 `zoom: 50%` -> `Some(50)`，`zoom: 1.5` -> `Some(150)`）。
    pub fn zoom_percent(&self) -> Option<u16> {
        self.style.as_deref().and_then(parse_zoom_percent)
    }
}

/// 统一解析 Markdown `![alt](src "title")` 或 HTML `<img ...>` 片段。
pub fn parse_image_parts(raw: &str) -> Option<ImageParts> {
    let trimmed = raw.trim();
    if trimmed.starts_with("![") {
        parse_markdown_image(trimmed)
    } else if trimmed.len() >= 5
        && trimmed.as_bytes()[0] == b'<'
        && trimmed[1..].get(..3).is_some_and(|s| s.eq_ignore_ascii_case("img"))
    {
        parse_html_image(trimmed)
    } else {
        None
    }
}

/// 应用图片缩放百分比：
/// - `percent == 100`：若原为 HTML `<img>` 则移除 `style` 中的 `zoom`（若 `style` 清空则去掉该属性）；若原为 Markdown 则保持不变。
/// - `percent != 100`：若原为 Markdown 则转为带 `style="zoom:{percent}%;"` 的 HTML `<img>`；若原为 HTML 则更新或追加 `zoom`。
pub fn apply_image_zoom(raw: &str, percent: u16) -> Option<String> {
    let percent = percent.clamp(IMAGE_ZOOM_MIN_PERCENT, IMAGE_ZOOM_MAX_PERCENT);
    let mut parts = parse_image_parts(raw)?;
    if percent == 100 {
        if !parts.is_html {
            return Some(raw.to_owned());
        }
        parts.style = update_style_zoom(parts.style.as_deref(), 100);
        return Some(format_html_image(&parts));
    }
    parts.is_html = true;
    parts.style = update_style_zoom(parts.style.as_deref(), percent);
    Some(format_html_image(&parts))
}

/// 在 Markdown `![alt](src)` 与 HTML `<img src="..." alt="..." />` 之间转换图片语法。
pub fn switch_image_syntax(raw: &str, to_html: bool) -> Option<String> {
    let parts = parse_image_parts(raw)?;
    if to_html {
        Some(format_html_image(&parts))
    } else {
        Some(format_markdown_image(
            &parts.src,
            &parts.alt,
            parts.title.as_deref(),
        ))
    }
}

/// 替换图片的目标地址 `src`，保留原有语法形态、`alt`、`title`、`style` 及其他属性。
pub fn replace_image_src(raw: &str, new_src: &str) -> Option<String> {
    let mut parts = parse_image_parts(raw)?;
    parts.src = new_src.to_owned();
    if parts.is_html {
        Some(format_html_image(&parts))
    } else {
        Some(format_markdown_image(
            &parts.src,
            &parts.alt,
            parts.title.as_deref(),
        ))
    }
}

pub(super) fn is_windows_local_path(dest: &str) -> bool {
    let bytes = dest.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/'))
        || dest.starts_with(r"\\")
}

fn starts_with_uri_scheme(dest: &str) -> bool {
    let Some(pos) = dest.find("://") else {
        return false;
    };
    let scheme = &dest[..pos];
    !scheme.is_empty()
        && scheme.as_bytes()[0].is_ascii_alphabetic()
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// 判断目标地址是否为 Windows 反斜杠路径（盘符 `C:\...`、UNC `\\...`、
/// 以及 Windows 相对路径 `.\_assets\a.png`、`..\_img\a.png`、`assets\_v1\a.png`）。
pub(super) fn is_windows_backslash_path(dest: &str) -> bool {
    dest.contains('\\') && !starts_with_uri_scheme(dest)
}

fn has_unbalanced_parens(dest: &str) -> bool {
    let mut depth = 0usize;
    for ch in dest.chars() {
        match ch {
            '(' => depth += 1,
            ')' => {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    depth != 0
}

/// 判断图片目标地址在 Markdown 行内语法中是否需要 `<...>` 包裹。
///
/// 对齐 Typora 1.14.18：常规本地路径（含空格、配对括号或 Windows 单反斜杠路径如
/// `D:\My Images\cat (1).png`、`./note.assets/图 1 (a).png`）直接裸写不加 `<...>`；
/// 仅在为空、含首尾空白、控制字符、`<>`、未配对括号或非 Windows 路径反斜杠时回退 `<...>`。
pub fn markdown_dest_needs_angles(dest: &str) -> bool {
    if dest.is_empty() || dest.trim() != dest {
        return true;
    }
    if dest
        .chars()
        .any(|ch| ch.is_ascii_control() || matches!(ch, '<' | '>'))
    {
        return true;
    }
    if has_unbalanced_parens(dest) {
        return true;
    }
    if dest.contains('\\') && !is_windows_local_path(dest) {
        return true;
    }
    false
}

/// 将目标地址格式化为 Markdown 行内链接目标（含必要时的 `<...>` 包裹）。
pub fn format_markdown_dest(dest: &str) -> String {
    if !markdown_dest_needs_angles(dest) {
        return dest.to_owned();
    }
    let mut out = String::with_capacity(dest.len() + 2);
    out.push('<');
    for ch in dest.chars() {
        if matches!(ch, '<' | '>' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('>');
    out
}

fn format_markdown_image(src: &str, alt: &str, title: Option<&str>) -> String {
    let dest = format_markdown_dest(src);
    let mut escaped_alt = String::with_capacity(alt.len());
    for ch in alt.chars() {
        if matches!(ch, '[' | ']' | '\\') {
            escaped_alt.push('\\');
        }
        escaped_alt.push(ch);
    }
    match title.filter(|t| !t.is_empty()) {
        Some(t) => {
            let escaped_title = t.replace('\\', "\\\\").replace('"', "\\\"");
            format!("![{escaped_alt}]({dest} \"{escaped_title}\")")
        }
        None => format!("![{escaped_alt}]({dest})"),
    }
}

fn escape_html_attr(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

pub(super) fn decode_html_entities(value: &str) -> String {
    if !value.contains('&') {
        return value.to_owned();
    }
    let mut out = String::with_capacity(value.len());
    let mut i = 0;
    while i < value.len() {
        if value.as_bytes()[i] == b'&'
            && let Some(semi) = value[i..].find(';')
        {
            let entity = &value[i + 1..i + semi];
            let decoded_char = match entity {
                "amp" => Some('&'),
                "quot" => Some('"'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "apos" => Some('\''),
                _ if entity.starts_with('#') => {
                    let num = &entity[1..];
                    let code = if let Some(hex) =
                        num.strip_prefix('x').or_else(|| num.strip_prefix('X'))
                    {
                        (!hex.is_empty() && hex.len() <= 6)
                            .then(|| u32::from_str_radix(hex, 16).ok())
                            .flatten()
                    } else {
                        (!num.is_empty() && num.len() <= 7)
                            .then(|| num.parse::<u32>().ok())
                            .flatten()
                    };
                    code.and_then(|c| (c != 0).then(|| char::from_u32(c)).flatten())
                }
                _ => None,
            };
            if let Some(ch) = decoded_char {
                out.push(ch);
                i += semi + 1;
                continue;
            }
        }
        let ch = value[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn format_html_image(parts: &ImageParts) -> String {
    let mut out = String::from("<img src=\"");
    out.push_str(&escape_html_attr(&parts.src));
    out.push_str("\" alt=\"");
    out.push_str(&escape_html_attr(&parts.alt));
    out.push('"');
    if let Some(title) = parts.title.as_deref().filter(|t| !t.is_empty()) {
        out.push_str(" title=\"");
        out.push_str(&escape_html_attr(title));
        out.push('"');
    }
    if let Some(style) = parts.style.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str(" style=\"");
        out.push_str(&escape_html_attr(style));
        out.push('"');
    }
    for (name, val) in &parts.extra_attrs {
        out.push(' ');
        out.push_str(name);
        if let Some(v) = val {
            out.push_str("=\"");
            out.push_str(&escape_html_attr(v));
            out.push('"');
        }
    }
    out.push_str(" />");
    out
}

fn parse_zoom_percent(style: &str) -> Option<u16> {
    let mut found = None;
    for decl in style.split(';') {
        let Some((prop, val)) = decl.split_once(':') else {
            continue;
        };
        if !prop.trim().eq_ignore_ascii_case("zoom") {
            continue;
        }
        let v = val.trim();
        let pct = if let Some(num) = v.strip_suffix('%') {
            num.trim().parse::<f64>().ok()
        } else {
            v.parse::<f64>().ok().map(|f| f * 100.0)
        };
        if let Some(p) = pct
            && p.is_finite()
            && p > 0.0
        {
            found = Some(
                p.round()
                    .clamp(
                        f64::from(IMAGE_ZOOM_MIN_PERCENT),
                        f64::from(IMAGE_ZOOM_MAX_PERCENT),
                    ) as u16,
            );
        }
    }
    found
}

fn update_style_zoom(existing_style: Option<&str>, percent: u16) -> Option<String> {
    let mut decls: Vec<String> = Vec::new();
    if let Some(style) = existing_style {
        for raw_decl in style.split(';') {
            let trimmed = raw_decl.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((prop, _)) = trimmed.split_once(':')
                && prop.trim().eq_ignore_ascii_case("zoom")
            {
                continue;
            }
            decls.push(trimmed.to_owned());
        }
    }
    if percent != 100 {
        decls.push(format!("zoom:{percent}%"));
    }
    if decls.is_empty() {
        None
    } else {
        let mut out = decls.join("; ");
        out.push(';');
        Some(out)
    }
}

pub(super) fn unescape_md_label(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(&next) = chars.peek()
            && next.is_ascii_punctuation()
        {
            out.push(next);
            chars.next();
            continue;
        }
        out.push(ch);
    }
    out
}

/// 在不含 `<...>` 的 Markdown 图片/链接目标内部拆出 `(target, title)`，
/// 对齐 Typora 允许未转义空格与配对括号（例如 `./assets/不存在的 中文 (1).png`），
/// 并在 Windows 反斜杠路径（盘符/UNC/相对反斜杠路径）中保留原始反斜杠不做 CommonMark 转义剥离。
pub(super) fn split_relaxed_dest_and_title(inner: &str) -> (String, Option<String>) {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }
    let win_path = is_windows_backslash_path(trimmed);
    let bytes = trimmed.as_bytes();
    if let Some(&close_q @ (b'"' | b'\'')) = bytes.last() {
        // 寻找末尾成对引号标题前的 `[ \t]+`，要求引号本身未转义且闭合在末尾。
        let mut paren_depth = 0usize;
        let mut esc = false;
        for (pos, ch) in trimmed.char_indices() {
            if esc {
                esc = false;
                continue;
            }
            match ch {
                '\\' if !win_path => esc = true,
                '(' => paren_depth += 1,
                ')' => paren_depth = paren_depth.saturating_sub(1),
                c if c.is_ascii_whitespace() && paren_depth == 0 => {
                    let after_ws = trimmed[pos..].trim_start_matches(|w: char| w.is_ascii_whitespace());
                    if after_ws.len() >= 2 && after_ws.as_bytes()[0] == close_q {
                        let title_body = &after_ws[1..];
                        let mut out = String::new();
                        let mut t_esc = false;
                        let mut closed_at = None;
                        for (t_pos, t_ch) in title_body.char_indices() {
                            if t_esc {
                                out.push(t_ch);
                                t_esc = false;
                                continue;
                            }
                            if t_ch == '\\' {
                                t_esc = true;
                                continue;
                            }
                            if t_ch == close_q as char {
                                closed_at = Some(t_pos);
                                break;
                            }
                            out.push(t_ch);
                        }
                        if closed_at == Some(title_body.len() - 1) {
                            let dest = trimmed[..pos].trim_end();
                            let parsed_dest = if win_path {
                                dest.to_owned()
                            } else {
                                unescape_md_label(dest)
                            };
                            return (parsed_dest, Some(out));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let parsed_dest = if win_path {
        trimmed.to_owned()
    } else {
        unescape_md_label(trimmed)
    };
    (parsed_dest, None)
}

/// 从行内 Markdown 图片源码中提取未包裹 `<...>` 的 Windows 反斜杠路径（盘符/UNC/相对反斜杠路径），
/// 用于避免 `pulldown_cmark` 按 CommonMark §2.4 剥离 `\_`、`\.`、`\-`、`\\` 等反斜杠。
pub(super) fn raw_unangled_backslash_image_dest(source: &str) -> Option<String> {
    if !source.starts_with("![") || !source.ends_with(')') {
        return None;
    }
    let alt_end_rel = super::parse::link_label_end(&source[1..])?;
    let after_alt = source.get(1 + alt_end_rel + 1..source.len() - 1)?;
    let rest = after_alt.strip_prefix('(')?.trim();
    if rest.starts_with('<') || !is_windows_backslash_path(rest) {
        return None;
    }
    let (dest, _) = split_relaxed_dest_and_title(rest);
    is_windows_backslash_path(&dest).then_some(dest)
}

fn parse_markdown_image(raw: &str) -> Option<ImageParts> {
    let bytes = raw.as_bytes();
    if !raw.starts_with("![") || !raw.ends_with(')') {
        return None;
    }
    // 1. 解析 `[alt]`
    let mut i = 2usize;
    let mut depth = 1usize;
    let mut escaped = false;
    let mut alt_end = None;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        match b {
            b'\\' => escaped = true,
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    alt_end = Some(i);
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let alt_end = alt_end?;
    let alt = unescape_md_label(&raw[2..alt_end]);

    // 2. 解析 `(` 后的目标地址与可选 title
    let rest = raw.get(alt_end + 1..raw.len() - 1)?;
    let rest = rest.strip_prefix('(')?.trim();
    if rest.is_empty() {
        return Some(ImageParts {
            is_html: false,
            src: String::new(),
            alt,
            title: None,
            style: None,
            extra_attrs: Vec::new(),
        });
    }

    let (src, title) = if let Some(inner) = rest.strip_prefix('<') {
        let mut out = String::new();
        let mut closed = None;
        let mut chars = inner.char_indices().peekable();
        while let Some((pos, ch)) = chars.next() {
            if ch == '\\'
                && let Some(&(_, next)) = chars.peek()
                && next.is_ascii_punctuation()
            {
                out.push(next);
                chars.next();
                continue;
            }
            if ch == '>' {
                closed = Some(pos);
                break;
            }
            out.push(ch);
        }
        let close = closed?;
        let after_dest = inner[close + 1..].trim();
        let title = if after_dest.is_empty() {
            None
        } else {
            let close_ch = match after_dest.as_bytes()[0] {
                b'"' => '"',
                b'\'' => '\'',
                b'(' => ')',
                _ => return None,
            };
            let title_inner = &after_dest[1..];
            let mut t_out = String::new();
            let mut t_esc = false;
            let mut t_closed = None;
            for (pos, ch) in title_inner.char_indices() {
                if t_esc {
                    t_out.push(ch);
                    t_esc = false;
                    continue;
                }
                if ch == '\\' {
                    t_esc = true;
                    continue;
                }
                if ch == close_ch {
                    t_closed = Some(pos);
                    break;
                }
                t_out.push(ch);
            }
            let t_close = t_closed?;
            if !title_inner[t_close + 1..].trim().is_empty() {
                return None;
            }
            Some(t_out)
        };
        (out, title)
    } else {
        // 先校验括号平衡，随后按 Typora 规则允许未加尖括号的空格与配对括号。
        let win_path = is_windows_backslash_path(rest);
        let mut paren_depth = 0usize;
        let mut esc = false;
        for ch in rest.chars() {
            if esc {
                esc = false;
                continue;
            }
            match ch {
                '\\' if !win_path => esc = true,
                '(' => paren_depth += 1,
                ')' => {
                    if paren_depth == 0 {
                        return None;
                    }
                    paren_depth -= 1;
                }
                _ => {}
            }
        }
        if paren_depth != 0 {
            return None;
        }
        split_relaxed_dest_and_title(rest)
    };

    Some(ImageParts {
        is_html: false,
        src,
        alt,
        title,
        style: None,
        extra_attrs: Vec::new(),
    })
}

fn parse_html_image(raw: &str) -> Option<ImageParts> {
    if !raw.ends_with('>') {
        return None;
    }
    let after_tag = raw.get(4..raw.len() - 1)?;
    if !after_tag.is_empty()
        && !after_tag.starts_with(|c: char| c.is_ascii_whitespace() || c == '/')
    {
        return None;
    }
    let inner = after_tag.trim_end().strip_suffix('/').unwrap_or(after_tag).trim();
    let bytes = inner.as_bytes();
    let mut i = 0usize;
    let mut src = String::new();
    let mut alt = String::new();
    let mut title = None;
    let mut style = None;
    let mut extra_attrs = Vec::new();
    let mut has_src = false;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'/' | b'>')
        {
            i += 1;
        }
        if i == name_start {
            i += 1;
            continue;
        }
        let name = &inner[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let val = if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                Some(String::new())
            } else if matches!(bytes[i], b'"' | b'\'') {
                let quote = bytes[i];
                i += 1;
                let v_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let raw_val = &inner[v_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                Some(decode_html_entities(raw_val))
            } else {
                let v_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                Some(decode_html_entities(&inner[v_start..i]))
            }
        } else {
            None
        };

        if name.eq_ignore_ascii_case("src") {
            has_src = true;
            src = val.unwrap_or_default();
        } else if name.eq_ignore_ascii_case("alt") {
            alt = val.unwrap_or_default();
        } else if name.eq_ignore_ascii_case("title") {
            title = val.filter(|v| !v.is_empty());
        } else if name.eq_ignore_ascii_case("style") {
            style = val.filter(|v| !v.trim().is_empty());
        } else {
            extra_attrs.push((name.to_owned(), val));
        }
    }

    if !has_src && alt.is_empty() && extra_attrs.is_empty() {
        return None;
    }

    Some(ImageParts {
        is_html: true,
        src,
        alt,
        title,
        style,
        extra_attrs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_converts_markdown_to_html_and_restores_100() {
        let md = "![封面](./assets/cover.png)";
        let zoomed = apply_image_zoom(md, 50).unwrap();
        assert_eq!(
            zoomed,
            "<img src=\"./assets/cover.png\" alt=\"封面\" style=\"zoom:50%;\" />"
        );
        assert_eq!(parse_image_parts(&zoomed).unwrap().zoom_percent(), Some(50));

        // 已有 zoom 替换并保留其他 style 属性。
        let html = "<img src=\"a.png\" alt=\"pic\" style=\"border-radius: 4px; zoom: 67%;\" width=\"300\" />";
        let updated = apply_image_zoom(html, 150).unwrap();
        assert_eq!(
            updated,
            "<img src=\"a.png\" alt=\"pic\" style=\"border-radius: 4px; zoom:150%;\" width=\"300\" />"
        );

        // 100% 时移除 HTML 的 zoom，空 style 则整体移除 style 属性。
        let reset = apply_image_zoom(&zoomed, 100).unwrap();
        assert_eq!(reset, "<img src=\"./assets/cover.png\" alt=\"封面\" />");
        assert_eq!(parse_image_parts(&reset).unwrap().zoom_percent(), None);

        // Markdown 原图设 100% 保持原样。
        assert_eq!(apply_image_zoom(md, 100).unwrap(), md);
    }

    #[test]
    fn switch_syntax_roundtrips_with_spaces_and_titles() {
        let md = "![示例图](<./my folder/a (1).png> \"说明标题\")";
        let html = switch_image_syntax(md, true).unwrap();
        assert_eq!(
            html,
            "<img src=\"./my folder/a (1).png\" alt=\"示例图\" title=\"说明标题\" />"
        );
        let back = switch_image_syntax(&html, false).unwrap();
        assert_eq!(back, "![示例图](./my folder/a (1).png \"说明标题\")");
    }

    #[test]
    fn replace_src_preserves_syntax_and_attributes() {
        let md = "![alt](./old.png \"tip\")";
        assert_eq!(
            replace_image_src(md, "./new dir/pic.png").unwrap(),
            "![alt](./new dir/pic.png \"tip\")"
        );

        let html = "<img src=\"old.png\" alt=\"a&b\" style=\"zoom:80%;\" loading=\"lazy\" />";
        assert_eq!(
            replace_image_src(html, "./assets/new.png").unwrap(),
            "<img src=\"./assets/new.png\" alt=\"a&amp;b\" style=\"zoom:80%;\" loading=\"lazy\" />"
        );
    }

    #[test]
    fn parse_markdown_image_accepts_unangled_spaces_parens_and_title() {
        let parts = parse_image_parts("![缺失本地图片](./assets/不存在的 中文 (1).png)").unwrap();
        assert_eq!(parts.alt, "缺失本地图片");
        assert_eq!(parts.src, "./assets/不存在的 中文 (1).png");
        assert_eq!(parts.title, None);

        let with_title = parse_image_parts("![alt\\[1\\]](./a b/c (2).png \"说明\")").unwrap();
        assert_eq!(with_title.alt, "alt[1]");
        assert_eq!(with_title.src, "./a b/c (2).png");
        assert_eq!(with_title.title.as_deref(), Some("说明"));
    }

    #[test]
    fn zoom_syntax_clamps_extreme_percentages_and_rejects_invalid() {
        assert_eq!(parse_zoom_percent("zoom: 99999%;"), Some(IMAGE_ZOOM_MAX_PERCENT));
        assert_eq!(parse_zoom_percent("zoom: 1e35;"), Some(IMAGE_ZOOM_MAX_PERCENT));
        assert_eq!(parse_zoom_percent("zoom: 0.001%;"), Some(IMAGE_ZOOM_MIN_PERCENT));
        assert_eq!(parse_zoom_percent("zoom: -50%;"), None);
        assert_eq!(parse_zoom_percent("zoom: NaN;"), None);

        let clamped_hi = apply_image_zoom("![a](a.png)", 9999).unwrap();
        assert!(clamped_hi.contains("zoom:1000%;"), "{clamped_hi}");
        let clamped_lo = apply_image_zoom("![a](a.png)", 0).unwrap();
        assert!(clamped_lo.contains("zoom:1%;"), "{clamped_lo}");
    }

    #[test]
    fn windows_paths_roundtrip_with_minimal_angles() {
        for plain in [
            r"D:\Images\cat.png",
            r"D:\My Images\cat (1).png",
            r"D:\_assets\pic.png",
            r"\\server\share\_img\cat (1).png",
            "./note.assets/图 1 (a).png",
        ] {
            assert!(!markdown_dest_needs_angles(plain), "{plain}");
            assert_eq!(format_markdown_dest(plain), plain);
            let md = format!("![cat]({plain})");
            let parsed = crate::Markdown::parse(&md);
            assert_eq!(parsed.pictures.len(), 1, "{md}");
            assert_eq!(parsed.pictures[0].target, plain, "{md}");
            assert_eq!(parse_image_parts(&md).unwrap().src, plain, "{md}");
        }

        // 未配对括号或首尾空白/尖括号仍回退 <...> 并无损往返。
        let unbalanced = r"D:\My Images\cat (1.png";
        assert!(markdown_dest_needs_angles(unbalanced));
        let dest_unbalanced = format_markdown_dest(unbalanced);
        assert_eq!(dest_unbalanced, r"<D:\\My Images\\cat (1.png>");
        let md_unbalanced = format!("![cat]({dest_unbalanced})");
        assert_eq!(
            crate::Markdown::parse(&md_unbalanced).pictures[0].target,
            unbalanced
        );
        assert_eq!(parse_image_parts(&md_unbalanced).unwrap().src, unbalanced);

        assert!(markdown_dest_needs_angles(" a.png"));
        assert!(markdown_dest_needs_angles("a<b.png"));
        assert!(markdown_dest_needs_angles(r"assets\_img\a.png"));

        let replaced = replace_image_src("![alt](old.png)", r"D:\My Images\_assets\cat (1).png")
            .unwrap();
        assert_eq!(replaced, r"![alt](D:\My Images\_assets\cat (1).png)");

        let hand_typed = r"![cat](<D:\My Images\cat.png>)";
        assert_eq!(
            parse_image_parts(hand_typed).unwrap().src,
            crate::Markdown::parse(hand_typed).pictures[0].target
        );

        let escaped = "D:/Images/cat%201.png";
        assert!(!markdown_dest_needs_angles(escaped));
        assert_eq!(format_markdown_dest(escaped), escaped);
    }

    #[test]
    fn windows_relative_backslash_paths_preserve_backslashes() {
        for rel in [
            r".\_assets\a.png",
            r"..\_img\cat-1.png",
            r"assets\_v1\pic\.name.png",
            r".\my _assets\图 1 (a).png",
        ] {
            let md = format!("![rel]({rel})");
            let parsed = crate::Markdown::parse(&md);
            assert_eq!(parsed.pictures.len(), 1, "{md}");
            assert_eq!(parsed.pictures[0].target, rel, "{md}");
            assert_eq!(parse_image_parts(&md).unwrap().src, rel, "{md}");
        }
    }

    #[test]
    fn html_numeric_entities_decode_in_image_attrs() {
        let html = "<img src=\"https://example.com/a.png?x=1&#38;y=2&#x26;z=3&#x2F;end\" alt=\"a&#39;b&#x20;&#x4e2d;\" />";
        let parts = parse_image_parts(html).unwrap();
        assert_eq!(parts.src, "https://example.com/a.png?x=1&y=2&z=3/end");
        assert_eq!(parts.alt, "a'b 中");

        let parsed = crate::Markdown::parse(html);
        assert_eq!(parsed.pictures.len(), 1);
        assert_eq!(
            parsed.pictures[0].target,
            "https://example.com/a.png?x=1&y=2&z=3/end"
        );
        assert_eq!(parsed.pictures[0].alt, "a'b 中");
    }
}
