//! 图片路径解析（对标 Typora 1.14.18 `getRealSrc`）、地址格式化（对标 `resolveImagePath`）
//! 与图片落盘/复制/移动管线。

use std::{
    env, fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail};
use pumice_core::markdown::{
    front_matter_bounds,
    image_syntax::{format_markdown_dest, markdown_dest_needs_angles},
};
use serde::Deserialize;
use url::Url;

use crate::{
    image_size::MAX_DATA_URI_RAW_BYTES,
    settings::{
        DEFAULT_ASSETS_DIRECTORY, DEFAULT_IMAGE_DIRECTORY as DEFAULT_DIRECTORY, ImageMode,
        ImageSettings,
    },
};

#[derive(Deserialize)]
struct TyporaCopyConfig {
    #[serde(rename = "typora-copy-images-to")]
    directory: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct TyporaRootConfig {
    #[serde(rename = "typora-root-url")]
    root_url: Option<serde_json::Value>,
}

/// 已解析的图片落盘目标目录及其当前是否存在。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedImageTarget {
    pub dir: PathBuf,
    pub exists: bool,
}

impl ImageSettings {
    pub fn directory_for(
        &self,
        source: &str,
        from_clipboard: bool,
    ) -> (Option<String>, Option<String>) {
        if !from_clipboard && !self.apply_to_local {
            return (None, None);
        }
        self.resolve_directory(source, from_clipboard)
    }

    /// 判定网络位置图片（如粘贴/拖入含 `http(s)://` 图片链接）应落盘的目标目录。
    pub fn directory_for_web(&self, source: &str) -> (Option<String>, Option<String>) {
        if !self.apply_to_web {
            return (None, None);
        }
        self.resolve_directory(source, false)
    }

    /// 解析插入/复制图片的目标目录：
    /// - 已保存文档：按 YAML `typora-copy-images-to` 或全局设置解析相对/绝对目录；
    /// - 未保存文档：仅当配置为不含 `${filename}` 的固定绝对目录时返回 `Some`（对齐 Typora）。
    pub fn resolve_insert_target_dir(
        &self,
        source: &str,
        doc_path: Option<&Path>,
        from_clipboard: bool,
    ) -> (Option<ResolvedImageTarget>, Option<String>) {
        let (template_opt, warning) = self.directory_for(source, from_clipboard);
        resolve_template_target(template_opt, doc_path, warning)
    }

    /// 解析粘贴/拖入网络图片时的落盘目标目录（受 `apply_to_web` 控制，支持未保存文档的固定绝对目录）。
    pub fn resolve_web_insert_target_dir(
        &self,
        source: &str,
        doc_path: Option<&Path>,
    ) -> (Option<ResolvedImageTarget>, Option<String>) {
        let (template_opt, warning) = self.directory_for_web(source);
        resolve_template_target(template_opt, doc_path, warning)
    }

    fn resolve_directory(
        &self,
        source: &str,
        from_clipboard: bool,
    ) -> (Option<String>, Option<String>) {
        if self.allow_typora {
            match typora_directory(source) {
                Ok(Some(path)) => return (Some(path), None),
                Ok(None) => {}
                Err(err) => return (self.global_directory(from_clipboard), Some(err.to_string())),
            }
        }
        (self.global_directory(from_clipboard), None)
    }

    fn global_directory(&self, from_clipboard: bool) -> Option<String> {
        match self.mode {
            ImageMode::SameDirectory => Some(".".into()),
            ImageMode::AssetsFolder => Some(DEFAULT_ASSETS_DIRECTORY.into()),
            ImageMode::Custom => Some(self.directory.clone()),
            ImageMode::Reference if !from_clipboard => None,
            _ => Some(DEFAULT_DIRECTORY.into()),
        }
    }
}

/// 提取文档开头的 YAML Front Matter 正文（不含起止 `---` 行）。
pub fn extract_front_matter_yaml(source: &str) -> Option<&str> {
    let (start, end) = front_matter_bounds(source)?;
    Some(&source[start..end])
}

/// 宽松行匹配提取 YAML 标量字段（对标 Typora `/^\s*<key>\s*:\s*(.*)$/im`），
/// 用于兼容含未转义 Windows 反斜杠（如 `E:\site\public` 或 `"E:\site\public"`）的 YAML。
fn extract_yaml_line_scalar(yaml: &str, key: &str) -> Option<String> {
    for line in yaml.lines() {
        let trimmed = line.trim_start();
        if trimmed.len() <= key.len()
            || !trimmed[..key.len()].eq_ignore_ascii_case(key)
        {
            continue;
        }
        let after_key = trimmed[key.len()..].trim_start();
        let Some(after_colon) = after_key.strip_prefix(':') else {
            continue;
        };
        let raw = after_colon.trim();
        if raw.is_empty() {
            return Some(String::new());
        }
        let unquoted = if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
            raw[1..raw.len() - 1].to_owned()
        } else if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
            raw[1..raw.len() - 1].replace("''", "'")
        } else {
            raw.to_owned()
        };
        return Some(unquoted);
    }
    None
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        env::var_os("USERPROFILE")
            .or_else(|| env::var_os("HOME"))
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        env::var_os("HOME").map(PathBuf::from)
    }
}

fn expand_tilde_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return home_dir();
    }
    let rest = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix(r"~\"))?;
    let home = home_dir()?;
    Some(home.join(to_os_path(rest)))
}

fn resolve_template_target(
    template_opt: Option<String>,
    doc_path: Option<&Path>,
    warning: Option<String>,
) -> (Option<ResolvedImageTarget>, Option<String>) {
    let Some(template) = template_opt else {
        return (None, warning);
    };
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return (None, warning);
    }
    let dir = match doc_path {
        Some(doc) => match destination(doc, trimmed) {
            Ok(dir) => dir,
            Err(err) => return (None, Some(err.to_string())),
        },
        None => {
            if trimmed.contains(concat!("$", "{filename}")) {
                return (None, warning);
            }
            if let Some(home_path) = expand_tilde_path(trimmed) {
                clean_path(&home_path)
            } else {
                let p = to_os_path(trimmed);
                if !p.is_absolute() {
                    return (None, warning);
                }
                clean_path(&p)
            }
        }
    };
    let exists = dir.is_dir();
    (Some(ResolvedImageTarget { dir, exists }), warning)
}

fn validate_typora_copy_dir(path: String) -> Result<String> {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("upload")
        || trimmed.eq_ignore_ascii_case("ipic")
        || trimmed.contains('\0')
        || starts_with_ignore_ascii_case(trimmed, "http://")
        || starts_with_ignore_ascii_case(trimmed, "https://")
    {
        bail!("Typora 图片目录必须是本地相对路径或绝对路径");
    }
    if expand_tilde_path(trimmed).is_none() {
        let os_path = to_os_path(trimmed);
        if os_path.has_root() && !os_path.is_absolute() {
            bail!("Typora 图片目录必须是本地相对路径或绝对路径");
        }
    }
    Ok(trimmed.to_owned())
}

fn typora_directory(source: &str) -> Result<Option<String>> {
    let Some(yaml) = extract_front_matter_yaml(source) else {
        return Ok(None);
    };
    if !yaml.to_ascii_lowercase().contains("typora-copy-images-to") {
        return Ok(None);
    }
    match serde_saphyr::from_str::<TyporaCopyConfig>(yaml) {
        Ok(config) => match config.directory {
            None => Ok(None),
            Some(serde_json::Value::String(path)) => Ok(Some(validate_typora_copy_dir(path)?)),
            Some(_) => bail!("Typora 图片目录必须是字符串"),
        },
        Err(err) => {
            if let Some(raw) = extract_yaml_line_scalar(yaml, "typora-copy-images-to") {
                Ok(Some(validate_typora_copy_dir(raw)?))
            } else {
                Err(err).context("Typora 图片目录所在的 YAML 无效")
            }
        }
    }
}

/// 解析文档 Front Matter 中的 `typora-root-url` 为规范化本地根目录。
///
/// 优先使用 YAML 解析，失败时回退至 Typora 同款行匹配（兼容未加引号或含 Windows 反斜杠的路径）；
/// 支持 `file://` / `wkfile://`、`~/` 主目录展开、相对文档目录与绝对路径。
pub fn typora_root_dir(document: Option<&Path>, yaml: Option<&str>) -> Option<PathBuf> {
    let yaml = yaml?;
    if !yaml.to_ascii_lowercase().contains("typora-root-url") {
        return None;
    }
    let root_raw = match serde_saphyr::from_str::<TyporaRootConfig>(yaml) {
        Ok(config) => match config.root_url {
            Some(serde_json::Value::String(s)) => s,
            _ => return None,
        },
        Err(_) => extract_yaml_line_scalar(yaml, "typora-root-url")?,
    };
    let root_trimmed = root_raw.trim();
    if root_trimmed.is_empty()
        || starts_with_ignore_ascii_case(root_trimmed, "http://")
        || starts_with_ignore_ascii_case(root_trimmed, "https://")
    {
        return None;
    }
    if starts_with_ignore_ascii_case(root_trimmed, "file:")
        || starts_with_ignore_ascii_case(root_trimmed, "wkfile:")
    {
        return parse_file_uri_path(root_trimmed);
    }
    let decoded = decode_from_escaped_path(root_trimmed);
    if let Some(home_path) = expand_tilde_path(&decoded) {
        return Some(clean_path(&home_path));
    }
    let root_os = to_os_path(&decoded);
    if root_os.is_absolute() {
        Some(clean_path(&root_os))
    } else {
        let doc_dir = document.and_then(Path::parent)?;
        Some(clean_path(&doc_dir.join(root_os)))
    }
}

fn destination(document: &Path, template: &str) -> Result<PathBuf> {
    let stem = document
        .file_stem()
        .and_then(|stem| stem.to_str())
        .context("文档名无法用于生成图片目录")?;
    let expanded = template.trim().replace(concat!("$", "{filename}"), stem);
    if expanded.is_empty() {
        bail!("请输入本地绝对目录或相对目录");
    }
    if let Some(home_path) = expand_tilde_path(&expanded) {
        return Ok(clean_path(&home_path));
    }
    let path = to_os_path(&expanded);
    if path.has_root() && !path.is_absolute() {
        bail!("请输入本地绝对目录或相对目录");
    }
    if path.is_absolute() {
        return Ok(clean_path(&path));
    }
    let parent = document.parent().context("文档缺少父目录")?;
    Ok(clean_path(&parent.join(path)))
}

pub fn original_reference(path: &Path) -> Result<String> {
    let url =
        Url::from_file_path(path).map_err(|()| anyhow!("无法表示图片路径 {}", path.display()))?;
    Ok(url.into())
}

/// 生成指向本地文件或目录的 Markdown 链接目标：同盘且文档已保存时优先输出规范化相对路径，否则回退 `file://` URL。
pub fn relative_markdown_link(document: Option<&Path>, target: &Path) -> Result<String> {
    let Some(doc) = document else {
        return original_reference(target);
    };
    let Some(doc_dir) = doc.parent() else {
        return original_reference(target);
    };
    let Some(segments) = relative_segments_from_dir(doc_dir, target) else {
        return original_reference(target);
    };
    let joined = segments.join("/");
    let escaped = escape_image_url(&joined);
    if escaped.starts_with("../") || escaped == ".." {
        Ok(escaped)
    } else {
        Ok(format!("./{escaped}"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedPicture {
    Local(PathBuf),
    Remote(String),
    DataUri { mime: String, bytes: Vec<u8> },
}

fn is_windows_drive_path(target: &str) -> bool {
    let bytes = target.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

fn is_unc_path(target: &str) -> bool {
    target.starts_with(r"\\")
}

#[cfg(windows)]
fn windows_unc_share(path: &Path) -> Option<(&std::ffi::OsStr, &std::ffi::OsStr)> {
    use std::path::Prefix;

    match path.components().next()? {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                Some((server, share))
            }
            _ => None,
        },
        _ => None,
    }
}

fn starts_with_ignore_ascii_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 对齐 Typora `decodeFromEscapedPath`：解码 `%20`/`%23`/`%40`/UTF-8 等转义字节，
/// 同时保护 `%2F`（`/`）与 `%5C`（`\`）不被展开为路径分隔符。
fn decode_from_escaped_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            let val = (hi << 4) | lo;
            if val == b'/' || val == b'\\' {
                out.extend_from_slice(&bytes[i..i + 3]);
            } else {
                out.push(val);
            }
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 按字节上限执行百分号解码，防止超长非 Base64 `data:` URI 在分配前耗尽内存。
fn percent_decode_bytes_bounded(input: &str, max_bytes: usize) -> Option<Vec<u8>> {
    // 即使全部由 `%XX` 构成，解码后也至少有 `input.len() / 3` 字节；超限时零分配快速熔断。
    if input.len() / 3 > max_bytes {
        return None;
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len().min(max_bytes));
    let mut i = 0;
    while i < bytes.len() {
        if out.len() >= max_bytes {
            return None;
        }
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    Some(out)
}

fn decode_base64(input: &str, max_bytes: usize) -> Option<Vec<u8>> {
    // Base64 编码后 4 字符产出 3 字节；先统计非空白有效长度，在分配 Vec 前完成硬上限熔断。
    let max_base64_non_ws = (max_bytes / 3).saturating_mul(4).saturating_add(4);
    let mut non_ws = 0usize;
    let mut tail_pad = 0usize;
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        non_ws += 1;
        if non_ws > max_base64_non_ws {
            return None;
        }
        if b == b'=' {
            tail_pad += 1;
        } else {
            tail_pad = 0;
        }
    }
    if !non_ws.is_multiple_of(4) || tail_pad > 2 {
        return None;
    }
    let decoded_len = (non_ws / 4) * 3 - tail_pad;
    if decoded_len > max_bytes {
        return None;
    }

    let mut out = Vec::with_capacity(decoded_len);
    let mut buf = [0u8; 4];
    let mut len = 0usize;
    let mut pad = 0usize;
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            buf[len] = 0;
            len += 1;
            pad += 1;
        } else {
            if pad > 0 {
                return None;
            }
            let val = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' | b'-' => 62,
                b'/' | b'_' => 63,
                _ => return None,
            };
            buf[len] = val;
            len += 1;
        }
        if len == 4 {
            if pad > 2 || (pad > 0 && out.len() + 3 - pad != decoded_len) {
                return None;
            }
            out.push((buf[0] << 2) | (buf[1] >> 4));
            if pad < 2 {
                out.push((buf[1] << 4) | (buf[2] >> 2));
            }
            if pad == 0 {
                out.push((buf[2] << 6) | buf[3]);
            }
            len = 0;
            pad = 0;
        }
    }
    if len != 0 {
        return None;
    }
    Some(out)
}

fn data_uri_parts(target: &str) -> Option<(&str, bool, &str)> {
    let target = target.trim();
    if !starts_with_ignore_ascii_case(target, "data:") {
        return None;
    }
    let rest = target.get(5..)?;
    let (meta, payload) = rest.split_once(',')?;
    let mut fields = meta.split(';').map(str::trim);
    let mime = fields.next().unwrap_or_default();
    let first_is_base64 = mime.eq_ignore_ascii_case("base64");
    let is_base64 = first_is_base64 || fields.any(|field| field.eq_ignore_ascii_case("base64"));
    let mime = if mime.is_empty() || first_is_base64 {
        "application/octet-stream"
    } else {
        mime
    };
    Some((mime, is_base64, payload))
}

/// 只检查数据 URI 的头部，供菜单判定操作和文件后缀。
pub fn data_uri_mime(target: &str) -> Option<&str> {
    data_uri_parts(target).map(|(mime, _, _)| mime)
}

fn decode_data_uri_payload(payload: &str, is_base64: bool, max_bytes: usize) -> Option<Vec<u8>> {
    if is_base64 {
        decode_base64(payload, max_bytes)
    } else {
        percent_decode_bytes_bounded(payload, max_bytes)
    }
}

/// 用户主动复制或另存时，在后台解码完整载荷并保留原始字节。
pub fn decode_data_uri_original(target: &str) -> Option<Vec<u8>> {
    let (_, is_base64, payload) = data_uri_parts(target)?;
    decode_data_uri_payload(payload, is_base64, usize::MAX)
}

fn parse_data_uri(target: &str) -> Option<ResolvedPicture> {
    let (mime, is_base64, payload) = data_uri_parts(target)?;
    let bytes = decode_data_uri_payload(payload, is_base64, MAX_DATA_URI_RAW_BYTES)?;
    Some(ResolvedPicture::DataUri {
        mime: mime.to_owned(),
        bytes,
    })
}

/// 对齐 Typora `trimPathParam`：仅剥离末段文件名后的 `#[^./\\]+$` 与 `\?[^/\\]+$`，
/// 完整保留目录或文件名中合法的 `#`（例如 `./C#笔记/图#1.png?v=1#center` → `./C#笔记/图#1.png`）。
fn trim_path_param(mut path: &str) -> &str {
    // 1. 剥离尾部锚点 `#[^./\\]+$`
    let last_sep = path.rfind(['/', '\\']).map_or(0, |i| i + 1);
    if let Some(hash_rel) = path[last_sep..].rfind('#') {
        let hash_pos = last_sep + hash_rel;
        let tail = &path[hash_pos + 1..];
        if !tail.is_empty() && !tail.contains(['.', '/', '\\']) {
            path = &path[..hash_pos];
        }
    }
    // 2. 剥离末段文件名后的查询参数 `\?[^/\\]*$`
    let last_sep = path.rfind(['/', '\\']).map_or(0, |i| i + 1);
    if let Some(q_rel) = path[last_sep..].find('?') {
        let q_pos = last_sep + q_rel;
        path = &path[..q_pos];
    }
    path
}

fn to_os_path(raw: &str) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(raw.replace('/', "\\"))
    } else {
        PathBuf::from(raw)
    }
}

fn resolve_local_variants(base: Option<&Path>, raw: &str) -> Option<PathBuf> {
    let mut candidates = Vec::with_capacity(5);
    let mut push_candidate = |text: &str| {
        if text.is_empty() {
            return;
        }
        let rel = to_os_path(text);
        let path = match base {
            Some(dir) if !rel.is_absolute() => clean_path(&dir.join(rel)),
            _ => clean_path(&rel),
        };
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    };

    let trimmed_raw = trim_path_param(raw);
    let decoded_trimmed = decode_from_escaped_path(trimmed_raw);
    let decoded_full = decode_from_escaped_path(raw);
    let trimmed_decoded = trim_path_param(&decoded_full);

    push_candidate(&decoded_trimmed);
    push_candidate(trimmed_decoded);
    push_candidate(trimmed_raw);
    push_candidate(&decoded_full);
    push_candidate(raw);

    candidates
        .iter()
        .find(|p| p.exists())
        .cloned()
        .or_else(|| candidates.into_iter().next())
}

/// 解析 `file://` 与 `wkfile://` URI，兼容 `file:///C:/...`、`file://C:/...`、
/// `file://localhost/C:/...` 以及 UNC `file://server/share/a.png` → `\\server\share\a.png`。
pub fn parse_file_uri_path(target: &str) -> Option<PathBuf> {
    let rest = if starts_with_ignore_ascii_case(target, "wkfile:") {
        &target[7..]
    } else if starts_with_ignore_ascii_case(target, "file:") {
        &target[5..]
    } else {
        return None;
    };

    if let Some(after_triple) = rest.strip_prefix("///") {
        if is_windows_drive_path(after_triple) {
            return resolve_local_variants(None, after_triple);
        }
        // POSIX 绝对路径 `/path/to/file`
        return resolve_local_variants(None, &rest[2..]);
    }

    if let Some(after_double) = rest.strip_prefix("//") {
        if starts_with_ignore_ascii_case(after_double, "localhost/")
            || starts_with_ignore_ascii_case(after_double, r"localhost\")
        {
            let mut local = &after_double["localhost/".len()..];
            if local.starts_with('/') && is_windows_drive_path(&local[1..]) {
                local = &local[1..];
            }
            // localhost 带盘符时是本机绝对路径，其余名称在 Windows 下属于本机共享。
            if !cfg!(windows) || is_windows_drive_path(local) {
                return resolve_local_variants(None, local);
            }
        }
        if is_windows_drive_path(after_double) {
            return resolve_local_variants(None, after_double);
        }
        if !after_double.is_empty() && !after_double.starts_with('/') {
            // UNC 网络共享路径：`file://server/share/a.png` → `\\server\share\a.png`
            let unc = format!(r"\\{after_double}");
            return resolve_local_variants(None, &unc);
        }
    }

    resolve_local_variants(None, rest)
}

/// 对齐 Typora 1.14.18 `getRealSrc` 的统一图片地址解析，
/// 覆盖本地路径、`typora-root-url`、`~/`、`file://`/`wkfile://`/UNC、网络地址与 `data:` URI。
pub fn resolve_picture_source(
    document: Option<&Path>,
    yaml: Option<&str>,
    target: &str,
) -> Option<ResolvedPicture> {
    let target = target.trim();
    if target.is_empty() {
        return None;
    }
    if starts_with_ignore_ascii_case(target, "data:") {
        return parse_data_uri(target);
    }
    if target.starts_with("//") && !is_unc_path(target) {
        return Some(ResolvedPicture::Remote(format!("https:{target}")));
    }
    if starts_with_ignore_ascii_case(target, "http://")
        || starts_with_ignore_ascii_case(target, "https://")
    {
        return Some(ResolvedPicture::Remote(target.to_owned()));
    }
    if starts_with_ignore_ascii_case(target, "file:")
        || starts_with_ignore_ascii_case(target, "wkfile:")
    {
        return parse_file_uri_path(target).map(ResolvedPicture::Local);
    }
    if is_windows_drive_path(target) || is_unc_path(target) {
        return resolve_local_variants(None, target).map(ResolvedPicture::Local);
    }
    if let Some(after_tilde) = target
        .strip_prefix("~/")
        .or_else(|| target.strip_prefix(r"~\"))
        && let Some(home) = home_dir()
    {
        return resolve_local_variants(Some(&home), after_tilde).map(ResolvedPicture::Local);
    }

    let root_dir = typora_root_dir(document, yaml);
    if target.starts_with('/') {
        let rel = target.trim_start_matches('/');
        if let Some(ref root) = root_dir
            && let Some(path) = resolve_local_variants(Some(root), rel)
        {
            return Some(ResolvedPicture::Local(path));
        }
        let direct = resolve_local_variants(None, target);
        if direct.as_ref().is_some_and(|p| p.exists()) {
            return direct.map(ResolvedPicture::Local);
        }
        if let Some(doc_dir) = document.and_then(Path::parent)
            && let Some(doc_rel) = resolve_local_variants(Some(doc_dir), rel)
            && doc_rel.exists()
        {
            return Some(ResolvedPicture::Local(doc_rel));
        }
        return direct.map(ResolvedPicture::Local);
    }

    if Url::parse(target).is_ok() {
        return None;
    }

    // 无前导 `/` 的相对路径：配置了 `typora-root-url` 时优先基于 `root_dir` 解析，
    // 不存在时回退 `doc_dir` 兼顾混合文档。
    if let Some(ref root) = root_dir {
        let from_root = resolve_local_variants(Some(root), target);
        if from_root.as_ref().is_some_and(|p| p.exists()) {
            return from_root.map(ResolvedPicture::Local);
        }
        if let Some(doc_dir) = document.and_then(Path::parent) {
            let from_doc = resolve_local_variants(Some(doc_dir), target);
            if from_doc.as_ref().is_some_and(|p| p.exists()) {
                return from_doc.map(ResolvedPicture::Local);
            }
            return from_root.or(from_doc).map(ResolvedPicture::Local);
        }
        return from_root.map(ResolvedPicture::Local);
    }

    let doc_dir = document.and_then(Path::parent)?;
    resolve_local_variants(Some(doc_dir), target).map(ResolvedPicture::Local)
}

fn relative_segments_from_dir(base_dir: &Path, target: &Path) -> Option<Vec<String>> {
    let base_path = clean_path(base_dir);
    let target_path = clean_path(target);
    let same_root = |a: Component<'_>, b: Component<'_>| {
        a == b
            || (cfg!(windows)
                && a.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy()))
    };
    let mut base = base_path.components().peekable();
    let mut target = target_path.components().peekable();

    #[cfg(windows)]
    if let (Some((base_server, base_share)), Some((target_server, target_share))) = (
        windows_unc_share(&base_path),
        windows_unc_share(&target_path),
    ) {
        // 普通 UNC 与扩展长度 UNC 可以指向同一个共享目录。
        if !base_server.eq_ignore_ascii_case(target_server)
            || !base_share.eq_ignore_ascii_case(target_share)
        {
            return None;
        }
        base.next();
        target.next();
    }

    if !matches!((base.peek(), target.peek()), (Some(a), Some(b)) if same_root(*a, *b)) {
        return None;
    }
    while matches!((base.peek(), target.peek()), (Some(a), Some(b)) if same_root(*a, *b)) {
        base.next();
        target.next();
    }
    let mut segments = Vec::new();
    segments.extend(base.map(|_| "..".to_owned()));
    segments.extend(target.map(|part| part.as_os_str().to_string_lossy().into_owned()));
    Some(segments)
}

/// 对齐 Typora `escapeURL`：将 `\` 转为 `/` 并对非安全字符及引号、括号、`#` 执行百分号编码。
pub fn escape_image_url(text: &str) -> String {
    let normalized = text.replace('\\', "/");
    let mut out = String::with_capacity(normalized.len());
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for b in normalized.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_'
                    | b'.'
                    | b'!'
                    | b'~'
                    | b'*'
                    | b'/'
                    | b':'
                    | b';'
                    | b','
                    | b'?'
                    | b'@'
                    | b'&'
                    | b'='
                    | b'+'
                    | b'$'
            )
        {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// 输出跨盘符图片的绝对路径，UNC 共享路径使用带主机名的 `file://` URI。
fn slash_absolute_reference(path: &Path, auto_escape_url: bool) -> Result<String> {
    let cleaned = clean_path(path);
    #[cfg(windows)]
    if windows_unc_share(&cleaned).is_some() {
        return original_reference(&cleaned);
    }

    let raw = cleaned.to_string_lossy();
    if is_windows_drive_path(&raw) || is_unc_path(&raw) {
        let slashed = raw.replace('\\', "/");
        if auto_escape_url {
            Ok(escape_image_url(&slashed))
        } else {
            Ok(slashed)
        }
    } else if auto_escape_url {
        Ok(escape_image_url(&raw))
    } else {
        Ok(raw.into_owned())
    }
}

/// 生成绝对本地图片引用，UNC 共享路径统一使用 `file://` URI：
/// - `auto_escape_url == false`：保留原始 Windows 反斜杠路径（如 `D:\Images\pic.png`）；
/// - `auto_escape_url == true`：转为 `/` 并执行 `escape_image_url` 百分号编码。
fn windows_or_file_reference(path: &Path, auto_escape_url: bool) -> Result<String> {
    let cleaned = clean_path(path);
    #[cfg(windows)]
    if windows_unc_share(&cleaned).is_some() {
        return original_reference(&cleaned);
    }

    let raw = cleaned.to_string_lossy();
    if is_windows_drive_path(&raw) || is_unc_path(&raw) {
        if auto_escape_url {
            Ok(escape_image_url(&raw))
        } else {
            Ok(raw.into_owned())
        }
    } else {
        original_reference(&cleaned)
    }
}

/// 按 Typora 的相对路径偏好格式化图片地址。UNC 共享路径在需要绝对引用时使用 `file://`。
///
/// 1. 存在 `typora-root-url`：
///    - 目标位于 `root_dir` 内 → `/rel/path.png`（正斜杠）；
///    - 同盘位于 `root_dir` 外 → `../rel/path.png`（正斜杠）；
///    - 跨盘 → `D:/abs/path.png`（正斜杠）。
/// 2. 无 `typora-root-url`、已保存且开启「优先使用相对路径」：
///    - 同盘子/同级目录 → `./sub/a.png`（`add_dot_slash = true`）或 `sub/a.png`；
///    - 同盘上级/兄弟目录 → `../images/a.png`（不加 `./`）；
///    - 跨盘符 → `D:/Images/a.png`（正斜杠）。
/// 3. 未保存或关闭「优先使用相对路径」：
///    - 关闭「自动转义 URL」→ 保留 Windows 反斜杠 `D:\Images\a.png`；
///    - 开启「自动转义 URL」→ `escape_image_url` 转为 `/` 并百分号编码。
pub fn format_image_reference_with_yaml(
    document: Option<&Path>,
    yaml: Option<&str>,
    target: &Path,
    settings: &ImageSettings,
) -> Result<String> {
    let finish = |raw: String| {
        if settings.auto_escape_url {
            escape_image_url(&raw)
        } else {
            raw
        }
    };

    if let Some(root_dir) = typora_root_dir(document, yaml) {
        return match relative_segments_from_dir(&root_dir, target) {
            Some(segments) if segments.is_empty() => Ok("/".to_owned()),
            Some(segments) if segments[0] != ".." => Ok(finish(format!("/{}", segments.join("/")))),
            Some(segments) => Ok(finish(segments.join("/"))),
            None => slash_absolute_reference(target, settings.auto_escape_url),
        };
    }

    if settings.prefer_relative_path
        && let Some(doc_dir) = document.and_then(Path::parent)
    {
        return match relative_segments_from_dir(doc_dir, target) {
            Some(segments) if !segments.is_empty() => {
                let joined = segments.join("/");
                let raw = if settings.add_dot_slash && segments[0] != ".." {
                    format!("./{joined}")
                } else {
                    joined
                };
                Ok(finish(raw))
            }
            Some(_) => windows_or_file_reference(target, settings.auto_escape_url),
            None => slash_absolute_reference(target, settings.auto_escape_url),
        };
    }

    windows_or_file_reference(target, settings.auto_escape_url)
}

/// 按用户的「图片语法偏好」格式化本地图片引用路径（无 YAML Front Matter 的便捷封装）。
pub fn format_image_reference(
    document: Option<&Path>,
    target: &Path,
    settings: &ImageSettings,
) -> Result<String> {
    format_image_reference_with_yaml(document, None, target, settings)
}

/// 判断图片 URL / 路径在 CommonMark 行内语法中是否需要以 `<...>` 包裹（复用 `pumice-core` 单一真相源）。
pub fn image_destination_needs_angles(dest: &str) -> bool {
    markdown_dest_needs_angles(dest)
}

/// 将图片目标地址格式化为行内 Markdown 目标片段（复用 `pumice-core` 单一真相源）。
pub fn format_image_markdown_destination(dest: &str) -> String {
    format_markdown_dest(dest)
}

fn clean_path(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if result.file_name().is_some() => {
                result.pop();
            }
            component => result.push(component),
        }
    }
    result
}

/// 解析当前文档生效的图片目标目录（优先 YAML `typora-copy-images-to`，次之全局设置），
/// 返回 `(规范化绝对目录, 菜单展示短目录名)`。
pub fn configured_image_target_dir(
    settings: &ImageSettings,
    doc_source: &str,
    doc_path: Option<&Path>,
) -> Option<(PathBuf, String)> {
    let (template_opt, _) = settings.resolve_directory(doc_source, false);
    let template = template_opt?;
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return None;
    }
    let abs = if let Some(doc) = doc_path {
        destination(doc, trimmed).ok()?
    } else {
        if trimmed.contains(concat!("$", "{filename}")) {
            return None;
        }
        if let Some(home_path) = expand_tilde_path(trimmed) {
            clean_path(&home_path)
        } else {
            let p = to_os_path(trimmed);
            if !p.is_absolute() {
                return None;
            }
            clean_path(&p)
        }
    };
    let label = abs
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| abs.display().to_string());
    Some((abs, label))
}

fn normalized_components_key(path: &Path) -> Vec<String> {
    let cleaned = clean_path(path);
    cleaned
        .components()
        .map(|c| {
            let s = c.as_os_str().to_string_lossy();
            if cfg!(windows) {
                s.to_ascii_lowercase()
            } else {
                s.into_owned()
            }
        })
        .collect()
}

/// 判断本地文件是否已经位于目标目录（或其子目录）中，Windows 下大小写不敏感。
pub fn is_path_in_dir(file: &Path, dir: &Path) -> bool {
    let Some(parent) = file.parent() else {
        return false;
    };
    let p_parts = normalized_components_key(parent);
    let d_parts = normalized_components_key(dir);
    if d_parts.is_empty() || p_parts.len() < d_parts.len() {
        return false;
    }
    p_parts[..d_parts.len()] == d_parts[..]
}

/// 判断本地文件是否直接位于目标目录（不含子目录）中，Windows 下大小写不敏感（对齐 Typora `shouldTriggerMove`）。
pub fn is_path_directly_in_dir(file: &Path, dir: &Path) -> bool {
    let Some(parent) = file.parent() else {
        return false;
    };
    let p_parts = normalized_components_key(parent);
    let d_parts = normalized_components_key(dir);
    !d_parts.is_empty() && p_parts == d_parts
}

static TYPORA_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn typora_temp_string() -> String {
    let seq = TYPORA_TEMP_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("{millis}-{seq}")
}

/// 生成对齐 Typora 1.14.18 的时间戳图片文件名：`image-YYYYMMDDHHmmssSSS.<ext>`（本地时间）。
pub fn clipboard_image_filename_with_ext(ext: &str) -> String {
    let clean_ext = ext.trim().trim_start_matches('.');
    let ext = if !clean_ext.is_empty() && clean_ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        clean_ext.to_ascii_lowercase()
    } else {
        "png".to_owned()
    };

    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemTimeWin {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetLocalTime(lp_system_time: *mut SystemTimeWin);
        }
        let mut st = SystemTimeWin {
            year: 0,
            month: 0,
            day_of_week: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            milliseconds: 0,
        };
        unsafe {
            GetLocalTime(&mut st);
        }
        format!(
            "image-{:04}{:02}{:02}{:02}{:02}{:02}{:03}.{ext}",
            st.year, st.month, st.day, st.hour, st.minute, st.second, st.milliseconds
        )
    }
    #[cfg(not(windows))]
    {
        let dur = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let secs = dur.as_secs() as i64;
        let millis = dur.subsec_millis();
        let days = secs.div_euclid(86_400);
        let sod = secs.rem_euclid(86_400);
        let hour = sod / 3600;
        let minute = (sod % 3600) / 60;
        let second = sod % 60;
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let mut year = yoe as i64 + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        if month <= 2 {
            year += 1;
        }
        format!("image-{year:04}{month:02}{day:02}{hour:02}{minute:02}{second:02}{millis:03}.{ext}")
    }
}

/// 生成对齐 Typora 1.14.18 的剪贴板 PNG 位图文件名：`image-YYYYMMDDHHmmssSSS.png`（本地时间）。
pub fn clipboard_image_filename() -> String {
    clipboard_image_filename_with_ext("png")
}

/// 对齐 Typora `generateAlt`：取文件名去掉前导点与最后一个扩展名，并转义 Markdown 方括号与反斜杠。
pub fn image_alt_from_name(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let stripped = name.strip_prefix('.').unwrap_or(name);
    let base = match stripped.rfind('.') {
        Some(dot) if dot > 0 => &stripped[..dot],
        _ => stripped,
    };
    base.replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]")
}

/// 按 Typora 1.14.18 规则即时复制本地图片到目标目录（不做内容去重，重名追加 `-<millis>-<seq>`）。
/// 若源图片已直接位于目标目录内则跳过复制，直接返回规范化引用。
pub fn copy_image_typora(
    src: &Path,
    target_dir: &Path,
    doc_path: Option<&Path>,
    doc_source: &str,
    settings: &ImageSettings,
) -> Result<(PathBuf, String)> {
    let yaml = extract_front_matter_yaml(doc_source);
    if is_path_directly_in_dir(src, target_dir) {
        let cleaned = clean_path(src);
        let reference = format_image_reference_with_yaml(doc_path, yaml, &cleaned, settings)?;
        return Ok((cleaned, reference));
    }
    fs::create_dir_all(target_dir)
        .with_context(|| format!("无法创建目标图片目录 {}", target_dir.display()))?;
    let file_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .context("源图片缺少有效文件名")?;
    let mut source = fs::File::open(src)
        .with_context(|| format!("无法打开源图片 {}", src.display()))?;
    let mut temp = tempfile::NamedTempFile::new_in(target_dir)?;
    io::copy(&mut source, temp.as_file_mut())
        .with_context(|| format!("无法复制图片 {}", src.display()))?;
    let dest = publish_imported_image(temp, target_dir, file_name)?;
    let reference = format_image_reference_with_yaml(doc_path, yaml, &dest, settings)?;
    Ok((dest, reference))
}

/// 按 Typora 1.14.18 规则原子写入图片字节到目标目录（不做内容去重，重名追加 `-<millis>-<seq>`）。
pub fn save_bytes_image_typora(
    bytes: &[u8],
    file_name: &str,
    target_dir: &Path,
    doc_path: Option<&Path>,
    doc_source: &str,
    settings: &ImageSettings,
) -> Result<(PathBuf, String)> {
    let yaml = extract_front_matter_yaml(doc_source);
    fs::create_dir_all(target_dir)
        .with_context(|| format!("无法创建目标图片目录 {}", target_dir.display()))?;
    let mut temp = tempfile::NamedTempFile::new_in(target_dir)?;
    temp.write_all(bytes)?;
    let dest = publish_imported_image(temp, target_dir, file_name)?;
    let reference = format_image_reference_with_yaml(doc_path, yaml, &dest, settings)?;
    Ok((dest, reference))
}

fn publish_imported_image(
    mut temp: tempfile::NamedTempFile,
    target_dir: &Path,
    file_name: &str,
) -> Result<PathBuf> {
    temp.as_file().sync_all()?;
    let safe_name = sanitize_image_filename(file_name);
    let parts = Path::new(&safe_name);
    let stem = parts.file_stem().and_then(|s| s.to_str()).unwrap_or("image");
    let extension = parts.extension().and_then(|s| s.to_str());
    let mut dest = target_dir.join(&safe_name);
    loop {
        // 发布时禁止覆盖，撞名后复用同一个临时文件。
        match temp.persist_noclobber(&dest) {
            Ok(_) => return Ok(dest),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists || dest.is_dir() => {
                temp = error.file;
                let suffix = typora_temp_string();
                let name = match extension {
                    Some(ext) => format!("{stem}-{suffix}.{ext}"),
                    None => format!("{stem}-{suffix}"),
                };
                dest.set_file_name(name);
            }
            Err(error) => {
                return Err(error.error)
                    .with_context(|| format!("无法保存图片到 {}", dest.display()));
            }
        }
    }
}

fn sanitize_image_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("image.png")
        .trim();
    let cleaned: String = base
        .chars()
        .map(|ch| {
            if matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || ch.is_control()
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(['.', ' ']);
    if trimmed.is_empty() {
        "image.png".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    normalized_components_key(a) == normalized_components_key(b)
}

/// 移动或重命名本地图片到指定目标文件路径（支持跨盘 copy + remove 回退），返回 `(目标绝对路径, 文档引用路径)`。
pub fn move_or_rename_image_to_path(
    src: &Path,
    dest: &Path,
    doc_path: Option<&Path>,
    doc_source: &str,
    settings: &ImageSettings,
) -> Result<(PathBuf, String)> {
    let yaml = extract_front_matter_yaml(doc_source);
    let parent = dest.parent().context("目标图片路径缺少父目录")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("无法创建目标目录 {}", parent.display()))?;
    if !same_path(src, dest) {
        if let Err(_rename_err) = fs::rename(src, dest) {
            fs::copy(src, dest).with_context(|| {
                format!("无法移动图片 {} 到 {}", src.display(), dest.display())
            })?;
            fs::remove_file(src).with_context(|| {
                format!(
                    "图片已复制到 {}，但删除原文件失败：{}",
                    dest.display(),
                    src.display()
                )
            })?;
        }
    } else if cfg!(windows) && src.as_os_str() != dest.as_os_str() {
        // Windows 仅大小写变更的重命名需要通过临时名中转。
        let temp = parent.join(format!(
            ".pumice-img-rename-{}",
            dest.file_name().and_then(|s| s.to_str()).unwrap_or("tmp")
        ));
        fs::rename(src, &temp)?;
        if let Err(err) = fs::rename(&temp, dest) {
            let _ = fs::rename(&temp, src);
            return Err(err).with_context(|| format!("重命名图片失败：{}", dest.display()));
        }
    }
    let clean_dest = clean_path(dest);
    let reference = format_image_reference_with_yaml(doc_path, yaml, &clean_dest, settings)?;
    Ok((clean_dest, reference))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_target_dir_prefers_typora_yaml_and_expands_filename() {
        let dir = tempfile::tempdir().unwrap();
        let doc_path = dir.path().join("notes.md");
        let mut settings = ImageSettings::default();
        settings.mode = ImageMode::AssetsFolder;
        settings.allow_typora = true;

        let (abs, label) =
            configured_image_target_dir(&settings, "# hello", Some(&doc_path)).unwrap();
        assert_eq!(abs, dir.path().join("assets"));
        assert_eq!(label, "assets");

        settings.mode = ImageMode::Custom;
        settings.directory = "./${filename}.assets".into();
        let (abs_custom, label_custom) =
            configured_image_target_dir(&settings, "# hello", Some(&doc_path)).unwrap();
        assert_eq!(abs_custom, dir.path().join("notes.assets"));
        assert_eq!(label_custom, "notes.assets");

        let yaml_doc = "---\ntypora-copy-images-to: ./img\n---\n\nbody";
        let (abs_yaml, label_yaml) =
            configured_image_target_dir(&settings, yaml_doc, Some(&doc_path)).unwrap();
        assert_eq!(abs_yaml, dir.path().join("img"));
        assert_eq!(label_yaml, "img");

        settings.mode = ImageMode::Reference;
        assert!(configured_image_target_dir(&settings, "# hello", Some(&doc_path)).is_none());
    }

    #[test]
    fn is_path_in_dir_and_copy_move_rewrite_references() {
        let dir = tempfile::tempdir().unwrap();
        let doc_path = dir.path().join("doc.md");
        let src_dir = dir.path().join("raw");
        let assets_dir = dir.path().join("assets");
        fs::create_dir_all(&src_dir).unwrap();
        let src_file = src_dir.join("pic.png");
        fs::write(&src_file, b"png-bytes").unwrap();

        assert!(!is_path_in_dir(&src_file, &assets_dir));
        let settings = ImageSettings::default();
        let (copied, rel) =
            copy_image_typora(&src_file, &assets_dir, Some(&doc_path), "", &settings).unwrap();
        assert!(copied.exists());
        assert!(is_path_in_dir(&copied, &assets_dir));
        assert_eq!(rel, "./assets/pic.png");

        // 同名再次复制走 Typora -<millis>-<seq> 防覆盖命名。
        let (copied2, rel2) =
            copy_image_typora(&src_file, &assets_dir, Some(&doc_path), "", &settings).unwrap();
        assert_ne!(copied, copied2);
        assert!(rel2.starts_with("./assets/pic-") && rel2.ends_with(".png"));

        // 移动/重命名同步删除源文件并更新相对路径。
        let renamed_target = assets_dir.join("banner.png");
        let (moved, rel_moved) =
            move_or_rename_image_to_path(&copied2, &renamed_target, Some(&doc_path), "", &settings)
                .unwrap();
        assert!(moved.exists());
        assert!(!copied2.exists());
        assert_eq!(rel_moved, "./assets/banner.png");

        // 保存网络字节到目标目录。
        let (saved, rel_saved) = save_bytes_image_typora(
            b"web-img",
            "photo.jpg",
            &assets_dir,
            Some(&doc_path),
            "",
            &settings,
        )
        .unwrap();
        assert!(saved.exists());
        assert_eq!(rel_saved, "./assets/photo.jpg");
    }

    #[test]
    fn trim_path_param_preserves_hash_in_dirs_and_filenames() {
        assert_eq!(
            trim_path_param("./C#笔记/图#1.png?v=1#center"),
            "./C#笔记/图#1.png"
        );
        assert_eq!(trim_path_param("./C#笔记/图#1.png"), "./C#笔记/图#1.png");
        assert_eq!(
            trim_path_param("note.assets/图 1.png#center"),
            "note.assets/图 1.png"
        );
        assert_eq!(trim_path_param("./a.png?v=1.2#top"), "./a.png");
        assert_eq!(
            decode_from_escaped_path("a%20b%23c%40d%2Fe%5Cf.png"),
            "a b#c@d%2Fe%5Cf.png"
        );
    }

    #[test]
    fn data_uri_enforces_16mib_budget_before_allocating() {
        // 合法小 Base64 正常解码。
        let small = resolve_picture_source(None, None, "data:image/png;base64,SGVsbG8=");
        assert_eq!(
            small,
            Some(ResolvedPicture::DataUri {
                mime: "image/png".into(),
                bytes: b"Hello".to_vec(),
            })
        );

        // 超过 16 MiB 的 Base64 载荷直接熔断返回 None（不触发 OOM）。
        let over_b64_len = (MAX_DATA_URI_RAW_BYTES / 3) * 4 + 8;
        let mut huge_b64 = String::with_capacity("data:image/png;base64,".len() + over_b64_len);
        huge_b64.push_str("data:image/png;base64,");
        for _ in 0..over_b64_len {
            huge_b64.push('A');
        }
        assert_eq!(resolve_picture_source(None, None, &huge_b64), None);
        let original = decode_data_uri_original(&huge_b64).unwrap();
        assert_eq!(original.len(), over_b64_len / 4 * 3);
        assert!(original.iter().all(|&byte| byte == 0));

        // 超过 16 MiB 的非 Base64 载荷同样熔断返回 None。
        let mut huge_plain =
            String::with_capacity("data:image/svg+xml,".len() + MAX_DATA_URI_RAW_BYTES + 16);
        huge_plain.push_str("data:image/svg+xml,");
        for _ in 0..(MAX_DATA_URI_RAW_BYTES + 16) {
            huge_plain.push('x');
        }
        assert_eq!(resolve_picture_source(None, None, &huge_plain), None);
        assert_eq!(data_uri_mime(&huge_plain), Some("image/svg+xml"));
        assert_eq!(
            decode_data_uri_original("data:image/png,%00%FF"),
            Some(vec![0, 255])
        );
    }
}
