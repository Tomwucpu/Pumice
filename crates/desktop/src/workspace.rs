use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result};
use gpui::{prelude::*, *};
use pumice_storage::*;

use crate::{
    editor::{Editor, New, Open, Save, SaveAs, ToggleSource},
    field::Field,
    grid::GridState,
};

#[derive(Clone)]
enum Destination {
    New,
    Open(PathBuf),
    Close,
}

pub struct Workspace {
    pub editor: Editor,
    store: Option<Store>,
    settings: Settings,
    path: Option<PathBuf>,
    bom: bool,
    hash: Option<[u8; 32]>,
    pending: Vec<PendingPicture>,
    root: Option<PathBuf>,
    folders: BTreeMap<PathBuf, Option<Vec<Entry>>>,
    pub grid: GridState,
    show_outline: bool,
    show_sidebar: bool,
    show_settings: bool,
    path_field: Entity<Field>,
    notice: Option<String>,
    draft_timer: Option<Task<()>>,
    activation_check: Option<Task<()>>,
    modal: bool,
    closing: bool,
    conflict: bool,
}

impl Workspace {
    pub fn new(initial: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = Editor::new(cx);
        editor.focus.focus(window);
        let store = Store::local().ok();
        let settings = store
            .as_ref()
            .and_then(|store| store.settings().ok())
            .unwrap_or_default();
        let path_field = cx.new(|cx| Field::new(&settings.images.directory, cx));
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| {
                this.grid_commit(window, cx);
                if this.closing || !this.editor.doc.is_dirty() {
                    return true;
                }
                this.visit(Destination::Close, window, cx);
                false
            })
            .unwrap_or(true)
        });
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.check_disk(cx);
            }
        })
        .detach();
        let mut work = Self {
            editor,
            store,
            settings,
            path: None,
            bom: false,
            hash: None,
            pending: Vec::new(),
            root: None,
            folders: BTreeMap::new(),
            grid: GridState::default(),
            show_outline: true,
            show_sidebar: true,
            show_settings: false,
            path_field,
            notice: None,
            draft_timer: None,
            activation_check: None,
            modal: false,
            closing: false,
            conflict: false,
        };
        cx.on_next_frame(window, move |this, window, cx| {
            let draft = this
                .store
                .as_ref()
                .and_then(|store| store.draft().ok())
                .flatten();
            if let Some(draft) = draft {
                this.offer_recovery(draft, initial, window, cx);
            } else if let Some(path) = initial {
                this.open(path, window, cx);
            }
        });
        work.update_title(window);
        work
    }

    fn update_title(&mut self, window: &mut Window) {
        window.set_window_title(&format!("{} — Pumice", self.name()));
    }

    fn name(&self) -> String {
        self.path
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "未命名".into())
    }

    pub fn newline(&self) -> &'static str {
        let doc = &self.editor.doc;
        if doc.slice(doc.line_end(0)..doc.line_start(1)) == "\r\n" {
            "\r\n"
        } else {
            "\n"
        }
    }

    fn note(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.notice = Some(message.into());
        cx.notify();
    }

    fn open_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal {
            return;
        }
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Markdown", &["md", "markdown"])
            .pick_file()
        {
            self.visit(Destination::Open(path), window, cx);
        }
    }

    fn visit(&mut self, next: Destination, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal {
            return;
        }
        self.grid_commit(window, cx);
        if !self.editor.doc.is_dirty() {
            self.finish_visit(next, window, cx);
            return;
        }
        self.modal = true;
        let reply = window.prompt(
            PromptLevel::Warning,
            "保存对文档的修改？",
            Some(&self.name()),
            &["保存", "放弃", "取消"],
            cx,
        );
        cx.spawn_in(window, async move |weak, cx| {
            let answer = reply.await.ok();
            _ = weak.update_in(cx, |this, window, cx| {
                this.modal = false;
                match answer {
                    Some(0) if this.save(false, window, cx) => this.finish_visit(next, window, cx),
                    Some(1) => this.finish_visit(next, window, cx),
                    _ => {}
                }
            });
        })
        .detach();
    }

    fn finish_visit(&mut self, next: Destination, window: &mut Window, cx: &mut Context<Self>) {
        match next {
            Destination::Open(path) => self.open(path, window, cx),
            Destination::New => self.load(None, false, None, "", false, 0, window, cx),
            Destination::Close => {
                self.discard_draft();
                self.closing = true;
                window.remove_window();
            }
        }
    }

    fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let path = std::path::absolute(&path).unwrap_or(path);
        match read_document(&path) {
            Ok(file) => {
                self.add_recent(&path, cx);
                self.load(
                    Some(path),
                    file.bom,
                    Some(file.hash),
                    &file.source,
                    false,
                    0,
                    window,
                    cx,
                );
            }
            Err(error) => self.note(format!("{error:#}"), cx),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn load(
        &mut self,
        path: Option<PathBuf>,
        bom: bool,
        hash: Option<[u8; 32]>,
        source: &str,
        recovered: bool,
        caret: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !recovered {
            self.discard_draft();
        }
        self.path = path;
        self.bom = bom;
        self.hash = hash;
        self.conflict = false;
        self.notice = None;
        self.pending.clear();
        self.grid = GridState::default();
        self.editor.load(source, recovered, caret);
        self.editor.focus.focus(window);
        self.schedule_parse(cx);
        self.update_title(window);
        cx.notify();
    }

    fn save(&mut self, as_new: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.modal {
            return false;
        }
        self.grid_commit(window, cx);
        let target = if !as_new && self.path.is_some() {
            self.path.clone()
        } else {
            rfd::FileDialog::new()
                .add_filter("Markdown", &["md", "markdown"])
                .set_file_name(
                    self.path
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                        .unwrap_or("未命名.md"),
                )
                .save_file()
        };
        let Some(mut target) = target else {
            return false;
        };
        if target.extension().is_none() {
            target.set_extension("md");
        }
        let current = self.editor.doc.snapshot().to_string();
        let result = (|| -> Result<_> {
            let expected = if self.path.as_deref() == Some(&target) {
                self.hash
            } else {
                disk_hash(&target)?
            };
            if disk_hash(&target)? != expected {
                anyhow::bail!("磁盘文件已更改。请重新载入或另存为。");
            }
            let prepared = prepare_pictures(
                &current,
                self.path.as_deref(),
                &target,
                &self.pending,
                &self.settings.images,
            )?;
            let hash = write_document(&target, &prepared, self.bom, expected)?;
            Ok((prepared, hash))
        })();
        match result {
            Ok((prepared, hash)) => {
                if prepared != current {
                    // 保存后的路径替换也是一次可撤销的源文修改。
                    let caret = self.editor.selection.head;
                    self.replace(0..self.editor.doc.len(), &prepared, cx);
                    let mut caret = caret.min(prepared.len());
                    while !prepared.is_char_boundary(caret) {
                        caret -= 1;
                    }
                    self.jump(caret, window, cx);
                }
                self.path = Some(target.clone());
                self.hash = Some(hash);
                self.conflict = false;
                self.editor.doc.mark_saved();
                self.discard_draft();
                self.add_recent(&target, cx);
                self.update_title(window);
                self.note("已保存", cx);
                true
            }
            Err(error) => {
                self.check_disk(cx);
                self.note(format!("{error:#}"), cx);
                false
            }
        }
    }

    fn offer_recovery(
        &mut self,
        draft: Draft,
        initial: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.modal = true;
        let reply = window.prompt(
            PromptLevel::Info,
            "恢复上次未保存的草稿？",
            draft.path.as_deref().and_then(Path::to_str),
            &["恢复", "放弃"],
            cx,
        );
        cx.spawn_in(window, async move |weak, cx| {
            let answer = reply.await.ok();
            _ = weak.update_in(cx, |this, window, cx| {
                this.modal = false;
                if answer == Some(0) {
                    this.load(
                        draft.path,
                        draft.bom,
                        draft.disk_hash,
                        &draft.source,
                        true,
                        draft.caret,
                        window,
                        cx,
                    );
                    this.pending = draft.pictures;
                    this.check_disk(cx);
                } else if answer == Some(1) {
                    this.discard_draft();
                    if let Some(path) = initial {
                        this.open(path, window, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn discard_draft(&mut self) {
        self.draft_timer.take();
        if let Some(store) = &self.store {
            let _ = store.clear_draft();
        }
    }

    pub fn schedule_draft(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.store.clone() else {
            return;
        };
        self.draft_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(650))
                .await;
            // 在 UI 线程串行提交草稿，避免旧定时任务覆盖保存或切换后的状态。
            _ = weak.update(cx, |this, cx| {
                if !this.editor.doc.is_dirty() {
                    _ = store.clear_draft();
                    return;
                }
                let draft = Draft {
                    path: this.path.clone(),
                    bom: this.bom,
                    disk_hash: this.hash,
                    source: this.editor.doc.snapshot().to_string(),
                    pictures: this.pending.clone(),
                    caret: this.editor.selection.head,
                };
                if let Err(error) = store.save_draft(&draft) {
                    this.note(format!("无法保存恢复草稿：{error:#}"), cx);
                }
            });
        }));
    }

    fn check_disk(&mut self, cx: &mut Context<Self>) {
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
                if this.path.as_ref() == Some(&path)
                    && this.hash == expected
                    && let Ok(hash) = hash
                {
                    this.conflict = hash != expected;
                    cx.notify();
                }
            });
        }));
    }

    fn add_recent(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.settings.recent.retain(|item| item != path);
        self.settings.recent.insert(0, path.to_owned());
        self.settings.recent.truncate(10);
        self.persist_settings(cx);
    }

    fn persist_settings(&mut self, cx: &mut Context<Self>) {
        if let Some(store) = &self.store
            && let Err(error) = store.save_settings(&self.settings)
        {
            self.note(format!("无法保存设置：{error:#}"), cx);
        }
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = rfd::FileDialog::new().pick_folder() {
            self.folders.clear();
            self.root = Some(path.clone());
            self.folder(path, cx);
        }
    }

    fn folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.folders.remove(&path).is_some() {
            cx.notify();
            return;
        }
        self.folders.insert(path.clone(), None);
        let root = self.root.clone();
        cx.spawn(async move |weak, cx| {
            let directory = path.clone();
            let entries = cx
                .background_executor()
                .spawn(async move { list_directory(&directory) })
                .await;
            _ = weak.update(cx, |this, cx| {
                if this.root == root && matches!(this.folders.get(&path), Some(None)) {
                    match entries {
                        Ok(entries) => {
                            this.folders.insert(path, Some(entries));
                        }
                        Err(error) => {
                            this.folders.remove(&path);
                            this.note(format!("无法打开目录：{error:#}"), cx);
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn import_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_leave(window, cx);
        let path = rfd::FileDialog::new()
            .add_filter(
                "图片",
                &["png", "jpg", "jpeg", "webp", "gif", "bmp", "tiff", "ico"],
            )
            .pick_file();
        if let Some(path) = path {
            let result = self.insert_picture(Some(path), None, cx);
            if let Err(error) = result {
                self.note(format!("{error:#}"), cx);
            }
            self.editor.focus.focus(window);
        }
    }

    pub fn paste_image(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if let Err(error) = self.insert_picture(None, Some(bytes), cx) {
            self.note(format!("{error:#}"), cx);
        }
    }

    fn insert_picture(
        &mut self,
        path: Option<PathBuf>,
        bytes: Option<Vec<u8>>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let source = self.editor.doc.snapshot().to_string();
        let (directory, warning) = self.settings.images.directory_for(&source, path.is_none());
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
        self.insert(&format!("![图片](<{target}>)"), cx);
        if let Some(warning) = warning {
            self.note(warning, cx);
        }
        Ok(())
    }

    pub fn picture(&self, target: &str) -> Option<PathBuf> {
        picture_path(self.path.as_deref(), &self.pending, target)
    }

    fn image_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_commit(window, cx);
        if self.show_settings {
            let directory = self.path_field.read(cx).text().trim().to_owned();
            if self.settings.images.mode == ImageMode::Custom && directory.is_empty() {
                self.note("请输入自定义图片目录", cx);
                return;
            }
            self.settings.images.directory = directory;
            self.persist_settings(cx);
            self.editor.focus.focus(window);
        } else {
            self.path_field.update(cx, |field, cx| {
                field.set(&self.settings.images.directory, cx)
            });
        }
        self.show_settings = !self.show_settings;
        cx.notify();
    }

    fn settings_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.settings.images.mode;
        div()
            .w_full()
            .flex_1()
            .bg(white())
            .flex()
            .justify_center()
            .child(
                div()
                    .w(px(620.))
                    .max_w_full()
                    .p_10()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("图片设置"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(0x556772))
                            .child("选择导入和粘贴图片的保存位置。"),
                    )
                    .children(
                        [
                            (ImageMode::PerDocument, "每篇文档的资源目录"),
                            (ImageMode::SameDirectory, "与文档同目录"),
                            (ImageMode::Custom, "自定义目录"),
                            (ImageMode::Reference, "引用原图"),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(i, (mode, title))| {
                            command(
                                ("image-mode", i),
                                format!("{}  {title}", if mode == selected { "●" } else { "○" }),
                                cx,
                                move |this, _, cx| {
                                    this.settings.images.mode = mode;
                                    cx.notify();
                                },
                            )
                        }),
                    )
                    .when(selected == ImageMode::Custom, |panel| {
                        panel
                            .child(self.path_field.clone())
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(0x556772))
                                    .child("输入绝对路径或相对文档的目录，可使用 ${filename}。"),
                            )
                            .child(command(
                                "browse-image-folder",
                                "选择目录…",
                                cx,
                                |this, window, cx| {
                                    if let Some(path) = rfd::FileDialog::new().pick_folder() {
                                        this.path_field.update(cx, |field, cx| {
                                            field.set(&path.to_string_lossy(), cx)
                                        });
                                        this.path_field.read(cx).focus().focus(window);
                                    }
                                },
                            ))
                    })
                    .child(command(
                        "typora-override",
                        if self.settings.images.allow_typora {
                            "☑  允许文档指定图片目录"
                        } else {
                            "☐  允许文档指定图片目录"
                        },
                        cx,
                        |this, _, cx| {
                            this.settings.images.allow_typora = !this.settings.images.allow_typora;
                            cx.notify();
                        },
                    ))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(0x556772))
                            .child("启用后，读取文档头部的 typora-copy-images-to 本地相对路径。"),
                    )
                    .child(command(
                        "image-settings-done",
                        "完成",
                        cx,
                        Self::image_settings,
                    )),
            )
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = div()
            .id("side-scroll")
            .w(px(224.))
            .flex_shrink_0()
            .min_h_0()
            .overflow_y_scroll()
            .bg(rgb(0xf0f4f6))
            .border_r_1()
            .border_color(rgb(0xdbe4e9))
            .p_3()
            .text_sm()
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(command("outline", "大纲", cx, |this, _, cx| {
                        this.show_outline = true;
                        cx.notify();
                    }))
                    .child(command("files", "文件", cx, |this, _, cx| {
                        this.show_outline = false;
                        cx.notify();
                    })),
            );
        if self.show_outline {
            if let Some(analysis) = self.editor.analysis() {
                for (i, heading) in analysis.headings.iter().take(2000).enumerate() {
                    let offset = heading.range.start;
                    panel = panel.child(
                        command(
                            ("heading", i),
                            heading.title.clone(),
                            cx,
                            move |this, window, cx| this.jump(offset, window, cx),
                        )
                        .ml(px(f32::from(heading.level.saturating_sub(1)) * 9.))
                        .truncate(),
                    );
                }
                if analysis.headings.is_empty() {
                    panel = panel.child(
                        div()
                            .px_2()
                            .py_3()
                            .text_color(rgb(0x556772))
                            .child("此文档没有标题"),
                    );
                }
            }
        } else {
            panel = panel.child(
                div()
                    .flex()
                    .gap_2()
                    .child(command("folder", "打开文件夹", cx, |this, _, cx| {
                        this.choose_folder(cx)
                    }))
                    .child(command("refresh", "刷新", cx, |this, _, cx| {
                        if let Some(path) = this.root.clone() {
                            this.folders.clear();
                            this.folder(path, cx);
                        }
                    })),
            );
            if let Some(root) = &self.root {
                panel = self.tree(panel, root, 0, cx);
            } else {
                for (i, path) in self.settings.recent.iter().cloned().enumerate() {
                    let title = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    panel = panel.child(
                        command(("recent", i), title, cx, move |this, window, cx| {
                            this.visit(Destination::Open(path.clone()), window, cx)
                        })
                        .truncate(),
                    );
                }
            }
        }
        panel
    }

    fn tree(
        &self,
        mut panel: Stateful<Div>,
        folder: &Path,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        if depth > 64 {
            return panel;
        }
        if let Some(Some(entries)) = self.folders.get(folder) {
            for entry in entries {
                let path = entry.path.clone();
                let directory = entry.directory;
                let mut title = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                if directory {
                    title = format!(
                        "{}  {title}",
                        if self.folders.contains_key(&path) {
                            "▾"
                        } else {
                            "▸"
                        }
                    );
                }
                panel = panel.child(
                    command(
                        SharedString::from(path.to_string_lossy().into_owned()),
                        title,
                        cx,
                        move |this, window, cx| {
                            if directory {
                                this.folder(path.clone(), cx);
                            } else {
                                this.visit(Destination::Open(path.clone()), window, cx);
                            }
                        },
                    )
                    .ml(px(depth as f32 * 10.))
                    .truncate(),
                );
                if directory {
                    panel = self.tree(panel, &entry.path, depth + 1, cx);
                }
            }
        }
        panel
    }
}

pub fn command(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    cx: &mut Context<Workspace>,
    callback: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .min_w_0()
        .rounded_md()
        .px_2()
        .py_1()
        .cursor_pointer()
        .hover(|el| el.bg(rgb(0xe0eaf0)))
        .active(|el| el.bg(rgb(0xcbdfe9)))
        .on_click(cx.listener(move |this, _, window, cx| callback(this, window, cx)))
        .child(text.into())
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = (window.viewport_size().width - px(if self.show_sidebar { 284. } else { 60. }))
            .max(px(140.))
            .min(px(780.));
        div()
            .size_full()
            .flex()
            .flex_col()
            .font_family("Segoe UI")
            .bg(white())
            .text_color(rgb(0x202b32))
            .on_action(
                cx.listener(|this, _: &ToggleSource, window, cx| this.toggle_source(window, cx)),
            )
            .on_action(cx.listener(|this, _: &Save, window, cx| {
                this.save(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SaveAs, window, cx| {
                this.save(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Open, window, cx| this.open_dialog(window, cx)))
            .on_action(
                cx.listener(|this, _: &New, window, cx| this.visit(Destination::New, window, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .h(px(44.))
                    .px_3()
                    .gap_2()
                    .bg(rgb(0xf7f9fb))
                    .border_b_1()
                    .border_color(rgb(0xdbe4e9))
                    .text_sm()
                    .child(command("toggle-sidebar", "☰", cx, |this, _, cx| {
                        this.show_sidebar = !this.show_sidebar;
                        cx.notify();
                    }))
                    .child(command("new", "新建", cx, |this, window, cx| {
                        this.visit(Destination::New, window, cx)
                    }))
                    .child(command("open", "打开", cx, Self::open_dialog))
                    .child(command("save", "保存", cx, |this, window, cx| {
                        this.save(false, window, cx);
                    }))
                    .child(command("save-as", "另存为", cx, |this, window, cx| {
                        this.save(true, window, cx);
                    }))
                    .child(command("image", "插入图片", cx, Self::import_picture))
                    .child(div().flex_1().text_center().truncate().child(format!(
                        "{}{}",
                        self.name(),
                        if self.editor.doc.is_dirty() {
                            "  •"
                        } else {
                            ""
                        }
                    )))
                    .child(command(
                        "settings",
                        if self.show_settings {
                            "完成"
                        } else {
                            "设置"
                        },
                        cx,
                        Self::image_settings,
                    )),
            )
            .when(self.conflict, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .bg(rgb(0xffedcc))
                        .px_4()
                        .py_1()
                        .text_sm()
                        .child("磁盘文件已更改")
                        .child(command(
                            "reload-conflict",
                            "重新载入",
                            cx,
                            |this, window, cx| {
                                if let Some(path) = this.path.clone() {
                                    this.visit(Destination::Open(path), window, cx);
                                }
                            },
                        ))
                        .child(command(
                            "save-conflict",
                            "另存为",
                            cx,
                            |this, window, cx| {
                                this.save(true, window, cx);
                            },
                        )),
                )
            })
            .children(self.grid_toolbar(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .when(self.show_sidebar, |row| row.child(self.sidebar(cx)))
                    .child(if self.show_settings {
                        self.settings_view(cx).into_any_element()
                    } else {
                        self.editor_view(width, cx).into_any_element()
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .px_3()
                    .h(px(32.))
                    .text_sm()
                    .bg(rgb(0xf7f9fb))
                    .border_t_1()
                    .border_color(rgb(0xdbe4e9))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(0x556772))
                            .child(self.notice.clone().unwrap_or_default()),
                    )
                    .child(div().mr_2().text_color(rgb(0x556772)).child(format!(
                        "第 {} 行",
                        self.editor.doc.line_at(self.editor.selection.head) + 1
                    )))
                    .child(command(
                        "mode",
                        if self.editor.source {
                            "源码模式"
                        } else {
                            "实时模式"
                        },
                        cx,
                        Self::toggle_source,
                    )),
            )
    }
}
