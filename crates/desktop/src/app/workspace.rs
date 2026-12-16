//! 顶层应用编排壳 `Workspace`：组合独立特征实体并协调窗口焦点、快捷键、Esc 栈与弹窗仲裁。

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use gpui::{prelude::*, *};
use pumice_core::Selection;
use pumice_storage::{Appearance, Draft, SUPPORTED_EXTENSIONS, read_document};

use super::{
    content_footer::{
        ContentFooterProps, ContentFooterState, render_content_footer, render_word_count_popover,
    },
    files::{Destination, DocumentSession},
    find_bar::FindBarState,
    palette::{Command, PaletteState},
    titlebar::{TitlebarProps, render_titlebar},
    toast::ToastState,
};
use crate::features::{
    editor::{EditorEvent, EditorView, PrebuiltDocument, count_selection_stats},
    outline::{OutlineEvent, OutlineView},
    settings::{SettingsEvent, SettingsView},
    sidebar::{SidebarEvent, SidebarView},
    table,
};
use crate::ui::{
    actions::{
        Dismiss, Find, InsertPicture, New, Open, OpenFolder, PageDown, PageUp, Palette, Save,
        SaveAs, SearchFiles, ToggleSidebar, ToggleSource,
    },
    theme::{self, ActiveTheme, metrics},
};

pub struct Workspace {
    pub editor: Entity<EditorView>,
    pub sidebar: Entity<SidebarView>,
    editor_view: AnyView,
    sidebar_view: AnyView,
    pub outline: Entity<OutlineView>,
    pub settings_view: Entity<SettingsView>,
    pub session: DocumentSession,
    pub find: FindBarState,
    pub palette: PaletteState,
    pub content_footer: ContentFooterState,
    pub toast: ToastState,
    pub show_settings: bool,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(initial: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = DocumentSession::load_local();
        let resolved = theme::resolve_theme(session.settings.appearance, window);
        cx.set_global(resolved);

        let markdown_options = session.markdown_options();
        let edit_options = session.edit_options();
        let table_widths = session.settings.table_widths.clone();
        let sidebar_settings = session.settings.sidebar.clone();
        let recent_files = session.settings.recent.clone();
        let settings_snapshot = session.settings.clone();

        let outline = cx.new(|_| OutlineView::new());
        let sidebar = cx.new(|cx| {
            SidebarView::new(&sidebar_settings, &recent_files, outline.clone(), true, cx)
        });
        let editor =
            cx.new(|cx| EditorView::new(markdown_options, edit_options, table_widths, window, cx));
        let settings_view = cx.new(|cx| SettingsView::new(&settings_snapshot, cx));
        let editor_view = AnyView::from(editor.clone());
        let sidebar_view = AnyView::from(sidebar.clone());

        let initial_sidebar_w = sidebar.read(cx).state.width;
        editor.update(cx, |ed, _| {
            ed.set_sidebar_reserved_width(initial_sidebar_w);
        });

        let find = FindBarState::new(cx);
        let palette = PaletteState::new(cx);

        let mut subscriptions = vec![
            cx.subscribe_in(&outline, window, |this, _, event, window, cx| match event {
                OutlineEvent::JumpTo(offset) => {
                    this.editor
                        .update(cx, |ed, cx| ed.scroll_top_preserving_caret(*offset, window, cx));
                }
            }),
            cx.subscribe_in(&sidebar, window, |this, _, event, window, cx| match event {
                SidebarEvent::OpenFile(path) => {
                    this.visit(Destination::Open(path.clone()), window, cx);
                }
                SidebarEvent::OpenFileAt { path, offset } => {
                    this.visit(Destination::OpenAt(path.clone(), *offset), window, cx);
                }
                SidebarEvent::NewDocument => {
                    this.visit(Destination::New, window, cx);
                }
                SidebarEvent::SettingsChanged(next_sidebar) => {
                    this.session.settings.sidebar = next_sidebar.clone();
                    this.settings_view.update(cx, |sv, cx| {
                        sv.sync_sidebar(next_sidebar, cx);
                    });
                    if let Err(err) = this.session.persist_settings() {
                        this.note(format!("无法保存设置：{err:#}"), cx);
                    }
                    let w = if this.sidebar.read(cx).visible && !this.show_settings {
                        this.sidebar.read(cx).state.width
                    } else {
                        0.0
                    };
                    this.editor.update(cx, |ed, _| ed.set_sidebar_reserved_width(w));
                }
                SidebarEvent::FileRenamed { from, to, is_dir } => {
                    let updated = if let Some(current) = &this.session.path {
                        if *is_dir {
                            current.strip_prefix(from).ok().map(|rel| to.join(rel))
                        } else if current == from {
                            Some(to.clone())
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(next_path) = updated {
                        this.session.path = Some(next_path.clone());
                        this.editor.update(cx, |ed, cx| {
                            ed.set_document_path(Some(next_path), cx);
                        });
                        this.update_title(window);
                    }
                }
                SidebarEvent::FileTrashed(trashed) => {
                    if this.session.path.as_ref().is_some_and(|p| p.starts_with(trashed)) {
                        this.session.path = None;
                        this.editor.update(cx, |ed, cx| {
                            ed.set_document_path(None, cx);
                        });
                        this.update_title(window);
                    }
                }
                SidebarEvent::Toast(msg) => this.toast.show(msg.clone(), cx),
                SidebarEvent::Notice(msg) => this.note(msg.clone(), cx),
                SidebarEvent::FocusEditor => {
                    this.editor.read(cx).focus_view(window);
                }
            }),
            cx.subscribe_in(&editor, window, |this, _, event, window, cx| match event {
                EditorEvent::OutlineChanged(entries) => {
                    this.outline.update(cx, |o, cx| o.sync(entries.clone(), cx));
                }
                EditorEvent::TopOffsetChanged(offset) => {
                    this.outline
                        .update(cx, |o, cx| o.set_active_offset(*offset, cx));
                }
                EditorEvent::DocEdited => {
                    this.session.schedule_draft(cx);
                    this.refresh_find(false, false, cx);
                }
                EditorEvent::Interacted => {
                    this.outline.update(cx, |o, cx| o.clear_selection(cx));
                }
                EditorEvent::PasteImage(bytes) => {
                    this.paste_image(bytes.clone(), cx);
                }
                EditorEvent::TableWidthsChanged { key, widths } => {
                    this.session.settings.table_widths.insert(key.clone(), widths.clone());
                    if let Err(err) = this.session.persist_settings() {
                        this.note(format!("无法保存设置：{err:#}"), cx);
                    }
                }
                EditorEvent::SourceToggled => {
                    let _ = window;
                    cx.notify();
                }
            }),
            cx.subscribe_in(&settings_view, window, |this, _, event, window, cx| match event {
                SettingsEvent::Close => {
                    this.close_settings(window, cx);
                }
                SettingsEvent::SidebarChanged(sidebar_cfg) => {
                    this.session.settings.sidebar = sidebar_cfg.clone();
                    this.sidebar.update(cx, |sb, cx| sb.sync_settings(sidebar_cfg, cx));
                    if let Err(err) = this.session.persist_settings() {
                        this.note(format!("无法保存设置：{err:#}"), cx);
                    }
                }
                SettingsEvent::ImagesChanged(images_cfg) => {
                    this.session.settings.images = images_cfg.clone();
                    if let Err(err) = this.session.persist_settings() {
                        this.note(format!("无法保存设置：{err:#}"), cx);
                    }
                }
                SettingsEvent::MarkdownChanged(md_cfg) => {
                    this.session.settings.markdown = md_cfg.clone();
                    let opts = this.session.markdown_options();
                    let edit_opts = this.session.edit_options();
                    this.editor
                        .update(cx, |ed, cx| ed.apply_markdown_settings(opts, edit_opts, cx));
                    if let Err(err) = this.session.persist_settings() {
                        this.note(format!("无法保存设置：{err:#}"), cx);
                    }
                }
                SettingsEvent::Notice(msg) => this.note(msg.clone(), cx),
            }),
        ];

        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| {
                this.editor.update(cx, |ed, cx| table::grid_commit(ed, window, cx));
                let dirty = this.editor.read(cx).editor.doc.is_dirty();
                if this.session.closing || !dirty {
                    this.session.flush_settings();
                    return true;
                }
                this.visit(Destination::Close, window, cx);
                false
            })
            .unwrap_or(true)
        });

        subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.session.check_disk(cx);
            } else {
                crate::ui::dismiss_tooltip(cx);
            }
        }));

        subscriptions.push(cx.observe_window_appearance(window, |this, window, cx| {
            if this.session.settings.appearance == Appearance::System {
                let next = theme::resolve_theme(Appearance::System, window);
                this.apply_theme(next, cx);
            }
        }));

        cx.on_next_frame(window, move |this, window, cx| {
            let draft = this
                .session
                .store
                .as_ref()
                .and_then(|store| store.draft().ok())
                .flatten();
            if let Some(draft) = draft {
                this.session.has_draft = true;
                this.offer_recovery(draft, initial, window, cx);
            } else if let Some(path) = initial {
                this.open(path, window, cx);
            } else {
                this.load(
                    None,
                    false,
                    None,
                    super::welcome::SAMPLE,
                    false,
                    0,
                    window,
                    cx,
                );
            }
        });

        let work = Self {
            editor,
            sidebar,
            editor_view,
            sidebar_view,
            outline,
            settings_view,
            session,
            find,
            palette,
            content_footer: ContentFooterState::default(),
            toast: ToastState::default(),
            show_settings: false,
            _subscriptions: subscriptions,
        };
        work.update_title(window);
        work
    }

    pub fn update_title(&self, window: &mut Window) {
        window.set_window_title(&format!("{} — Pumice", self.session.display_name()));
    }

    pub fn note(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        let message = message.into();
        self.session.notice = Some(message.clone());
        self.toast.show(message, cx);
    }

    pub fn apply_theme(&mut self, next: theme::Theme, cx: &mut Context<Self>) {
        cx.set_global(next);
        self.editor.update(cx, |ed, cx| ed.clear_render_cache(cx));
        cx.refresh_windows();
        cx.notify();
    }

    pub fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        let appearance = if cx.theme().dark {
            Appearance::Light
        } else {
            Appearance::Dark
        };
        self.session.settings.appearance = appearance;
        if let Err(err) = self.session.persist_settings() {
            self.note(format!("无法保存设置：{err:#}"), cx);
        }
        let resolved = match appearance {
            Appearance::Dark => theme::dark(),
            _ => theme::light(),
        };
        self.apply_theme(resolved, cx);
    }

    pub fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_settings {
            self.close_settings(window, cx);
            if !self.sidebar.read(cx).visible {
                self.sidebar.update(cx, |s, cx| s.toggle_visible(cx));
            }
        } else {
            self.sidebar.update(cx, |s, cx| s.toggle_visible(cx));
        }
        self.sync_overlay_blocks(cx);
        cx.notify();
    }

    pub fn toggle_source_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_settings {
            self.close_settings(window, cx);
        }
        self.editor.update(cx, |ed, cx| ed.toggle_source(window, cx));
    }

    pub fn open_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.modal {
            return;
        }
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Markdown 与文本文件", SUPPORTED_EXTENSIONS)
            .add_filter("所有文件", &["*"])
            .pick_file()
        {
            self.visit(Destination::Open(path), window, cx);
        }
    }

    pub fn visit(&mut self, next: Destination, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.modal {
            return;
        }
        self.editor.update(cx, |ed, cx| table::grid_commit(ed, window, cx));
        if !self.editor.read(cx).editor.doc.is_dirty() {
            self.finish_visit(next, window, cx);
            return;
        }
        self.session.modal = true;
        let reply = window.prompt(
            PromptLevel::Warning,
            "保存对文档的修改？",
            Some(&self.session.display_name()),
            &["保存", "放弃", "取消"],
            cx,
        );
        cx.spawn_in(window, async move |weak, cx| {
            let answer = reply.await.ok();
            _ = weak.update_in(cx, |this, window, cx| {
                this.session.modal = false;
                match answer {
                    Some(0) => this.save(false, Some(next), window, cx),
                    Some(1) => this.finish_visit(next, window, cx),
                    _ => {}
                }
            });
        })
        .detach();
    }

    fn finish_visit(&mut self, next: Destination, window: &mut Window, cx: &mut Context<Self>) {
        match next {
            Destination::Open(path) => self.open_at(path, None, window, cx),
            Destination::OpenAt(path, offset) => self.open_at(path, Some(offset), window, cx),
            Destination::New => self.load(None, false, None, "", false, 0, window, cx),
            Destination::Close => {
                self.session.open_seq += 1;
                self.session.open_task = None;
                self.session.discard_draft(cx);
                self.session.flush_settings();
                self.session.closing = true;
                window.remove_window();
            }
        }
    }

    fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.open_at(path, None, window, cx);
    }

    fn open_at(
        &mut self,
        path: PathBuf,
        caret: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = std::path::absolute(&path).unwrap_or(path);
        // 重复点击当前已打开且无未保存改动的文件时直接短路，避免无谓重读与重排。
        if self.session.open_task.is_none()
            && self.session.path.as_deref() == Some(path.as_path())
            && !self.editor.read(cx).editor.doc.is_dirty()
        {
            if let Some(offset) = caret {
                self.editor.update(cx, |ed, cx| ed.jump_top(offset, window, cx));
            }
            return;
        }

        // 递增打开序号实现 Latest-wins：快速连点时自动取消并丢弃前序未完成任务。
        self.session.open_seq += 1;
        let seq = self.session.open_seq;
        let options = self.session.markdown_options();

        // 点击瞬间立刻更新侧边栏高亮，编辑器在新文档就绪前保持旧画面不白屏。
        let recent = self.session.settings.recent.clone();
        self.sidebar
            .update(cx, |sb, cx| sb.set_active_file(Some(path.clone()), recent, cx));

        let read_path = path.clone();
        self.session.open_task = Some(cx.spawn_in(window, async move |weak, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let file = read_document(&read_path)?;
                    let prebuilt = PrebuiltDocument::build(&file.source, options);
                    anyhow::Ok((file.bom, file.hash, prebuilt))
                })
                .await;
            _ = weak.update_in(cx, |this, window, cx| {
                if this.session.open_seq != seq {
                    return;
                }
                this.session.open_task = None;
                match loaded {
                    Ok((bom, hash, prebuilt)) => {
                        this.session.add_recent(&path, cx);
                        this.apply_prebuilt_load(
                            path.clone(),
                            bom,
                            hash,
                            prebuilt,
                            caret.unwrap_or(0),
                            window,
                            cx,
                        );
                        let has_root = this.sidebar.read(cx).state.root.is_some();
                        if !has_root
                            && let Some(parent) = path.parent()
                        {
                            this.sidebar.update(cx, |sb, cx| {
                                sb.mount_folder(parent.to_path_buf(), true, cx)
                            });
                        }
                    }
                    Err(error) => {
                        let fallback_path = this.session.path.clone();
                        let recent = this.session.settings.recent.clone();
                        this.sidebar.update(cx, |sb, cx| {
                            sb.set_active_file(fallback_path, recent, cx);
                        });
                        this.note(format!("{error:#}"), cx);
                    }
                }
            });
        }));
    }

    /// 将后台线程预构建完成的文档直接移交给编辑器，主线程零同步解析。
    #[allow(clippy::too_many_arguments)]
    fn apply_prebuilt_load(
        &mut self,
        path: PathBuf,
        bom: bool,
        hash: [u8; 32],
        prebuilt: PrebuiltDocument,
        caret: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session.discard_draft(cx);
        self.session.path = Some(path.clone());
        self.session.bom = bom;
        self.session.hash = Some(hash);
        self.session.conflict = false;
        self.session.notice = None;
        self.toast.clear();
        self.session.pending.clear();

        self.outline.update(cx, |o, cx| o.prepare_reset(cx));
        self.find.reset(cx);
        self.content_footer.close_word_count(cx);
        let recent = self.session.settings.recent.clone();
        self.sidebar
            .update(cx, |sb, cx| sb.set_active_file(Some(path.clone()), recent, cx));
        let pending = self.session.pending.clone();
        self.editor.update(cx, |ed, cx| {
            ed.load_prebuilt_document(Some(path), pending, prebuilt, caret, window, cx);
        });
        self.update_title(window);
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn load(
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
        self.session.open_seq += 1;
        self.session.open_task = None;
        if !recovered {
            self.session.discard_draft(cx);
        }
        self.session.path = path.clone();
        self.session.bom = bom;
        self.session.hash = hash;
        self.session.conflict = false;
        self.session.notice = None;
        self.toast.clear();
        self.session.pending.clear();

        self.outline.update(cx, |o, cx| o.prepare_reset(cx));
        self.find.reset(cx);
        self.content_footer.close_word_count(cx);
        let recent = self.session.settings.recent.clone();
        self.sidebar
            .update(cx, |sb, cx| sb.set_active_file(path.clone(), recent, cx));
        let pending = self.session.pending.clone();
        self.editor.update(cx, |ed, cx| {
            ed.load_document(path, pending, source, recovered, caret, window, cx);
        });
        self.update_title(window);
        cx.notify();
    }

    pub fn save(
        &mut self,
        as_new: bool,
        next: Option<Destination>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.modal {
            return;
        }
        self.editor.update(cx, |ed, cx| table::grid_commit(ed, window, cx));
        if !as_new && let Some(path) = self.session.path.clone() {
            if self.save_to(path, window, cx)
                && let Some(next) = next
            {
                self.finish_visit(next, window, cx);
            }
            return;
        }
        self.session.modal = true;
        let dialog = rfd::AsyncFileDialog::new()
            .set_parent(window)
            .add_filter("Markdown", &["md", "markdown"])
            .set_file_name(
                self.session
                    .path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("未命名.md"),
            );
        cx.spawn_in(window, async move |weak, cx| {
            let target = dialog.save_file().await;
            _ = weak.update_in(cx, |this, window, cx| {
                this.session.modal = false;
                if let Some(target) = target
                    && this.save_to(target.path().to_path_buf(), window, cx)
                    && let Some(next) = next
                {
                    this.finish_visit(next, window, cx);
                }
            });
        })
        .detach();
    }

    fn save_to(&mut self, mut target: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if target.extension().is_none() {
            target.set_extension("md");
        }
        self.session.saving = true;
        cx.notify();
        let current = self.editor.read(cx).editor.doc.snapshot().to_string();
        let result = self.session.save_snapshot(&current, &target);

        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(420))
                .await;
            _ = weak.update(cx, |this, cx| {
                this.session.saving = false;
                cx.notify();
            });
        })
        .detach();

        match result {
            Ok((prepared, hash)) => {
                if prepared != current {
                    self.editor.update(cx, |ed, cx| {
                        let caret = ed.editor.selection.head;
                        let len = ed.editor.doc.len();
                        ed.replace(0..len, &prepared, cx);
                        let mut caret = caret.min(prepared.len());
                        while !prepared.is_char_boundary(caret) {
                            caret -= 1;
                        }
                        ed.jump(caret, window, cx);
                    });
                }
                self.session.path = Some(target.clone());
                self.session.hash = Some(hash);
                self.session.conflict = false;
                self.editor.update(cx, |ed, cx| {
                    ed.editor.doc.mark_saved();
                    ed.set_document_path(Some(target.clone()), cx);
                });
                self.session.discard_draft(cx);
                self.session.add_recent(&target, cx);
                self.update_title(window);
                self.session.notice = None;
                let recent = self.session.settings.recent.clone();
                self.sidebar.update(cx, |sb, cx| {
                    sb.set_active_file(Some(target.clone()), recent, cx);
                    if sb.state.root.as_ref().is_some_and(|root| target.starts_with(root)) {
                        sb.refresh(cx);
                        sb.reveal_in_tree(&target, cx);
                    }
                });
                self.toast.show("已保存", cx);
                true
            }
            Err(error) => {
                self.session.check_disk(cx);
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
        self.session.modal = true;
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
                this.session.modal = false;
                if answer == Some(0) {
                    let pending = draft.pictures.clone();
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
                    this.session.pending = pending.clone();
                    this.editor
                        .update(cx, |ed, cx| ed.set_pending_pictures(pending, cx));
                    this.session.check_disk(cx);
                } else if answer == Some(1) {
                    this.session.discard_draft(cx);
                    if let Some(path) = initial {
                        this.open(path, window, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn import_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |ed, cx| table::grid_leave(ed, window, cx));
        let path = rfd::FileDialog::new()
            .add_filter(
                "图片",
                &["png", "jpg", "jpeg", "webp", "gif", "bmp", "tiff", "ico"],
            )
            .pick_file();
        if let Some(path) = path {
            let source = self.editor.read(cx).editor.doc.snapshot().to_string();
            match self.session.prepare_picture_insert(&source, Some(path), None) {
                Ok((target, warning)) => {
                    let pending = self.session.pending.clone();
                    self.editor.update(cx, |ed, cx| {
                        ed.set_pending_pictures(pending, cx);
                        ed.insert(&format!("![图片](<{target}>)"), cx);
                    });
                    if let Some(warning) = warning {
                        self.note(warning, cx);
                    }
                }
                Err(error) => self.note(format!("{error:#}"), cx),
            }
            self.editor.read(cx).focus_view(window);
        }
    }

    pub fn paste_image(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        let source = self.editor.read(cx).editor.doc.snapshot().to_string();
        match self.session.prepare_picture_insert(&source, None, Some(bytes)) {
            Ok((target, warning)) => {
                let pending = self.session.pending.clone();
                self.editor.update(cx, |ed, cx| {
                    ed.set_pending_pictures(pending, cx);
                    ed.insert(&format!("![图片](<{target}>)"), cx);
                });
                if let Some(warning) = warning {
                    self.note(warning, cx);
                }
            }
            Err(error) => self.note(format!("{error:#}"), cx),
        }
    }

    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_settings {
            return;
        }
        self.editor.update(cx, |ed, cx| table::grid_commit(ed, window, cx));
        self.close_find(window, cx);
        self.close_palette(window, cx);
        self.content_footer.close_word_count(cx);
        self.sidebar.update(cx, |sb, cx| sb.dismiss_menu(cx));
        let snapshot = self.session.settings.clone();
        self.settings_view
            .update(cx, |sv, cx| sv.open(&snapshot, cx));
        self.show_settings = true;
        self.sync_overlay_blocks(cx);
        cx.notify();
    }

    pub fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.show_settings {
            return;
        }
        self.show_settings = false;
        self.sync_overlay_blocks(cx);
        self.editor.read(cx).focus_view(window);
        cx.notify();
    }

    pub fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_settings {
            if self.settings_view.update(cx, |sv, cx| sv.try_close(cx)) {
                self.close_settings(window, cx);
            }
        } else {
            self.open_settings(window, cx);
        }
    }

    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 1-2. 侧栏上下文菜单与底部上拉菜单
        if self.sidebar.update(cx, |sb, cx| sb.dismiss_menu(cx)) {
            return;
        }
        // 3-4. 设置页内的 glob 弹窗 / 下拉框，以及设置页本身
        if self.show_settings {
            if self
                .settings_view
                .update(cx, |sv, cx| sv.dismiss_overlay_or_close(cx))
            {
                return;
            }
        }
        // 5. 侧栏行内新建/重命名
        if self.sidebar.update(cx, |sb, cx| sb.dismiss_inline_edit(cx)) {
            self.editor.read(cx).focus_view(window);
            return;
        }
        // 6. 命令面板
        if self.palette.open {
            self.close_palette(window, cx);
            return;
        }
        // 7. 内容区字数统计浮层
        if self.content_footer.close_word_count(cx) {
            return;
        }
        // 8. 查找条
        if self.find.open {
            self.close_find(window, cx);
            return;
        }
        // 8. 侧栏跨文件搜索
        if self.sidebar.update(cx, |sb, cx| sb.dismiss_search(cx)) {
            self.editor.read(cx).focus_view(window);
            return;
        }
        // 9. 关闭设置页（若停留在子页且未被第 3 步关闭）
        if self.show_settings && self.settings_view.update(cx, |sv, cx| sv.try_close(cx)) {
            self.close_settings(window, cx);
            return;
        }
        // 10-12. 表格选区/拖拽 -> 代码块语言编辑 -> IME 组合态
        self.editor.update(cx, |ed, cx| {
            let _ = ed.handle_esc_layer(window, cx);
        });
    }

    pub fn submit_or_step_find(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.find.field.read(cx).text();
        if input.is_empty() {
            self.find.clear_results();
            self.editor.update(cx, |ed, cx| {
                ed.editor.hits.clear();
                ed.editor.hit = None;
                cx.notify();
            });
            cx.notify();
            return;
        }
        if self.find.submitted_query.as_deref() != Some(input.as_str()) {
            self.find.submitted_query = Some(input);
            self.refresh_find(true, true, cx);
        } else {
            self.find_step(forward, window, cx);
        }
    }

    pub fn rerun_find_if_submitted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find.field.read(cx).focus().focus(window);
        if self.find.submitted_query.is_some() {
            self.refresh_find(true, true, cx);
        } else {
            cx.notify();
        }
    }

    pub fn refresh_find(&mut self, force: bool, reveal_hit: bool, cx: &mut Context<Self>) {
        let computed = {
            let ed = self.editor.read(cx);
            self.find
                .recompute(&ed.editor.doc, ed.editor.source, ed.editor.analysis(), force)
        };
        if let Some((hits, active, first_offset)) = computed {
            self.editor.update(cx, |ed, cx| {
                ed.editor.hits = hits;
                ed.editor.hit = active;
                if reveal_hit && let Some(off) = first_offset {
                    ed.editor.reveal(off);
                }
                cx.notify();
            });
            cx.notify();
        }
    }

    pub fn find_step(&mut self, forward: bool, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some((hit_ix, offset)) = self.find.step(forward) {
            self.editor.update(cx, |ed, cx| {
                ed.editor.hit = Some(hit_ix);
                ed.editor.reveal(offset);
                cx.notify();
            });
            cx.notify();
        }
    }

    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_settings {
            return;
        }
        self.content_footer.close_word_count(cx);
        self.find.open(window, cx);
        self.refresh_find(false, false, cx);
        cx.notify();
    }

    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find.close(cx) {
            return;
        }
        self.editor.update(cx, |ed, cx| {
            ed.editor.hits.clear();
            ed.editor.hit = None;
            ed.focus_view(window);
            cx.notify();
        });
        cx.notify();
    }

    pub fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.content_footer.close_word_count(cx);
        self.palette.open(window, cx);
        self.sync_overlay_blocks(cx);
        cx.notify();
    }

    pub fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.close(cx) {
            self.sync_overlay_blocks(cx);
            self.editor.read(cx).focus_view(window);
            cx.notify();
        }
    }

    pub fn run_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.palette.filtered_items(cx);
        let Some((cmd, _, _)) = items.get(self.palette.cursor).copied() else {
            return;
        };
        self.execute_command(cmd, window, cx);
    }

    pub fn execute_command(&mut self, cmd: Command, window: &mut Window, cx: &mut Context<Self>) {
        self.close_palette(window, cx);
        match cmd {
            Command::New => self.visit(Destination::New, window, cx),
            Command::Open => self.open_dialog(window, cx),
            Command::OpenFolder => self.sidebar.update(cx, |sb, cx| sb.choose_folder_dialog(cx)),
            Command::Save => self.save(false, None, window, cx),
            Command::SaveAs => self.save(true, None, window, cx),
            Command::Find => self.open_find(window, cx),
            Command::SearchFiles => {
                if self.show_settings {
                    self.close_settings(window, cx);
                }
                self.sidebar.update(cx, |sb, cx| sb.open_search(window, cx));
                self.sync_overlay_blocks(cx);
            }
            Command::Source => self.toggle_source_mode(window, cx),
            Command::Sidebar => self.toggle_sidebar(window, cx),
            Command::ToggleView => self.sidebar.update(cx, |sb, cx| sb.toggle_view_mode(cx)),
            Command::Theme => self.toggle_theme(cx),
            Command::Settings => self.open_settings(window, cx),
            Command::Picture => self.import_picture(window, cx),
            Command::Format(fmt) => self.editor.update(cx, |ed, cx| ed.apply_format(fmt, cx)),
            Command::CopyPlain => self.editor.update(cx, |ed, cx| ed.copy_plain(cx)),
            Command::FrontMatter => {
                self.editor.update(cx, |ed, cx| ed.insert_front_matter(window, cx));
            }
            Command::MathBlock => {
                self.editor.update(cx, |editor, cx| {
                    editor.editor.focus.focus(window);
                    editor.insert_math_block(None, cx);
                });
            }
            Command::CodeBlock => {
                self.editor.update(cx, |ed, cx| ed.insert_code_block(window, cx));
            }
            Command::TableSource => {
                self.editor.update(cx, |ed, cx| table::grid_toggle_source(ed, window, cx));
            }
        }
    }

    fn sync_overlay_blocks(&mut self, cx: &mut Context<Self>) {
        let sb_visible = self.sidebar.read(cx).visible;
        let sb_width = if sb_visible && !self.show_settings {
            self.sidebar.read(cx).state.width
        } else {
            0.0
        };
        let blocked = self.show_settings || self.palette.open;
        self.editor.update(cx, |ed, cx| {
            ed.set_sidebar_reserved_width(sb_width);
            ed.set_overlay_blocked(blocked, cx);
        });
    }

    fn handle_page_scroll(&mut self, direction: f32, cx: &mut Context<Self>) {
        if self.palette.open {
            if self.palette.scroll.page_scroll(direction) {
                cx.notify();
            }
            return;
        }
        if self.show_settings {
            self.settings_view
                .update(cx, |sv, cx| sv.page_scroll(direction, cx));
            return;
        }
        if self.sidebar.read(cx).state.overlay_open() {
            return;
        }
        self.editor
            .update(cx, |ed, cx| ed.page_scroll(direction, cx));
    }

    fn finish_pointer_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |sb, cx| {
            sb.handle_resize_up(cx);
        });
        self.editor
            .update(cx, |ed, cx| ed.handle_mouse_up(window, cx));
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.palette.open {
            self.palette.scroll.advance(window);
        }
        let theme = *cx.theme();
        let entity = cx.entity().clone();

        let (doc_dirty, stats, lines, selection_stats, source_mode) = {
            let ed = self.editor.read(cx);
            (
                ed.editor.doc.is_dirty(),
                ed.editor.stats,
                ed.editor.doc.line_count(),
                count_selection_stats(
                    &ed.editor.doc,
                    ed.editor.selection,
                    ed.editor.source,
                    ed.markdown_options,
                ),
                ed.editor.source,
            )
        };
        let sidebar_visible = self.sidebar.read(cx).visible;
        let sidebar_w = if sidebar_visible {
            self.sidebar.read(cx).state.width
        } else {
            0.0
        };
        let content_w = (f32::from(window.viewport_size().width) - sidebar_w).max(0.0);
        let sidebar_overlay = self.sidebar.update(cx, |sb, cx| sb.render_overlays(window, cx));

        let titlebar = render_titlebar(
            TitlebarProps {
                doc_name: self.session.display_name(),
                dirty: doc_dirty,
                sidebar_open: sidebar_visible,
                show_settings: self.show_settings,
                is_dark: theme.dark,
                is_maximized: window.is_maximized(),
            },
            &entity,
            cx,
        );

        let footer_props = ContentFooterProps {
            stats,
            lines,
            selection: selection_stats,
            source_mode,
            dirty: doc_dirty,
            saving: self.session.saving,
            conflict: self.session.conflict,
            wide: content_w >= metrics::CONTENT_FOOTER_WIDE_W,
        };

        let main_area: AnyElement = if self.show_settings {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(self.settings_view.clone())
                .into_any_element()
        } else {
            let (can_cache_sidebar, sb_cache_w) = {
                let sb = self.sidebar.read(cx);
                let cacheable = !sb.is_width_animating()
                    && sb.state.inline_edit.is_none()
                    && !sb.state.search_open;
                let w = if sb.visible { sb.state.width } else { 0.0 };
                (cacheable, w)
            };
            let sidebar_el: AnyElement = if can_cache_sidebar {
                self.sidebar_view
                    .clone()
                    .cached(
                        StyleRefinement::default()
                            .w(px(sb_cache_w))
                            .h_full()
                            .flex_shrink_0(),
                    )
                    .into_any_element()
            } else {
                self.sidebar.clone().into_any_element()
            };
            let editor_el = self.editor_view.clone().cached(
                StyleRefinement::default()
                    .flex_1()
                    .min_h_0()
                    .w_full(),
            );
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .w_full()
                // 侧栏常驻渲染，空闲态使用 AnyView::cached 隔离编辑器滚动时的重复排布。
                .child(sidebar_el)
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .child(editor_el)
                        .child(render_content_footer(
                            &footer_props,
                            &self.content_footer,
                            &entity,
                            cx,
                        ))
                        .when_some(
                            render_word_count_popover(
                                &footer_props,
                                &self.content_footer,
                                &entity,
                                cx,
                            ),
                            |el, popover| el.child(popover),
                        ),
                )
                .into_any_element()
        };

        let mut root = div()
            .id("workspace-root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.surfaces.window_bg)
            .text_color(theme.text.primary)
            .font_family(theme.font())
            .on_action(cx.listener(|this, _: &ToggleSource, window, cx| {
                this.toggle_source_mode(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                this.toggle_sidebar(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Find, window, cx| {
                this.open_find(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SearchFiles, window, cx| {
                if this.show_settings {
                    this.close_settings(window, cx);
                }
                this.sidebar.update(cx, |sb, cx| sb.open_search(window, cx));
                this.sync_overlay_blocks(cx);
            }))
            .on_action(cx.listener(|this, _: &OpenFolder, window, cx| {
                if this.show_settings {
                    this.close_settings(window, cx);
                }
                this.sidebar.update(cx, |sb, cx| sb.choose_folder_dialog(cx));
            }))
            .on_action(cx.listener(|this, _: &Palette, window, cx| {
                this.open_palette(window, cx);
            }))
            .on_action(cx.listener(|this, _: &InsertPicture, window, cx| {
                this.import_picture(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Save, window, cx| {
                this.save(false, None, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SaveAs, window, cx| {
                this.save(true, None, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Open, window, cx| {
                this.open_dialog(window, cx);
            }))
            .on_action(cx.listener(|this, _: &New, window, cx| {
                this.visit(Destination::New, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| {
                this.dismiss(window, cx);
            }))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| {
                this.handle_page_scroll(-1.0, cx);
            }))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| {
                this.handle_page_scroll(1.0, cx);
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let mut resized = false;
                this.sidebar.update(cx, |sb, cx| {
                    resized = sb.handle_resize_move(event, cx);
                });
                if resized {
                    let w = if this.sidebar.read(cx).visible && !this.show_settings {
                        this.sidebar.read(cx).state.width
                    } else {
                        0.0
                    };
                    this.editor.update(cx, |ed, _| ed.set_sidebar_reserved_width(w));
                }
                this.editor
                    .update(cx, |ed, cx| ed.handle_mouse_move(event, cx));
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.finish_pointer_drag(window, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.finish_pointer_drag(window, cx)),
            )
            .child(titlebar)
            .child(main_area);

        if let Some(find_el) = self.find.render(&entity, cx) {
            root = root.child(find_el);
        }
        if let Some(overlay) = sidebar_overlay {
            root = root.child(overlay);
        }
        if let Some(palette_el) = self.palette.render(&entity, cx) {
            root = root.child(palette_el);
        }
        if let Some(toast_el) = self.toast.render(cx) {
            root = root.child(toast_el);
        }
        if let Some(tooltip_el) = crate::ui::render_active_tooltip(cx) {
            root = root.child(tooltip_el);
        }

        root
    }
}

#[allow(dead_code)]
fn _use_selection(_: Selection) {}
