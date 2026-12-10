use std::{
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail};
use pumice_core::Markdown;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::{Store, digest};

const DEFAULT_DIRECTORY: &str = "./${filename}.assets";

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub enum ImageMode {
    #[default]
    PerDocument,
    SameDirectory,
    Custom,
    Reference,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct ImageSettings {
    pub mode: ImageMode,
    pub directory: String,
    pub allow_typora: bool,
}

impl Default for ImageSettings {
    fn default() -> Self {
        Self {
            mode: ImageMode::PerDocument,
            directory: DEFAULT_DIRECTORY.into(),
            allow_typora: false,
        }
    }
}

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
            ImageMode::Custom => Some(self.directory.clone()),
            ImageMode::Reference if !from_clipboard => None,
            _ => Some(DEFAULT_DIRECTORY.into()),
        }
    }
}

fn typora_directory(source: &str) -> Result<Option<String>> {
    let mut lines = source.split_inclusive('\n');
    if lines.next().map(str::trim_end) != Some("---") {
        return Ok(None);
    }
    let mut yaml = String::new();
    let mut closed = false;
    for line in lines {
        if matches!(line.trim_end(), "---" | "...") {
            closed = true;
            break;
        }
        yaml.push_str(line);
    }
    if !closed || !yaml.contains("typora-copy-images-to") {
        return Ok(None);
    }
    let config: Typora =
        serde_saphyr::from_str(&yaml).context("Typora 图片目录所在的 YAML 无效")?;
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

/// 按文档头给出的本地根目录解析站点图片，保留 URL 的百分号解码规则。
pub fn typora_root_picture(document: &Path, yaml: &str, target: &str) -> Option<PathBuf> {
    #[derive(Deserialize)]
    struct Root {
        #[serde(rename = "typora-root-url")]
        path: String,
    }
    let relative = target.strip_prefix('/')?;
    if relative.starts_with('/') { return None; }
    let config: Root = serde_saphyr::from_str(yaml).ok()?;
    if config.path.is_empty() { return None; }
    let base = document.parent()?.join(config.path);
    let url = Url::from_directory_path(base).ok()?.join(&format!("./{relative}")).ok()?;
    url.to_file_path().ok()
}

pub fn picture_path(
    document: Option<&Path>,
    pending: &[PendingPicture],
    target: &str,
) -> Option<PathBuf> {
    if let Some(picture) = pending.iter().find(|item| item.target() == target) {
        return Some(picture.staged_path.clone());
    }
    match Url::parse(target) {
        Ok(url) if url.scheme() == "file" => url.to_file_path().ok(),
        Ok(_) => None,
        Err(url::ParseError::RelativeUrlWithoutBase) => {
            let directory = document?.parent()?;
            let base = Url::from_directory_path(directory).ok()?;
            base.join(target).ok()?.to_file_path().ok()
        }
        Err(_) => None,
    }
}

fn reference(document: &Path, target: &Path) -> Result<String> {
    let absolute = original_reference(target)?;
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
        return Ok(absolute);
    }
    while matches!((base.peek(), target.peek()), (Some(a), Some(b)) if same_root(*a, *b)) {
        base.next();
        target.next();
    }
    let mut segments = Vec::new();
    segments.extend(base.map(|_| "..".to_owned()));
    for part in target {
        let value = part.as_os_str().to_string_lossy();
        let mut url = Url::parse("file:///").unwrap();
        url.path_segments_mut().unwrap().clear().push(&value);
        // 圆括号在 Markdown 链接中有语法含义，须保留对应的编码。
        segments.push(url.path()[1..].replace('(', "%28").replace(')', "%29"));
    }
    Ok(format!("./{}", segments.join("/")))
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
        let replacement = reference(to, &target)?;
        let current = &source[picture.range.clone()];
        if let Some(offset) = inline_destination(current, &picture.target) {
            let start = picture.range.start + offset;
            output.replace_range(start..start + picture.target.len(), &replacement);
        } else {
            let alt = picture.alt.replace('\\', "\\\\").replace(']', "\\]");
            output.replace_range(picture.range.clone(), &format!("![{alt}](<{replacement}>)"));
        }
    }
    Ok(output)
}

fn inline_destination(source: &str, target: &str) -> Option<usize> {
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
                let destination = after.strip_prefix('<').unwrap_or(after);
                return destination
                    .starts_with(target)
                    .then_some(source.len() - destination.len());
            }
            _ => {}
        }
    }
    None
}
