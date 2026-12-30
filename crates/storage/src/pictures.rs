use std::{
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail};
use pumice_core::{Markdown, markdown::front_matter_bounds};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::{
    Store, digest,
    image_size::MAX_DATA_URI_RAW_BYTES,
    settings::{
        DEFAULT_ASSETS_DIRECTORY, DEFAULT_IMAGE_DIRECTORY as DEFAULT_DIRECTORY, ImageMode,
        ImageSettings,
    },
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PendingPicture {
    pub name: String,
    pub staged_path: PathBuf,
    pub directory: String,
}

impl PendingPicture {
    pub fn target(&self) -> String {
        let directory_hash = hex_digest(self.directory.as_bytes());
        format!("pumice-pending:{directory_hash}/{}", self.name)
    }
}

#[derive(Deserialize)]
struct Typora {
    #[serde(rename = "typora-copy-images-to")]
    directory: Option<serde_json::Value>,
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

    /// 判定网络位置图片（如粘贴含 `http(s)://` 图片链接的文本）应落盘的目标目录。
    pub fn directory_for_web(&self, source: &str) -> (Option<String>, Option<String>) {
        if !self.apply_to_web {
            return (None, None);
        }
        self.resolve_directory(source, false)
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

fn typora_directory(source: &str) -> Result<Option<String>> {
    let Some((start, end)) = front_matter_bounds(source) else {
        return Ok(None);
    };
    let yaml = &source[start..end];
    if !yaml.contains("typora-copy-images-to") {
        return Ok(None);
    }
    let config: Typora =
        serde_saphyr::from_str(yaml).context("Typora 图片目录所在的 YAML 无效")?;
    match config.directory {
        None => Ok(None),
        Some(serde_json::Value::String(path)) => {
            let relative = Path::new(&path);
            if path.trim().is_empty()
                || path.eq_ignore_ascii_case("upload")
                || path.contains([':', '\0'])
                || path.starts_with(['/', '\\'])
                || relative.has_root()
                || relative.is_absolute()
            {
                bail!("Typora 图片目录必须是本地相对路径");
            }
            Ok(Some(path))
        }
        Some(_) => bail!("Typora 图片目录必须是字符串"),
    }
}

fn destination(document: &Path, template: &str) -> Result<PathBuf> {
    let stem = document
        .file_stem()
        .and_then(|stem| stem.to_str())
        .context("文档名无法用于生成图片目录")?;
    let path = PathBuf::from(template.replace(concat!("$", "{filename}"), stem));
    if template.trim().is_empty() || path.has_root() && !path.is_absolute() {
        bail!("请输入本地绝对目录或相对目录");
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
    let rel = reference(doc, target)?;
    Ok(rel.strip_prefix("./../").map(|rest| format!("../{rest}")).unwrap_or(rel))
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

fn starts_with_ignore_ascii_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn percent_decode_str(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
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
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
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

fn strip_fragment_and_query(path: &str) -> &str {
    let end = path.find(['#', '?']).unwrap_or(path.len());
    &path[..end]
}

fn to_os_path(raw: &str) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(raw.replace('/', "\\"))
    } else {
        PathBuf::from(raw)
    }
}

fn resolve_local_variants(base: Option<&Path>, raw: &str) -> Option<PathBuf> {
    let mut candidates = Vec::with_capacity(4);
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

    let decoded = percent_decode_str(raw);
    let stripped_decoded = strip_fragment_and_query(&decoded);
    let stripped_raw = strip_fragment_and_query(raw);
    push_candidate(stripped_decoded);
    push_candidate(stripped_raw);
    push_candidate(&decoded);
    push_candidate(raw);

    candidates
        .iter()
        .find(|p| p.exists())
        .cloned()
        .or_else(|| candidates.into_iter().next())
}

fn parse_file_uri_path(target: &str) -> Option<PathBuf> {
    if let Ok(url) = Url::parse(target)
        && url.scheme() == "file"
        && let Ok(path) = url.to_file_path()
    {
        if path.exists() {
            return Some(path);
        }
    }
    // 兼容 Typora 生成的非标准双斜杠路径（如 `file://C:/a.png`）及带 #fragment 的 file URI。
    let mut rest = target.get(5..)?;
    if let Some(after_slashes) = rest.strip_prefix("//") {
        rest = after_slashes
            .strip_prefix("localhost/")
            .or_else(|| after_slashes.strip_prefix("localhost\\"))
            .unwrap_or(after_slashes);
        if rest.starts_with('/') && is_windows_drive_path(&rest[1..]) {
            rest = &rest[1..];
        }
    }
    resolve_local_variants(None, rest)
}

/// 按文档头给出的本地根目录解析站点图片，保留 URL 的百分号解码规则。
pub fn typora_root_picture(document: &Path, yaml: &str, target: &str) -> Option<PathBuf> {
    #[derive(Deserialize)]
    struct Root {
        #[serde(rename = "typora-root-url")]
        path: Option<serde_json::Value>,
    }
    let relative = target.strip_prefix('/')?;
    if relative.starts_with('/') {
        return None;
    }
    let config: Root = serde_saphyr::from_str(yaml).ok()?;
    let root_raw = match config.path {
        Some(serde_json::Value::String(s)) => s,
        _ => return None,
    };
    let root_trimmed = root_raw.trim();
    if root_trimmed.is_empty() {
        return None;
    }
    let doc_dir = document.parent()?;
    let base = if let Some(uri_path) = starts_with_ignore_ascii_case(root_trimmed, "file:")
        .then(|| parse_file_uri_path(root_trimmed))
        .flatten()
    {
        uri_path
    } else {
        let root_os = to_os_path(&percent_decode_str(root_trimmed));
        if root_os.is_absolute() {
            clean_path(&root_os)
        } else {
            clean_path(&doc_dir.join(root_os))
        }
    };
    resolve_local_variants(Some(&base), relative)
}

/// 对齐 Typora `getRealSrc` 的统一图片地址解析，覆盖本地路径、网络地址、`data:` URI 与 `typora-root-url`。
pub fn resolve_picture_source(
    document: Option<&Path>,
    yaml: Option<&str>,
    pending: &[PendingPicture],
    target: &str,
) -> Option<ResolvedPicture> {
    if let Some(picture) = pending.iter().find(|item| item.target() == target) {
        return Some(ResolvedPicture::Local(picture.staged_path.clone()));
    }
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
    if starts_with_ignore_ascii_case(target, "file:") {
        return parse_file_uri_path(target).map(ResolvedPicture::Local);
    }
    if is_windows_drive_path(target) || is_unc_path(target) {
        return resolve_local_variants(None, target).map(ResolvedPicture::Local);
    }
    if target.starts_with('/') {
        if let (Some(doc), Some(yaml_text)) = (document, yaml)
            && let Some(path) = typora_root_picture(doc, yaml_text, target)
        {
            return Some(ResolvedPicture::Local(path));
        }
        let direct = resolve_local_variants(None, target);
        if direct.as_ref().is_some_and(|p| p.exists()) {
            return direct.map(ResolvedPicture::Local);
        }
        if let Some(doc_dir) = document.and_then(Path::parent)
            && let Some(rel) = resolve_local_variants(Some(doc_dir), target.trim_start_matches('/'))
            && rel.exists()
        {
            return Some(ResolvedPicture::Local(rel));
        }
        return direct.map(ResolvedPicture::Local);
    }
    if let Ok(url) = Url::parse(target) {
        return (url.scheme() == "file")
            .then(|| url.to_file_path().ok())
            .flatten()
            .map(ResolvedPicture::Local);
    }
    let doc_dir = document.and_then(Path::parent)?;
    resolve_local_variants(Some(doc_dir), target).map(ResolvedPicture::Local)
}

pub fn picture_path(
    document: Option<&Path>,
    pending: &[PendingPicture],
    target: &str,
) -> Option<PathBuf> {
    match resolve_picture_source(document, None, pending, target) {
        Some(ResolvedPicture::Local(path)) => Some(path),
        _ => None,
    }
}

fn relative_path_segments(document: &Path, target: &Path) -> Result<Option<Vec<String>>> {
    let base = document.parent().context("文档缺少父目录")?;
    let base_path = clean_path(base);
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
    if !matches!((base.peek(), target.peek()), (Some(a), Some(b)) if same_root(*a, *b)) {
        return Ok(None);
    }
    while matches!((base.peek(), target.peek()), (Some(a), Some(b)) if same_root(*a, *b)) {
        base.next();
        target.next();
    }
    let mut segments = Vec::new();
    segments.extend(base.map(|_| "..".to_owned()));
    segments.extend(target.map(|part| part.as_os_str().to_string_lossy().into_owned()));
    Ok(Some(segments))
}

fn encode_segment(segment: &str) -> String {
    if segment == ".." || segment == "." {
        return segment.to_owned();
    }
    let mut url = Url::parse("file:///").unwrap();
    url.path_segments_mut().unwrap().clear().push(segment);
    // 圆括号在 Markdown 链接中有语法含义，须保留对应的编码。
    url.path()[1..].replace('(', "%28").replace(')', "%29")
}

fn reference(document: &Path, target: &Path) -> Result<String> {
    let Some(segments) = relative_path_segments(document, target)? else {
        return original_reference(target);
    };
    let encoded: Vec<String> = segments.iter().map(|s| encode_segment(s)).collect();
    Ok(format!("./{}", encoded.join("/")))
}

/// 按用户的「图片语法偏好」格式化本地图片引用路径（仅用于图片，不影响普通文件链接）。
pub fn format_image_reference(
    document: Option<&Path>,
    target: &Path,
    settings: &ImageSettings,
) -> Result<String> {
    if !settings.prefer_relative_path {
        return original_reference(target);
    }
    let Some(doc) = document else {
        return original_reference(target);
    };
    let Some(segments) = relative_path_segments(doc, target)? else {
        return original_reference(target);
    };
    if segments.is_empty() {
        return original_reference(target);
    }
    let mapped: Vec<String> = if settings.auto_escape_url {
        segments.iter().map(|s| encode_segment(s)).collect()
    } else {
        segments
    };
    let joined = mapped.join("/");
    if settings.add_dot_slash && !joined.starts_with("../") && joined != ".." {
        Ok(format!("./{joined}"))
    } else {
        Ok(joined)
    }
}

/// 判断图片 URL / 路径在 CommonMark 行内语法中是否需要以 `<...>` 包裹。
pub fn image_destination_needs_angles(dest: &str) -> bool {
    dest.is_empty()
        || dest.chars().any(|ch| {
            ch.is_ascii_whitespace()
                || ch.is_ascii_control()
                || matches!(ch, '(' | ')' | '<' | '>' | '\\')
        })
}

/// 将图片目标地址格式化为行内 Markdown 目标片段（仅在需要时加 `<...>`）。
pub fn format_image_markdown_destination(dest: &str) -> String {
    if !image_destination_needs_angles(dest) {
        return dest.to_owned();
    }
    let mut escaped = String::with_capacity(dest.len() + 2);
    escaped.push('<');
    for ch in dest.chars() {
        if matches!(ch, '<' | '>' | '\\') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped.push('>');
    escaped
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

fn image_name(bytes: &[u8], extension: &str) -> String {
    let hash = hex_digest(bytes);
    format!("pumice-{hash}.{extension}")
}

fn hex_digest(bytes: &[u8]) -> String {
    digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn stage(
    store: &Store,
    bytes: &[u8],
    extension: &str,
    directory: String,
) -> Result<PendingPicture> {
    if extension.is_empty() || !extension.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        bail!("不支持该图片扩展名");
    }
    let name = image_name(bytes, &extension.to_ascii_lowercase());
    let staged_path = store.stage_picture(bytes, &name)?;
    Ok(PendingPicture {
        name,
        staged_path,
        directory,
    })
}

pub(crate) fn write_picture(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("图片路径缺少父目录")?;
    let write = || -> Result<()> {
        fs::create_dir_all(parent)?;
        match fs::read(path) {
            Ok(existing) if existing == bytes => return Ok(()),
            Ok(_) => bail!("同名图片内容不同"),
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err.into()),
            Err(_) => {}
        }
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        if let Err(error) = temp.persist_noclobber(path) {
            // 并发保存相同内容时，已经成功写入的副本可安全复用。
            if error.error.kind() != io::ErrorKind::AlreadyExists || fs::read(path)? != bytes {
                return Err(error.into());
            }
        }
        Ok(())
    };
    write().with_context(|| format!("无法写入图片 {}", path.display()))
}

pub fn prepare_pictures(
    source: &str,
    from: Option<&Path>,
    to: &Path,
    pending: &[PendingPicture],
    settings: &ImageSettings,
) -> Result<String> {
    if pending.is_empty() && from.is_none_or(|path| path == to) {
        return Ok(source.to_owned());
    }
    let pictures = Markdown::parse(source).pictures;
    let mut output = source.to_owned();
    for picture in pictures.iter().rev() {
        let item = pending.iter().find(|item| item.target() == picture.target);
        let (bytes, name, directory) = if let Some(item) = item {
            (
                fs::read(&item.staged_path).context("无法读取暂存图片")?,
                item.name.clone(),
                item.directory.clone(),
            )
        } else if let Some(original) = from
            .filter(|path| *path != to)
            .and_then(|path| picture_path(Some(path), &[], &picture.target))
        {
            let Some(name) = original.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            let Some((hash, extension)) = name
                .strip_prefix("pumice-")
                .and_then(|name| name.split_once('.'))
            else {
                continue;
            };
            if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                continue;
            }
            let bytes =
                fs::read(&original).with_context(|| format!("无法读取 {}", original.display()))?;
            if name != image_name(&bytes, extension) {
                continue;
            }
            let directory = settings
                .directory_for(source, true)
                .0
                .unwrap_or_else(|| DEFAULT_DIRECTORY.into());
            (bytes, name.to_owned(), directory)
        } else {
            continue;
        };
        let target = destination(to, &directory)?.join(name);
        write_picture(&target, &bytes)?;
        let replacement = format_image_reference(Some(to), &target, settings)?;
        let formatted = format_image_markdown_destination(&replacement);
        let current = &source[picture.range.clone()];
        if let Some((start_rel, end_rel)) = inline_destination_span(current, &picture.target) {
            let start = picture.range.start + start_rel;
            let end = picture.range.start + end_rel;
            output.replace_range(start..end, &formatted);
        } else {
            let alt = picture.alt.replace('\\', "\\\\").replace(']', "\\]");
            output.replace_range(picture.range.clone(), &format!("![{alt}]({formatted})"));
        }
    }
    Ok(output)
}

/// 在行内图片源码片段 `![alt](dest ...)` 中定位目标地址（含可选外层 `<...>`）的字节区间。
pub fn inline_destination_span(source: &str, target: &str) -> Option<(usize, usize)> {
    let mut depth = 0;
    let mut escaped = false;
    for (index, ch) in source.char_indices().skip(1) {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '[' => depth += 1,
            ']' => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
                if depth != 0 {
                    continue;
                }
                let after = source.get(index + 1..)?.strip_prefix('(')?.trim_start();
                if let Some(inner) = after.strip_prefix('<') {
                    if inner.starts_with(target) {
                        let start = source.len() - after.len();
                        let rest = inner.get(target.len()..)?;
                        let end = if rest.starts_with('>') {
                            start + 1 + target.len() + 1
                        } else {
                            start + 1 + target.len()
                        };
                        return Some((start, end));
                    }
                    return None;
                }
                if after.starts_with(target) {
                    let start = source.len() - after.len();
                    return Some((start, start + target.len()));
                }
                return None;
            }
            _ => {}
        }
    }
    None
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
        let p = PathBuf::from(trimmed);
        if !p.is_absolute() {
            return None;
        }
        clean_path(&p)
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

fn next_unique_file_path(target_dir: &Path, file_name: &str) -> PathBuf {
    let safe = sanitize_image_filename(file_name);
    let candidate = target_dir.join(&safe);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(&safe);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("image");
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty());
    let mut index = 1usize;
    loop {
        let name = match ext {
            Some(ext) => format!("{stem}-{index}.{ext}"),
            None => format!("{stem}-{index}"),
        };
        let next = target_dir.join(name);
        if !next.exists() {
            return next;
        }
        index += 1;
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    normalized_components_key(a) == normalized_components_key(b)
}

/// 将本地图片复制到指定目录（防重名覆盖），返回 `(目标绝对路径, 按偏好格式化的文档引用路径)`。
pub fn copy_local_image_to_dir(
    src: &Path,
    target_dir: &Path,
    doc_path: Option<&Path>,
    settings: &ImageSettings,
) -> Result<(PathBuf, String)> {
    fs::create_dir_all(target_dir)
        .with_context(|| format!("无法创建目标图片目录 {}", target_dir.display()))?;
    let file_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .context("源图片缺少有效文件名")?;
    let direct = target_dir.join(file_name);
    let dest = if same_path(src, &direct) {
        direct
    } else {
        let dest = next_unique_file_path(target_dir, file_name);
        fs::copy(src, &dest).with_context(|| {
            format!("无法复制图片 {} 到 {}", src.display(), dest.display())
        })?;
        dest
    };
    let reference = format_image_reference(doc_path, &dest, settings)?;
    Ok((dest, reference))
}

/// 将内存图片字节落盘到目标目录（供网络图片「复制到…」使用），返回 `(目标绝对路径, 文档引用路径)`。
pub fn save_bytes_image_to_dir(
    bytes: &[u8],
    file_name: &str,
    target_dir: &Path,
    doc_path: Option<&Path>,
    settings: &ImageSettings,
) -> Result<(PathBuf, String)> {
    fs::create_dir_all(target_dir)
        .with_context(|| format!("无法创建目标图片目录 {}", target_dir.display()))?;
    let dest = next_unique_file_path(target_dir, file_name);
    let mut temp = tempfile::NamedTempFile::new_in(target_dir)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(&dest)
        .map_err(|e| e.error)
        .with_context(|| format!("无法保存图片到 {}", dest.display()))?;
    let reference = format_image_reference(doc_path, &dest, settings)?;
    Ok((dest, reference))
}

/// 移动或重命名本地图片到指定目标文件路径（支持跨盘 copy + remove 回退），返回 `(目标绝对路径, 文档引用路径)`。
pub fn move_or_rename_image_to_path(
    src: &Path,
    dest: &Path,
    doc_path: Option<&Path>,
    settings: &ImageSettings,
) -> Result<(PathBuf, String)> {
    let parent = dest.parent().context("目标图片路径缺少父目录")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("无法创建目标目录 {}", parent.display()))?;
    if !same_path(src, dest) {
        if let Err(_rename_err) = fs::rename(src, dest) {
            fs::copy(src, dest).with_context(|| {
                format!("无法移动图片 {} 到 {}", src.display(), dest.display())
            })?;
            fs::remove_file(src).with_context(|| {
                format!("图片已复制到 {}，但删除原文件失败：{}", dest.display(), src.display())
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
    let reference = format_image_reference(doc_path, &clean_dest, settings)?;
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

        let (abs, label) = configured_image_target_dir(&settings, "# hello", Some(&doc_path)).unwrap();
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
            copy_local_image_to_dir(&src_file, &assets_dir, Some(&doc_path), &settings).unwrap();
        assert!(copied.exists());
        assert!(is_path_in_dir(&copied, &assets_dir));
        assert_eq!(rel, "./assets/pic.png");

        // 同名再次复制自动防覆盖递增。
        let (copied2, rel2) =
            copy_local_image_to_dir(&src_file, &assets_dir, Some(&doc_path), &settings).unwrap();
        assert_ne!(copied, copied2);
        assert_eq!(rel2, "./assets/pic-1.png");

        // 移动/重命名同步删除源文件并更新相对路径。
        let renamed_target = assets_dir.join("banner.png");
        let (moved, rel_moved) =
            move_or_rename_image_to_path(&copied2, &renamed_target, Some(&doc_path), &settings)
                .unwrap();
        assert!(moved.exists());
        assert!(!copied2.exists());
        assert_eq!(rel_moved, "./assets/banner.png");

        // 保存网络字节到目标目录。
        let (saved, rel_saved) =
            save_bytes_image_to_dir(b"web-img", "photo.jpg", &assets_dir, Some(&doc_path), &settings)
                .unwrap();
        assert!(saved.exists());
        assert_eq!(rel_saved, "./assets/photo.jpg");
    }

    #[test]
    fn data_uri_enforces_16mib_budget_before_allocating() {
        // 合法小 Base64 正常解码。
        let small = resolve_picture_source(None, None, &[], "data:image/png;base64,SGVsbG8=");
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
        assert_eq!(resolve_picture_source(None, None, &[], &huge_b64), None);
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
        assert_eq!(resolve_picture_source(None, None, &[], &huge_plain), None);
        assert_eq!(data_uri_mime(&huge_plain), Some("image/svg+xml"));
        assert_eq!(
            decode_data_uri_original("data:image/png,%00%FF"),
            Some(vec![0, 255])
        );
    }
}
