//! 文档会话、设置持久化、草稿自动恢复、磁盘冲突检测与图片暂存。

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result};
use gpui::{Context, Task};
use pumice_core::{EditOptions, MarkdownOptions};
use pumice_storage::{
    Draft, PendingPicture, Settings, Store, disk_hash, original_reference, prepare_pictures, stage,
    write_document,
};

use super::Workspace;

#[derive(Clone, Debug)]
pub enum Destination {
    New,
    Open(PathBuf),
    OpenAt(PathBuf, usize),
    Close,
}

pub struct DocumentSession {
    pub store: Option<Store>,
    pub settings: Settings,
    pub path: Option<PathBuf>,
    pub bom: bool,
    pub hash: Option<[u8; 32]>,
    pub pending: Vec<PendingPicture>,
    pub conflict: bool,
    pub modal: bool,
    pub closing: bool,
    pub saving: bool,
    pub notice: Option<String>,
    pub draft_timer: Option<Task<()>>,
    pub activation_check: Option<Task<()>>,
    pub open_seq: u64,
    pub open_task: Option<Task<()>>,
    pub settings_dirty: bool,
    pub settings_save_task: Option<Task<()>>,
    pub has_draft: bool,
}

impl DocumentSession {
    pub fn load_local() -> Self {
        let store = Store::local().ok();
        let settings = store
            .as_ref()
            .and_then(|s| s.settings().ok())
            .unwrap_or_default();
        Self {
            store,
            settings,
            path: None,
            bom: false,
            hash: None,
            pending: Vec::new(),
            conflict: false,
            modal: false,
            closing: false,
            saving: false,
            notice: None,
            draft_timer: None,
            activation_check: None,
            open_seq: 0,
            open_task: None,
            settings_dirty: false,
            settings_save_task: None,
            has_draft: false,
        }
    }

    pub fn display_name(&self) -> String {
        self.path
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "未命名".into())
    }

    pub fn markdown_options(&self) -> MarkdownOptions {
        MarkdownOptions {
            highlight: self.settings.markdown.enable_highlight,
            superscript: self.settings.markdown.enable_superscript,
            subscript: self.settings.markdown.enable_subscript,
            inline_math: self.settings.markdown.enable_inline_math,
        }
    }

    pub fn edit_options(&self) -> EditOptions {
        EditOptions {
            auto_pair_brackets: self.settings.markdown.auto_pair_brackets,
            auto_pair_markdown: self.settings.markdown.auto_pair_markdown,
            inline_math: self.settings.markdown.enable_inline_math,
            remap_cjk_punctuation: self.settings.markdown.remap_cjk_punctuation,
        }
    }

    pub fn persist_settings(&mut self) -> Result<()> {
        self.settings_save_task.take();
        self.settings_dirty = false;
        if let Some(store) = &self.store {
            store.save_settings(&self.settings)?;
        }
        Ok(())
    }

    /// 500ms 防抖并在后台线程异步保存设置，避免切文件时在主线程触发 `sync_all()` 阻塞。
    pub fn schedule_save_settings(&mut self, cx: &mut Context<Workspace>) {
        self.settings_dirty = true;
        let Some(store) = self.store.clone() else {
            return;
        };
        let snapshot = self.settings.clone();
        self.settings_save_task = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            let result = cx
                .background_executor()
                .spawn(async move { store.save_settings(&snapshot) })
                .await;
            _ = weak.update(cx, |this, cx| {
                this.session.settings_save_task = None;
                match result {
                    Ok(()) => this.session.settings_dirty = false,
                    Err(err) => this.note(format!("无法保存设置：{err:#}"), cx),
                }
            });
        }));
    }

    /// 窗口退出前同步刷盘尚未落盘的防抖设置。
    pub fn flush_settings(&mut self) {
        if self.settings_dirty {
            let _ = self.persist_settings();
        }
    }

    pub fn add_recent(&mut self, path: &Path, cx: &mut Context<Workspace>) {
        self.settings.recent.retain(|item| item != path);
        self.settings.recent.insert(0, path.to_owned());
        self.settings.recent.truncate(10);
        self.schedule_save_settings(cx);
    }

    pub fn discard_draft(&mut self, cx: &mut Context<Workspace>) {
        self.draft_timer.take();
        if !self.has_draft {
            return;
        }
        self.has_draft = false;
        if let Some(store) = self.store.clone() {
            cx.background_executor()
                .spawn(async move {
                    let _ = store.clear_draft();
                })
                .detach();
        }
    }

    pub fn schedule_draft(&mut self, cx: &mut Context<Workspace>) {
        let Some(store) = self.store.clone() else {
            return;
        };
        self.draft_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(650))
                .await;
            _ = weak.update(cx, |this, cx| {
                let (dirty, source, caret) = {
                    let ed = &this.editor.read(cx).editor;
                    (
                        ed.doc.is_dirty(),
                        ed.doc.snapshot().to_string(),
                        ed.selection.head,
                    )
                };
                if !dirty {
                    this.session.discard_draft(cx);
                    return;
                }
                let draft = Draft {
                    path: this.session.path.clone(),
                    bom: this.session.bom,
                    disk_hash: this.session.hash,
                    source,
                    pictures: this.session.pending.clone(),
                    caret,
                };
                if let Err(error) = store.save_draft(&draft) {
                    this.note(format!("无法保存恢复草稿：{error:#}"), cx);
                } else {
                    this.session.has_draft = true;
                }
            });
        }));
    }

    pub fn check_disk(&mut self, cx: &mut Context<Workspace>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let expected = self.hash;
        self.activation_check = Some(cx.spawn(async move |weak, cx| {
            let check = path.clone();
            let hash = cx
                .background_executor()
                .spawn(async move { disk_hash(&check) })
                .await;
            _ = weak.update(cx, |this, cx| {
                if this.session.path.as_ref() == Some(&path)
                    && this.session.hash == expected
                    && let Ok(hash) = hash
                {
                    this.session.conflict = hash != expected;
                    cx.notify();
                }
            });
        }));
    }

    pub fn save_snapshot(
        &self,
        current_text: &str,
        target: &Path,
    ) -> Result<(String, [u8; 32])> {
        let expected = if self.path.as_deref() == Some(target) {
            self.hash
        } else {
            disk_hash(target)?
        };
        if disk_hash(target)? != expected {
            anyhow::bail!("磁盘文件已更改。请重新载入或另存为。");
        }
        let prepared = prepare_pictures(
            current_text,
            self.path.as_deref(),
            target,
            &self.pending,
            &self.settings.images,
        )?;
        let hash = write_document(target, &prepared, self.bom, expected)?;
        Ok((prepared, hash))
    }

    pub fn prepare_picture_insert(
        &mut self,
        source: &str,
        path: Option<PathBuf>,
        bytes: Option<Vec<u8>>,
    ) -> Result<(String, Option<String>)> {
        let (directory, warning) = self.settings.images.directory_for(source, path.is_none());
        let target = match directory {
            None => original_reference(path.as_deref().context("缺少原图路径")?)?,
            Some(directory) => {
                let (image, extension) = if let Some(path) = &path {
                    (
                        fs::read(path).with_context(|| format!("无法读取 {}", path.display()))?,
                        path.extension()
                            .and_then(|v| v.to_str())
                            .context("图片没有文件扩展名")?,
                    )
                } else {
                    let decoded = image::load_from_memory(&bytes.context("剪贴板没有图片")?)?;
                    let mut encoded = std::io::Cursor::new(Vec::new());
                    decoded.write_to(&mut encoded, image::ImageFormat::Png)?;
                    (encoded.into_inner(), "png")
                };
                let picture = stage(
                    self.store.as_ref().context("本地图片暂存目录不可用")?,
                    &image,
                    extension,
                    directory,
                )?;
                let target = picture.target();
                if !self.pending.iter().any(|item| item.target() == target) {
                    self.pending.push(picture);
                }
                target
            }
        };
        Ok((target, warning))
    }
}
