//! 窗口外部拖放（`ExternalPaths`）的路径分类与 Markdown 链接生成。

use std::path::Path;

use anyhow::Result;
use pumice_storage::{is_supported_extension, relative_markdown_link};

const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "gif", "bmp", "tiff", "tif", "ico", "svg", "avif",
];

/// 外部拖入路径的业务分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DroppedKind {
    Folder,
    Markdown,
    Image,
    OtherFile,
}

/// 判断路径是否为常见图片扩展名。
pub fn is_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            IMAGE_EXTENSIONS
                .iter()
                .any(|item| ext.eq_ignore_ascii_case(item))
        })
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

/// 为拖入图片提取默认 alt 文案。
pub fn image_alt_text(path: &Path) -> String {
    let raw = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("图片");
    escape_link_label(raw)
}

#[cfg(test)]
mod tests {
    use std::{env, fs, path::PathBuf};

    use super::*;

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
            "[图 \\[1\\] (a).pdf](./sub/%E5%9B%BE%20[1]%20%28a%29.pdf)"
        );

        let up_link = format_markdown_link(Some(&doc), &parent_file).unwrap();
        assert_eq!(up_link, "[top.md](../top.md)");

        let unsaved_link = format_markdown_link(None, &parent_file).unwrap();
        assert!(unsaved_link.starts_with("[top.md](file:///"));

        let _ = fs::remove_dir_all(&base);
    }
}
