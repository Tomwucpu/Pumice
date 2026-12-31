//! 窗口外部 OLE 拖放与富文本剪贴板的媒体提取、路径分类与 Markdown 链接生成。

use std::path::{Path, PathBuf};

use anyhow::Result;
use gpui::http_client::Url;
use pumice_storage::{
    format_image_markdown_destination, is_supported_extension, parse_file_uri_path,
    relative_markdown_link,
};

use super::http::extension_from_magic;
use crate::ui::ole_drop::OleDropPayload;

const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "jfif", "webp", "gif", "bmp", "tiff", "tif", "ico", "svg", "avif",
];

/// 外部拖入路径的业务分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DroppedKind {
    Folder,
    Markdown,
    Image,
    OtherFile,
}

/// 从 `CF_HTML` 片段提取的单个媒体项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HtmlMediaItem {
    /// 独立图片 `<img>`。
    Image {
        src: String,
        alt: String,
        title: Option<String>,
    },
    /// 超链接包裹图片 `<a href="..."><img .../></a>` → `[![alt](src)](href)`。
    LinkedImage {
        src: String,
        alt: String,
        title: Option<String>,
        href: String,
    },
}

/// 网页图片或 `data:image/...` 条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedWebImage {
    pub src: String,
    pub alt: String,
    pub title: Option<String>,
    pub href: Option<String>,
    pub referer: Option<String>,
    pub fallback_bytes: Option<Vec<u8>>,
    pub fallback_name: Option<String>,
}

/// 需直接写入本地文件的二进制图片（虚拟文件、`blob:` 或内存位图）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedBinaryImage {
    pub bytes: Vec<u8>,
    pub file_name: Option<String>,
    pub extension: &'static str,
    pub alt: Option<String>,
    pub href: Option<String>,
}

/// 一次 Windows OLE 拖放载荷的最终业务归类结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedDropAction {
    LocalFiles(Vec<PathBuf>),
    WebImages(Vec<DroppedWebImage>),
    InlineBinaryImages(Vec<DroppedBinaryImage>),
    PlainTextOrLink(String),
    Empty,
}

/// 判断路径是否为常见图片扩展名。
pub fn is_image_extension(path: &Path) -> bool {
    image_extension_str(path).is_some()
}

pub fn image_extension_str(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("png"),
        "jpg" | "jpeg" | "jfif" => Some("jpg"),
        "webp" => Some("webp"),
        "gif" => Some("gif"),
        "bmp" => Some("bmp"),
        "tif" | "tiff" => Some("tif"),
        "ico" => Some("ico"),
        "svg" => Some("svg"),
        "avif" => Some("avif"),
        _ => None,
    }
}

/// 按路径类型与扩展名分类外部拖入项目。
pub fn classify_dropped_path(path: &Path) -> DroppedKind {
    if path.is_dir() {
        DroppedKind::Folder
    } else if is_supported_extension(path) {
        DroppedKind::Markdown
    } else if is_image_extension(path) {
        DroppedKind::Image
    } else {
        DroppedKind::OtherFile
    }
}

/// 转义 Markdown 链接标签中的方括号与反斜杠。
fn escape_link_label(label: &str) -> String {
    label
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]")
}

/// 将图片（或超链接包裹图片）格式化为标准 Markdown：`![alt](src)` 或 `[![alt](src)](href)`。
pub fn format_markdown_image_snippet(
    src: &str,
    alt: &str,
    title: Option<&str>,
    href: Option<&str>,
) -> String {
    let escaped_alt = escape_link_label(alt);
    let dest = format_image_markdown_destination(src);
    let img = match title.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => {
            let escaped_title = t.replace('\\', "\\\\").replace('"', "\\\"");
            format!("![{escaped_alt}]({dest} \"{escaped_title}\")")
        }
        None => format!("![{escaped_alt}]({dest})"),
    };
    match href.map(str::trim).filter(|h| !h.is_empty()) {
        Some(h) => {
            let href_dest = format_image_markdown_destination(h);
            format!("[{img}]({href_dest})")
        }
        None => img,
    }
}

/// 为拖入的本地文件或目录生成 Markdown 链接（同盘已保存文档优先相对路径，否则回退 `file://` URL）。
pub fn format_markdown_link(document: Option<&Path>, target: &Path) -> Result<String> {
    let raw_label = target
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("链接");
    let label = escape_link_label(raw_label);
    let destination = relative_markdown_link(document, target)?;
    Ok(format!("[{label}]({destination})"))
}

/// 判断在 Live 模式下往 `doc[offset]` 插入图片前是否需要补一个空格（对齐 Typora `startOffset > 0` 且避免双空格）。
pub fn needs_leading_space_before_image(doc: &str, offset: usize) -> bool {
    let clamped = offset.min(doc.len());
    if clamped == 0 || !doc.is_char_boundary(clamped) {
        return false;
    }
    let before = &doc[..clamped];
    let Some(prev_ch) = before.chars().next_back() else {
        return false;
    };
    prev_ch != '\n' && prev_ch != '\r' && !prev_ch.is_ascii_whitespace()
}

/// 按 Typora 1.14.18 规则拼接外部拖入的片段：多项间以空行 `\n\n` 分隔（独立成段），首项按需补前置空格。
pub fn join_dropped_snippets(snippets: &[String], leading_space: bool) -> String {
    if snippets.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    if leading_space {
        out.push(' ');
    }
    out.push_str(&snippets.join("\n\n"));
    out
}

fn starts_with_ignore_ascii_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn decode_html_entities(value: &str) -> String {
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
            let ch = match entity {
                "amp" => Some('&'),
                "quot" => Some('"'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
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
            if let Some(decoded) = ch {
                out.push(decoded);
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

/// 对齐 Typora `getAbsoluteURL`：基于 `SourceURL` 将相对地址（`/a.png`、`//cdn/a.png`、`img/a.png`）转为绝对 URL。
pub fn resolve_absolute_url(raw: &str, source_url: Option<&str>) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if starts_with_ignore_ascii_case(trimmed, "http://")
        || starts_with_ignore_ascii_case(trimmed, "https://")
        || starts_with_ignore_ascii_case(trimmed, "data:")
        || starts_with_ignore_ascii_case(trimmed, "blob:")
        || starts_with_ignore_ascii_case(trimmed, "file:")
        || starts_with_ignore_ascii_case(trimmed, "wkfile:")
    {
        return trimmed.to_owned();
    }
    if trimmed.starts_with("//") {
        let scheme = source_url
            .and_then(|s| Url::parse(s).ok())
            .map(|u| u.scheme().to_owned())
            .filter(|s| s == "http" || s == "https")
            .unwrap_or_else(|| "https".to_owned());
        return format!("{scheme}:{trimmed}");
    }
    if let Some(base) = source_url.and_then(|s| Url::parse(s).ok())
        && let Ok(joined) = base.join(trimmed)
    {
        return joined.into();
    }
    trimmed.to_owned()
}

fn parse_html_tag_attrs(attr_str: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let bytes = attr_str.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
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
        let name = attr_str[name_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let val = if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                String::new()
            } else if matches!(bytes[i], b'"' | b'\'') {
                let quote = bytes[i];
                i += 1;
                let v_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let raw_val = &attr_str[v_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                decode_html_entities(raw_val)
            } else {
                let v_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                decode_html_entities(&attr_str[v_start..i])
            }
        } else {
            String::new()
        };
        attrs.push((name, val));
    }
    attrs
}

fn find_tag_end(html: &str, start: usize) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// 从 `CF_HTML` 片段提取全部图片（含 `<a href="..."><img .../></a>` 与独立 `<img .../>`），
/// 并按 `source_url` 归一化相对 URL；当 `src` 为空或 SVG 占位时自动回退 `data-src` / `data-original`。
pub fn extract_html_media(fragment: &str, source_url: Option<&str>) -> Vec<HtmlMediaItem> {
    let mut items = Vec::new();
    let mut link_stack: Vec<Option<String>> = Vec::new();
    let bytes = fragment.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let Some(rel_lt) = fragment[i..].find('<') else {
            break;
        };
        i += rel_lt;
        if fragment[i..].starts_with("<!--") {
            if let Some(end_comment) = fragment[i + 4..].find("-->") {
                i += 4 + end_comment + 3;
                continue;
            }
            break;
        }
        let Some(gt) = find_tag_end(fragment, i + 1) else {
            break;
        };
        let tag_body = fragment[i + 1..gt].trim();
        i = gt + 1;

        if tag_body.is_empty() || tag_body.starts_with('!') || tag_body.starts_with('?') {
            continue;
        }
        if let Some(closing) = tag_body.strip_prefix('/') {
            let name = closing
                .split(|c: char| c.is_ascii_whitespace() || c == '/')
                .next()
                .unwrap_or("");
            if name.eq_ignore_ascii_case("a") {
                link_stack.pop();
            }
            continue;
        }

        let name_end = tag_body
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(tag_body.len());
        let tag_name = &tag_body[..name_end];
        let attrs_raw = &tag_body[name_end..];
        let self_closing = tag_body.trim_end().ends_with('/');

        if tag_name.eq_ignore_ascii_case("a") {
            let attrs = parse_html_tag_attrs(attrs_raw);
            let href = attrs
                .iter()
                .find(|(k, _)| k == "href")
                .map(|(_, v)| resolve_absolute_url(v, source_url))
                .filter(|v| {
                    !v.is_empty()
                        && !starts_with_ignore_ascii_case(v, "javascript:")
                        && v != "#"
                });
            if !self_closing {
                link_stack.push(href);
            }
        } else if tag_name.eq_ignore_ascii_case("img") {
            let attrs = parse_html_tag_attrs(attrs_raw);
            let attr = |key: &str| {
                attrs
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.trim())
                    .filter(|v| !v.is_empty())
            };
            let raw_src = attr("src");
            let lazy_src = attr("data-src").or_else(|| attr("data-original"));
            let chosen = match raw_src {
                Some(s)
                    if !(starts_with_ignore_ascii_case(s, "data:image/svg+xml")
                        && lazy_src.is_some()) =>
                {
                    Some(s)
                }
                _ => lazy_src.or(raw_src),
            };
            let Some(chosen) = chosen else {
                continue;
            };
            let src = resolve_absolute_url(chosen, source_url);
            if src.is_empty() {
                continue;
            }
            let alt = attr("alt").unwrap_or("").to_owned();
            let title = attr("title").map(str::to_owned);
            let active_href = link_stack.iter().rev().flatten().next().cloned();
            match active_href {
                Some(href) => items.push(HtmlMediaItem::LinkedImage {
                    src,
                    alt,
                    title,
                    href,
                }),
                None => items.push(HtmlMediaItem::Image { src, alt, title }),
            }
        }
    }

    items
}

fn is_remote_image_url(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.contains(['\n', '\r'])
        || !(starts_with_ignore_ascii_case(trimmed, "http://")
            || starts_with_ignore_ascii_case(trimmed, "https://"))
    {
        return false;
    }
    let Ok(url) = Url::parse(trimmed) else {
        return false;
    };
    let Some(last) = url.path().rsplit('/').next() else {
        return false;
    };
    let Some((_, ext)) = last.rsplit_once('.') else {
        return false;
    };
    IMAGE_EXTENSIONS
        .iter()
        .any(|item| ext.eq_ignore_ascii_case(item))
}

fn is_windows_local_image_path_str(text: &str) -> Option<PathBuf> {
    let trimmed = text.trim();
    if trimmed.contains(['\n', '\r']) {
        return None;
    }
    if starts_with_ignore_ascii_case(trimmed, "file:")
        || starts_with_ignore_ascii_case(trimmed, "wkfile:")
    {
        let p = parse_file_uri_path(trimmed)?;
        return is_image_extension(&p).then_some(p);
    }
    let bytes = trimmed.as_bytes();
    let is_abs = (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/'))
        || trimmed.starts_with(r"\\");
    if is_abs {
        let p = PathBuf::from(trimmed);
        if is_image_extension(&p) && p.is_file() {
            return Some(p);
        }
    }
    None
}

/// 严格按 5 级优先级归类 Windows OLE 拖放载荷：
/// 1. `CF_HDROP` 本地文件；
/// 2. `CF_HTML` 媒体项（`file://` → 本地、`blob:` → 绑定虚拟文件/位图落盘、`data:image/...` → 原样保留、`http(s)://` → 网页图片含可选 `FileContents` 兜底）；
/// 3. 图片类型 `virtual_files`；
/// 4. 内存图片 `image_bytes`；
/// 5. `url` / `text`（图片 URL → 网页图，本地图片路径 → 本地文件，其余 → 纯文本/链接）。
pub fn classify_ole_drop_payload(payload: OleDropPayload) -> ResolvedDropAction {
    if !payload.files.is_empty() {
        return ResolvedDropAction::LocalFiles(payload.files);
    }

    let mut remaining_vfiles = payload.virtual_files;
    let mut remaining_img_bytes = payload.image_bytes;

    if let Some(ref html) = payload.html {
        let media = extract_html_media(&html.fragment, html.source_url.as_deref());
        if !media.is_empty() {
            let mut local_files = Vec::new();
            let mut web_images = Vec::new();
            let mut binary_images = Vec::new();

            for item in media {
                let (src, alt, title, href) = match item {
                    HtmlMediaItem::Image { src, alt, title } => (src, alt, title, None),
                    HtmlMediaItem::LinkedImage {
                        src,
                        alt,
                        title,
                        href,
                    } => (src, alt, title, Some(href)),
                };

                if starts_with_ignore_ascii_case(&src, "file:")
                    || starts_with_ignore_ascii_case(&src, "wkfile:")
                {
                    if let Some(path) = parse_file_uri_path(&src) {
                        local_files.push(path);
                    }
                    continue;
                }

                if starts_with_ignore_ascii_case(&src, "blob:") {
                    if !remaining_vfiles.is_empty() {
                        let vf = remaining_vfiles.remove(0);
                        let ext = extension_from_magic(&vf.bytes)
                            .or_else(|| image_extension_str(Path::new(&vf.name)))
                            .unwrap_or("png");
                        binary_images.push(DroppedBinaryImage {
                            bytes: vf.bytes,
                            file_name: Some(vf.name),
                            extension: ext,
                            alt: (!alt.is_empty()).then_some(alt),
                            href,
                        });
                    } else if let Some(img) = remaining_img_bytes.take() {
                        binary_images.push(DroppedBinaryImage {
                            bytes: img.bytes,
                            file_name: None,
                            extension: img.extension,
                            alt: (!alt.is_empty()).then_some(alt),
                            href,
                        });
                    }
                    continue;
                }

                if starts_with_ignore_ascii_case(&src, "data:") {
                    web_images.push(DroppedWebImage {
                        src,
                        alt,
                        title,
                        href,
                        referer: None,
                        fallback_bytes: None,
                        fallback_name: None,
                    });
                    continue;
                }

                if starts_with_ignore_ascii_case(&src, "http://")
                    || starts_with_ignore_ascii_case(&src, "https://")
                {
                    let (fallback_bytes, fallback_name) = if !remaining_vfiles.is_empty() {
                        let vf = remaining_vfiles.remove(0);
                        (Some(vf.bytes), Some(vf.name))
                    } else if let Some(img) = remaining_img_bytes.take() {
                        (Some(img.bytes), None)
                    } else {
                        (None, None)
                    };
                    web_images.push(DroppedWebImage {
                        src,
                        alt,
                        title,
                        href,
                        referer: html.source_url.clone(),
                        fallback_bytes,
                        fallback_name,
                    });
                }
            }

            if !local_files.is_empty() {
                return ResolvedDropAction::LocalFiles(local_files);
            }
            if !web_images.is_empty() {
                return ResolvedDropAction::WebImages(web_images);
            }
            if !binary_images.is_empty() {
                return ResolvedDropAction::InlineBinaryImages(binary_images);
            }
        }
    }

    // 3. 图片类型虚拟文件（Windows 照片 / Outlook / 7-Zip 等）
    let mut vfile_images = Vec::new();
    for vf in remaining_vfiles {
        if let Some(ext) =
            extension_from_magic(&vf.bytes).or_else(|| image_extension_str(Path::new(&vf.name)))
        {
            vfile_images.push(DroppedBinaryImage {
                bytes: vf.bytes,
                file_name: Some(vf.name),
                extension: ext,
                alt: None,
                href: None,
            });
        }
    }
    if !vfile_images.is_empty() {
        return ResolvedDropAction::InlineBinaryImages(vfile_images);
    }

    // 4. 内存位图（画图 / Photoshop / Snipaste 等）
    if let Some(img) = remaining_img_bytes {
        return ResolvedDropAction::InlineBinaryImages(vec![DroppedBinaryImage {
            bytes: img.bytes,
            file_name: None,
            extension: img.extension,
            alt: None,
            href: None,
        }]);
    }

    // 5. UniformResourceLocatorW / CF_UNICODETEXT
    if let Some(candidate) = payload.url.or(payload.text) {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return ResolvedDropAction::Empty;
        }
        if is_remote_image_url(trimmed) {
            return ResolvedDropAction::WebImages(vec![DroppedWebImage {
                src: trimmed.to_owned(),
                alt: String::new(),
                title: None,
                href: None,
                referer: None,
                fallback_bytes: None,
                fallback_name: None,
            }]);
        }
        if let Some(local_img) = is_windows_local_image_path_str(trimmed) {
            return ResolvedDropAction::LocalFiles(vec![local_img]);
        }
        return ResolvedDropAction::PlainTextOrLink(candidate);
    }

    ResolvedDropAction::Empty
}

#[cfg(test)]
mod tests {
    use std::{env, fs, path::PathBuf};

    use super::*;
    use crate::ui::{
        clipboard::CfHtmlData,
        ole_drop::{DroppedImageBytes, VirtualFile},
    };

    fn test_temp_dir(tag: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("pumice-drop-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn classifies_folder_markdown_image_and_other_paths() {
        let base = test_temp_dir("classify");
        let dir = base.join("notes");
        fs::create_dir(&dir).unwrap();
        let md = base.join("readme.md");
        let txt = base.join("plain.text");
        let img = base.join("photo.WEBP");
        let pdf = base.join("manual.pdf");

        assert_eq!(classify_dropped_path(&dir), DroppedKind::Folder);
        assert_eq!(classify_dropped_path(&md), DroppedKind::Markdown);
        assert_eq!(classify_dropped_path(&txt), DroppedKind::Markdown);
        assert_eq!(classify_dropped_path(&img), DroppedKind::Image);
        assert_eq!(classify_dropped_path(&pdf), DroppedKind::OtherFile);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn format_markdown_link_prefers_relative_path_and_escapes_special_chars() {
        let base = test_temp_dir("links");
        let doc = base.join("docs").join("index.md");
        let sibling = base.join("docs").join("sub").join("图 [1] (a).pdf");
        let parent_file = base.join("top.md");

        let link = format_markdown_link(Some(&doc), &sibling).unwrap();
        assert_eq!(
            link,
            "[图 \\[1\\] (a).pdf](./sub/%E5%9B%BE%20%5B1%5D%20%28a%29.pdf)"
        );

        let up_link = format_markdown_link(Some(&doc), &parent_file).unwrap();
        assert_eq!(up_link, "[top.md](../top.md)");

        let unsaved_link = format_markdown_link(None, &parent_file).unwrap();
        assert!(unsaved_link.starts_with("[top.md](file:///"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn extracts_linked_images_lazy_src_and_resolves_relative_urls() {
        let html = r#"
            <a href="/post/42"><span><img src="/static/hero.png?a=1&#38;b=2" alt="封面" title="大图" /></span></a>
            <img src="data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=" data-src="//cdn.example.com/lazy.webp" alt="懒加载" />
        "#;
        let items = extract_html_media(html, Some("https://blog.example.com/articles/1"));
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0],
            HtmlMediaItem::LinkedImage {
                src: "https://blog.example.com/static/hero.png?a=1&b=2".into(),
                alt: "封面".into(),
                title: Some("大图".into()),
                href: "https://blog.example.com/post/42".into(),
            }
        );
        assert_eq!(
            items[1],
            HtmlMediaItem::Image {
                src: "https://cdn.example.com/lazy.webp".into(),
                alt: "懒加载".into(),
                title: None,
            }
        );

        assert_eq!(
            format_markdown_image_snippet(
                "https://blog.example.com/static/hero.png",
                "封面[1]",
                None,
                Some("https://blog.example.com/post/42")
            ),
            "[![封面\\[1\\]](https://blog.example.com/static/hero.png)](https://blog.example.com/post/42)"
        );
    }

    #[test]
    fn classifies_ole_drop_payloads_across_browser_blob_data_virtual_and_dib() {
        // 1. 浏览器 <a><img></a> + FileContents 兜底
        let web_payload = OleDropPayload {
            html: Some(CfHtmlData {
                fragment: r#"<a href="https://site.test/p"><img src="/a.jpg" alt="图"></a>"#.into(),
                full_html: String::new(),
                source_url: Some("https://site.test/gallery".into()),
            }),
            virtual_files: vec![VirtualFile {
                name: "a.jpg".into(),
                bytes: vec![0xFF, 0xD8, 0xFF, 0xE0],
            }],
            ..Default::default()
        };
        match classify_ole_drop_payload(web_payload) {
            ResolvedDropAction::WebImages(items) => {
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].src, "https://site.test/a.jpg");
                assert_eq!(items[0].href.as_deref(), Some("https://site.test/p"));
                assert_eq!(
                    items[0].referer.as_deref(),
                    Some("https://site.test/gallery")
                );
                assert_eq!(items[0].fallback_bytes.as_deref(), Some(&[0xFF, 0xD8, 0xFF, 0xE0][..]));
            }
            other => panic!("期望 WebImages，实际：{other:?}"),
        }

        // 2. blob: 绑定虚拟文件转为本地落盘二进制图片
        let blob_payload = OleDropPayload {
            html: Some(CfHtmlData {
                fragment: r#"<img src="blob:https://ai.test/1234" alt="生成图">"#.into(),
                full_html: String::new(),
                source_url: Some("https://ai.test/".into()),
            }),
            virtual_files: vec![VirtualFile {
                name: "gen.png".into(),
                bytes: vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A],
            }],
            ..Default::default()
        };
        match classify_ole_drop_payload(blob_payload) {
            ResolvedDropAction::InlineBinaryImages(items) => {
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].extension, "png");
                assert_eq!(items[0].alt.as_deref(), Some("生成图"));
            }
            other => panic!("期望 InlineBinaryImages，实际：{other:?}"),
        }

        // 3. data:image/... 原样保留走 WebImages（不自动下载）
        let data_payload = OleDropPayload {
            html: Some(CfHtmlData {
                fragment: r#"<img src="data:image/png;base64,SGVsbG8=" alt="内嵌">"#.into(),
                full_html: String::new(),
                source_url: None,
            }),
            ..Default::default()
        };
        match classify_ole_drop_payload(data_payload) {
            ResolvedDropAction::WebImages(items) => {
                assert_eq!(items[0].src, "data:image/png;base64,SGVsbG8=");
            }
            other => panic!("期望 WebImages 保留 data URI，实际：{other:?}"),
        }

        // 4. 仅内存位图（如画图/PS/GIF）
        let dib_payload = OleDropPayload {
            image_bytes: Some(DroppedImageBytes {
                bytes: b"GIF89a".to_vec(),
                extension: "gif",
            }),
            ..Default::default()
        };
        match classify_ole_drop_payload(dib_payload) {
            ResolvedDropAction::InlineBinaryImages(items) => {
                assert_eq!(items[0].extension, "gif");
            }
            other => panic!("期望 InlineBinaryImages，实际：{other:?}"),
        }
    }

    #[test]
    fn recognizes_jfif_and_formats_dropped_snippets_like_typora() {
        assert_eq!(
            classify_dropped_path(Path::new("shot.JFIF")),
            DroppedKind::Image
        );
        assert!(!needs_leading_space_before_image("hello", 0));
        assert!(!needs_leading_space_before_image("line1\n", 6));
        assert!(!needs_leading_space_before_image("word ", 5));
        assert!(needs_leading_space_before_image("word", 4));
        assert!(needs_leading_space_before_image("a\nb", 3));

        let items = vec!["![a](a.png)".to_owned(), "![b](b.png)".to_owned()];
        assert_eq!(join_dropped_snippets(&items, false), "![a](a.png)\n\n![b](b.png)");
        assert_eq!(join_dropped_snippets(&items, true), " ![a](a.png)\n\n![b](b.png)");
    }
}
