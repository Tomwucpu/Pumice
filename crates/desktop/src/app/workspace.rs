//! 顶层应用编排壳 `Workspace`：组合独立特征实体并协调窗口焦点、快捷键、Esc 栈与弹窗仲裁。

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use gpui::{prelude::*, *};
use pumice_core::Selection;
use pumice_storage::{
    Appearance, DEFAULT_ZOOM_FACTOR, Draft, DropFolderAction, DropMarkdownAction, DropOtherAction,
    SUPPORTED_EXTENSIONS, Settings, StartupAction, format_image_markdown_destination,
    read_document, rename_entry, reveal_in_explorer,
};

use super::{
    AppHub, WindowLaunch,
    content_footer::{
        ContentFooterProps, ContentFooterState, render_content_footer, render_word_count_popover,
    },
    drop::{DroppedKind, classify_dropped_path, format_markdown_link, image_alt_text},
    editor_context_menu::EditorContextMenuState,
    editor_toolbar::{EditorToolbarState, render_editor_toolbar},
    file_menu::FileMenuState,
    files::{Destination, DocumentSession},
    find_bar::FindBarState,
    palette::{Command, PaletteState},
    quick_open::QuickOpenState,
    rename_modal::RenameModalState,
    table_modal::InsertTableModalState,
    titlebar::{TitlebarProps, render_titlebar},
    toast::ToastState,
    view_menu::{ViewMenuProps, ViewMenuState},
};
use crate::features::{
    editor::{
        EditorEvent, EditorView, PrebuiltDocument, SelectionStats, count_selection_stats,
    },
    outline::{OutlineEvent, OutlineView},
    sidebar::{SidebarEvent, SidebarView},
    table,
};
use crate::ui::{
    actions::{
        CloseWindow, Dismiss, Find, InsertPicture, New, NewWindow, Open, OpenFolder, OpenSettings,
        PageDown, PageUp, Palette, QuickOpen, Save, SaveAs, SearchFiles, ShowFileList,
        ShowFileTree, ShowOutline, ToggleFileMenu, ToggleFocusMode, TogglePreviewMode,
        ToggleSidebar, ToggleSource, ToggleStatusBar, ToggleToolbar, ToggleTypewriterMode,
        ToggleViewMenu, ZoomIn, ZoomOut, ZoomReset,
    },
    file_dialog,
    theme::{self, ActiveTheme, EditorScale, metrics},
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct SelectionStatsCache {
    generation: u64,
    revision: u64,
    selection: Selection,
    source_mode: bool,
    markdown_options: pumice_core::MarkdownOptions,
    stats: Option<SelectionStats>,
}

pub struct Workspace {
    pub editor: Entity<EditorView>,
    pub sidebar: Entity<SidebarView>,
    editor_view: AnyView,
    sidebar_view: AnyView,
    pub outline: Entity<OutlineView>,
    pub session: DocumentSession,
    pub find: FindBarState,
    pub palette: PaletteState,
    pub quick_open: QuickOpenState,
    pub rename_modal: RenameModalState,
    pub table_modal: InsertTableModalState,
    pub file_menu: FileMenuState,
    pub view_menu: ViewMenuState,
    pub content_footer: ContentFooterState,
    pub editor_toolbar: EditorToolbarState,
    pub editor_context_menu: EditorContextMenuState,
    pub toast: ToastState,
    last_viewport_size: Option<Size<Pixels>>,
    selection_stats_cache: Option<SelectionStatsCache>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(
        window_id: u64,
        launch: WindowLaunch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let session = DocumentSession::load_local(window_id);
        let resolved = theme::resolve_theme(session.settings.appearance, window);
        cx.set_global(resolved);

        let markdown_options = session.markdown_options();
        let edit_options = session.edit_options();
        let sidebar_settings = session.settings.sidebar.clone();
        let recent_files = session.settings.recent.clone();
        let default_ext = session.settings.file.effective_extension().to_owned();
        let remember_recent = session.settings.file.remember_recent;
        let outline_collapsible = session.settings.file.outline_collapsible;
        let auto_mount_root = matches!(
            (&launch, session.settings.file.startup_action),
            (
                WindowLaunch::Primary { .. },
                StartupAction::RestoreLastFolders | StartupAction::RestoreLastFilesAndFolders
            )
        );

        let outline = cx.new(|cx| {
            let mut view = OutlineView::new();
            view.set_collapsible(outline_collapsible, cx);
            view
        });
        let sidebar_visible = sidebar_settings.visible;
        let sidebar = cx.new(|cx| {
            SidebarView::new(
                &sidebar_settings,
                &recent_files,
                default_ext,
                remember_recent,
                auto_mount_root,
                outline.clone(),
                sidebar_visible,
                cx,
            )
        });
        let editor = cx.new(|cx| {
            EditorView::new(
                markdown_options,
                edit_options,
                session.settings.editor,
                session.settings.markdown.clone(),
                window,
                cx,
            )
        });
        let editor_view = AnyView::from(editor.clone());
        let sidebar_view = AnyView::from(sidebar.clone());

        let initial_sidebar_w = if sidebar_visible {
            sidebar.read(cx).state.width
        } else {
            0.0
        };
        let initial_display = session.settings.display;
        let initial_scale = EditorScale::from_settings(&initial_display);
        let initial_bottom_inset = if initial_display.show_status_bar {
            metrics::CONTENT_FOOTER_H + 8.0
        } else {
            8.0
        };
        editor.update(cx, |ed, cx| {
            ed.set_sidebar_reserved_width(initial_sidebar_w);
            ed.set_scale(initial_scale, cx);
            ed.set_zoom_by_mouse(initial_display.zoom_by_mouse);
            ed.set_bottom_inset(initial_bottom_inset, cx);
        });

        let find = FindBarState::new(cx);
        let palette = PaletteState::new(cx);
        let quick_open = QuickOpenState::new(cx);
        let rename_modal = RenameModalState::new(cx);
        let table_modal = InsertTableModalState::new(cx);
        let file_menu = FileMenuState::default();
        let view_menu = ViewMenuState::default();
        let editor_context_menu = EditorContextMenuState::new(cx);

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
                    if let Err(err) = this.session.persist_settings() {
                        this.note(format!("无法保存设置：{err:#}"), cx);
                    }
                    AppHub::broadcast_settings(
                        this.session.window_id,
                        this.session.settings.clone(),
                        cx,
                    );
                    let w = if this.sidebar.read(cx).visible {
                        this.sidebar.read(cx).state.width
                    } else {
                        0.0
                    };
                    this.editor.update(cx, |ed, _| ed.set_sidebar_reserved_width(w));
                }
                SidebarEvent::FileRenamed { from, to, is_dir } => {
                    this.update_paths_after_rename(from, to, *is_dir, window, cx);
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
                    if this.editor_context_menu.open {
                        this.close_editor_context_menu(false, window, cx);
                    }
                    this.outline
                        .update(cx, |o, cx| o.set_active_offset(*offset, cx));
                }
                EditorEvent::DocEdited => {
                    this.session.schedule_draft(cx);
                    this.session.schedule_auto_save(cx);
                    this.refresh_find(false, false, cx);
                }
                EditorEvent::Interacted => {
                    this.outline.update(cx, |o, cx| o.clear_selection(cx));
                }
                EditorEvent::PasteImage(bytes) => {
                    this.paste_image(bytes.clone(), cx);
                }
                EditorEvent::WebImagesPasted(urls) => {
                    this.download_web_images(urls.clone(), cx);
                }
                EditorEvent::SourceToggled => {
                    let _ = window;
                    cx.notify();
                }
                EditorEvent::ZoomWheelStep(dir) => {
                    this.step_zoom(*dir, cx);
                }
                EditorEvent::Notice(msg) => {
                    this.note(msg.clone(), cx);
                }
                EditorEvent::OpenContextMenu(req) => {
                    this.open_editor_context_menu(req.clone(), window, cx);
                }
            }),
            cx.observe(&editor, |this, ed, cx| {
                if this.session.settings.display.show_toolbar && !this.editor_toolbar.hint_mode {
                    let snap = ed.read(cx).toolbar_snapshot(cx);
                    if this.editor_toolbar.last_snapshot != Some(snap) {
                        this.editor_toolbar.last_snapshot = Some(snap);
                        cx.notify();
                    }
                }
            }),
        ];

        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| {
                this.editor.update(cx, |ed, cx| table::grid_commit(ed, window, cx));
                let dirty = this.editor.read(cx).editor.doc.is_dirty();
                if this.session.closing || !dirty {
                    this.capture_window_bounds(window, false, cx);
                    this.session.flush_settings();
                    AppHub::unregister_window(this.session.window_id, cx);
                    return true;
                }
                this.visit(Destination::Close, window, cx);
                false
            })
            .unwrap_or(true)
        });

        subscriptions.push(cx.observe_window_bounds(window, |this, window, cx| {
            this.capture_window_bounds(window, true, cx);
        }));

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

        cx.on_next_frame(window, move |this, window, cx| match launch {
            WindowLaunch::NewBlank => {
                this.load(None, false, None, "", false, 0, window, cx);
            }
            WindowLaunch::Primary { initial } => {
                let pending = this
                    .session
                    .store
                    .as_ref()
                    .and_then(|store| store.list_pending_drafts().ok())
                    .unwrap_or_default();
                if let Some((draft_path, draft)) = pending.into_iter().next() {
                    this.offer_recovery(draft_path, draft, initial, window, cx);
                } else {
                    this.run_primary_startup(initial, window, cx);
                }
            }
        });

        let work = Self {
            editor,
            sidebar,
            editor_view,
            sidebar_view,
            outline,
            session,
            find,
            palette,
            quick_open,
            rename_modal,
            table_modal,
            file_menu,
            view_menu,
            content_footer: ContentFooterState::default(),
            editor_toolbar: EditorToolbarState::default(),
            editor_context_menu,
            toast: ToastState::default(),
            last_viewport_size: None,
            selection_stats_cache: None,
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

    /// 刷新当前窗口编辑器渲染缓存及侧栏、大纲、设置等缓存子视图以应用新主题。
    pub fn refresh_theme_views(&mut self, cx: &mut Context<Self>) {
        self.editor.update(cx, |ed, cx| ed.clear_render_cache(cx));
        self.sidebar.update(cx, |_, cx| cx.notify());
        self.outline.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    pub fn apply_theme(&mut self, next: theme::Theme, cx: &mut Context<Self>) {
        AppHub::broadcast_theme(Some(self.session.window_id), next, cx);
        self.refresh_theme_views(cx);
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
        AppHub::broadcast_settings(self.session.window_id, self.session.settings.clone(), cx);
        let resolved = match appearance {
            Appearance::Dark => theme::dark(),
            _ => theme::light(),
        };
        self.apply_theme(resolved, cx);
    }

    /// 记录当前文档窗口的还原尺寸与最大化状态；缩放时走 500ms 防抖保存，关闭前同步刷盘。
    fn capture_window_bounds(&mut self, window: &Window, debounced: bool, cx: &mut Context<Self>) {
        let (w, h, next_maximized) = match window.window_bounds() {
            WindowBounds::Windowed(bounds) => (
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
                Some(false),
            ),
            WindowBounds::Maximized(bounds) => (
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
                Some(true),
            ),
            WindowBounds::Fullscreen(bounds) => (
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
                None,
            ),
        };
        let current = &mut self.session.settings.window;
        let mut changed = false;
        if w.is_finite()
            && h.is_finite()
            && w >= pumice_storage::WINDOW_MIN_WIDTH
            && h >= pumice_storage::WINDOW_MIN_HEIGHT
            && ((current.width - w).abs() > 0.5 || (current.height - h).abs() > 0.5)
        {
            current.width = w.round();
            current.height = h.round();
            changed = true;
        }
        if let Some(maximized) = next_maximized
            && current.maximized != maximized
        {
            current.maximized = maximized;
            changed = true;
        }
        if !changed {
            return;
        }
        if debounced {
            self.session.schedule_save_settings(cx);
        } else {
            let _ = self.session.persist_settings();
        }
        AppHub::broadcast_settings(self.session.window_id, self.session.settings.clone(), cx);
    }

    /// 接收来自其他窗口的配置广播，保持多窗口配置、历史与开关实时一致。
    pub fn apply_external_settings(&mut self, settings: Settings, cx: &mut Context<Self>) {
        let prev = self.session.settings.clone();
        self.session.settings = settings.clone();
        if !prev.display.show_toolbar && settings.display.show_toolbar {
            self.editor_toolbar.reset_hint_mode();
        }
        if prev.display != settings.display {
            self.sync_display_settings(cx);
        }
        if prev.file.outline_collapsible != settings.file.outline_collapsible {
            self.outline.update(cx, |o, cx| {
                o.set_collapsible(settings.file.outline_collapsible, cx);
            });
        }
        if prev.sidebar != settings.sidebar
            || prev.file.default_extension != settings.file.default_extension
            || prev.file.remember_recent != settings.file.remember_recent
            || prev.recent != settings.recent
        {
            self.sidebar.update(cx, |sb, cx| {
                if prev.sidebar != settings.sidebar {
                    sb.sync_settings(&settings.sidebar, cx);
                }
                if prev.file.default_extension != settings.file.default_extension
                    || prev.file.remember_recent != settings.file.remember_recent
                {
                    sb.sync_file_settings(
                        settings.file.effective_extension().to_owned(),
                        settings.file.remember_recent,
                        cx,
                    );
                }
                if prev.recent != settings.recent {
                    sb.sync_recent_files(settings.recent.clone(), cx);
                }
            });
        }
        if prev.editor != settings.editor || prev.markdown != settings.markdown {
            let opts = self.session.markdown_options();
            let edit_opts = self.session.edit_options();
            let editor_cfg = settings.editor;
            let md_cfg = settings.markdown.clone();
            self.editor.update(cx, |ed, cx| {
                if prev.editor != settings.editor {
                    ed.apply_editor_settings(editor_cfg, edit_opts.clone(), cx);
                }
                if prev.markdown != settings.markdown {
                    ed.apply_markdown_settings(md_cfg, opts, edit_opts, cx);
                }
            });
        }
        if prev.file.auto_save != settings.file.auto_save {
            if settings.file.auto_save {
                if self.editor.read(cx).editor.doc.is_dirty() {
                    self.session.schedule_auto_save(cx);
                }
            } else {
                self.session.auto_save_timer.take();
            }
        }
        cx.notify();
    }

    fn sync_display_settings(&mut self, cx: &mut Context<Self>) {
        let display = self.session.settings.display;
        let scale = EditorScale::from_settings(&display);
        let bottom_inset = if display.show_status_bar {
            metrics::CONTENT_FOOTER_H + 8.0
        } else {
            8.0
        };
        self.editor.update(cx, |ed, cx| {
            ed.set_scale(scale, cx);
            ed.set_zoom_by_mouse(display.zoom_by_mouse);
            ed.set_bottom_inset(bottom_inset, cx);
        });
        if !display.show_status_bar {
            self.content_footer.close_word_count(cx);
        }
        if !display.show_toolbar {
            self.editor_toolbar.close_menus(cx);
            self.editor_toolbar.reset_hint_mode();
        }
    }

    fn apply_display_and_broadcast(&mut self, cx: &mut Context<Self>) {
        self.sync_display_settings(cx);
        if let Err(err) = self.session.persist_settings() {
            self.note(format!("无法保存设置：{err:#}"), cx);
        }
        AppHub::broadcast_settings(self.session.window_id, self.session.settings.clone(), cx);
        cx.notify();
    }

    pub fn step_zoom(&mut self, delta: i32, cx: &mut Context<Self>) {
        let next = self.session.settings.display.step_zoom(delta);
        self.set_zoom_factor(next, cx);
    }

    pub fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        self.set_zoom_factor(DEFAULT_ZOOM_FACTOR, cx);
    }

    fn set_zoom_factor(&mut self, factor: f32, cx: &mut Context<Self>) {
        self.session.settings.display.zoom_factor = factor;
        let pct = self.session.settings.display.zoom_percent();
        self.apply_display_and_broadcast(cx);
        self.toast.show(format!("缩放：{pct}%"), cx);
    }

    pub fn toggle_status_bar(&mut self, cx: &mut Context<Self>) {
        self.session.settings.display.show_status_bar =
            !self.session.settings.display.show_status_bar;
        self.apply_display_and_broadcast(cx);
    }

    pub fn toggle_toolbar(&mut self, cx: &mut Context<Self>) {
        let next = !self.session.settings.display.show_toolbar;
        self.session.settings.display.show_toolbar = next;
        if next {
            self.editor_toolbar.reset_hint_mode();
        }
        self.apply_display_and_broadcast(cx);
    }

    pub fn toggle_focus_mode(&mut self, cx: &mut Context<Self>) {
        let next = !self.session.settings.editor.focus_mode;
        self.session.settings.editor.focus_mode = next;
        let edit_opts = self.session.edit_options();
        let cfg = self.session.settings.editor;
        self.editor
            .update(cx, |ed, cx| ed.apply_editor_settings(cfg, edit_opts, cx));
        if let Err(err) = self.session.persist_settings() {
            self.note(format!("无法保存设置：{err:#}"), cx);
        }
        AppHub::broadcast_settings(self.session.window_id, self.session.settings.clone(), cx);
        self.note(
            if next {
                "已开启专注模式"
            } else {
                "已关闭专注模式"
            },
            cx,
        );
    }

    pub fn toggle_typewriter_mode(&mut self, cx: &mut Context<Self>) {
        let next = !self.session.settings.editor.typewriter_mode;
        self.session.settings.editor.typewriter_mode = next;
        let edit_opts = self.session.edit_options();
        let cfg = self.session.settings.editor;
        self.editor
            .update(cx, |ed, cx| ed.apply_editor_settings(cfg, edit_opts, cx));
        if let Err(err) = self.session.persist_settings() {
            self.note(format!("无法保存设置：{err:#}"), cx);
        }
        AppHub::broadcast_settings(self.session.window_id, self.session.settings.clone(), cx);
        self.note(
            if next {
                "已开启打字机模式"
            } else {
                "已关闭打字机模式"
            },
            cx,
        );
    }

    pub fn dismiss_toolbar_hint_and_hide(&mut self, cx: &mut Context<Self>) {
        self.editor_toolbar.reset_hint_mode();
        self.editor_toolbar.close_menus(cx);
        if self.session.settings.display.show_toolbar {
            self.session.settings.display.show_toolbar = false;
            self.apply_display_and_broadcast(cx);
        } else {
            cx.notify();
        }
    }

    pub fn open_new_window(&mut self, cx: &mut Context<Self>) {
        self.session.flush_settings();
        AppHub::open_workspace_window(WindowLaunch::NewBlank, cx);
    }

    /// 按 `StartupAction` 与命令行初始路径执行主窗口启动流。
    fn run_primary_startup(
        &mut self,
        initial: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let first_launch = !self.session.settings.file.has_launched;
        if first_launch {
            self.session.settings.file.has_launched = true;
            self.session.schedule_save_settings(cx);
        }

        if let Some(path) = initial {
            if path.is_dir() {
                self.sidebar
                    .update(cx, |sb, cx| sb.mount_folder(path, true, cx));
                self.load(None, false, None, "", false, 0, window, cx);
            } else {
                self.open(path, window, cx);
            }
            return;
        }

        match self.session.settings.file.startup_action {
            StartupAction::NewFile => {
                self.load(None, false, None, "", false, 0, window, cx);
            }
            StartupAction::RestoreLastFolders => {
                self.load(None, false, None, "", false, 0, window, cx);
            }
            StartupAction::OpenCustomFolder => {
                if let Some(folder) = self.session.settings.file.startup_folder.clone()
                    && folder.is_dir()
                {
                    self.sidebar
                        .update(cx, |sb, cx| sb.mount_folder(folder, false, cx));
                }
                self.load(None, false, None, "", false, 0, window, cx);
            }
            StartupAction::RestoreLastFilesAndFolders => {
                let candidate = self
                    .session
                    .settings
                    .file
                    .last_opened_file
                    .clone()
                    .filter(|p| p.is_file())
                    .or_else(|| {
                        self.session
                            .settings
                            .recent
                            .iter()
                            .find(|p| p.is_file())
                            .cloned()
                    });
                if let Some(path) = candidate {
                    self.open(path, window, cx);
                } else if first_launch
                    && self.session.settings.recent.is_empty()
                    && self.session.settings.sidebar.root_folder.is_none()
                {
                    self.load(
                        None,
                        false,
                        None,
                        super::welcome::SAMPLE,
                        false,
                        0,
                        window,
                        cx,
                    );
                } else {
                    self.load(None, false, None, "", false, 0, window, cx);
                }
            }
        }
    }

    pub fn toggle_sidebar(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |s, cx| s.toggle_visible(cx));
        self.sync_overlay_blocks(cx);
        cx.notify();
    }

    pub fn toggle_source_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |ed, cx| ed.toggle_source(window, cx));
    }

    pub fn toggle_preview_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.read(cx).readonly {
            self.editor
                .update(cx, |ed, cx| ed.set_readonly(false, window, cx));
            self.note("已退出只读模式", cx);
            cx.notify();
            return;
        }
        if self.session.modal {
            return;
        }
        self.editor.update(cx, |ed, cx| table::grid_commit(ed, window, cx));
        if !self.editor.read(cx).editor.doc.is_dirty() {
            self.enter_preview_mode(window, cx);
            return;
        }
        self.session.modal = true;
        let reply = window.prompt(
            PromptLevel::Warning,
            "保存对文档的修改？",
            Some("进入只读模式前有未保存的修改。"),
            &["保存", "不保存并进入", "取消"],
            cx,
        );
        cx.spawn_in(window, async move |weak, cx| {
            let answer = reply.await.ok();
            _ = weak.update_in(cx, |this, window, cx| {
                this.session.modal = false;
                match answer {
                    Some(0) => this.save(false, Some(Destination::EnterPreview), window, cx),
                    Some(1) => this.enter_preview_mode(window, cx),
                    _ => {}
                }
            });
        })
        .detach();
    }

    fn enter_preview_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor_toolbar.close_menus(cx);
        if self.editor_context_menu.open {
            self.close_editor_context_menu(false, window, cx);
        }
        self.editor
            .update(cx, |ed, cx| ed.set_readonly(true, window, cx));
        self.note("已进入只读模式", cx);
        cx.notify();
    }

    pub fn open_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.modal {
            return;
        }
        self.session.modal = true;
        let parent = file_dialog::parent_hwnd(window);
        let opts = file_dialog::OpenFileOptions {
            title: Some("打开文件".to_owned()),
            filters: vec![
                file_dialog::FileFilter::new("Markdown 与文本文件", SUPPORTED_EXTENSIONS),
                file_dialog::FileFilter::new("所有文件", &["*"]),
            ],
            directory: None,
        };
        cx.spawn_in(window, async move |weak, cx| {
            let picked = file_dialog::pick_file(parent, opts);
            _ = weak.update_in(cx, |this, window, cx| {
                this.session.modal = false;
                match picked {
                    Ok(Some(path)) => this.visit(Destination::Open(path), window, cx),
                    Ok(None) => {}
                    Err(err) => this.note(format!("无法打开文件选择框：{err:#}"), cx),
                }
            });
        })
        .detach();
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
        let auto_on_switch =
            self.session.settings.file.auto_save || self.session.settings.file.auto_save_on_switch;
        if auto_on_switch
            && !self.session.conflict
            && let Some(path) = self.session.path.clone()
        {
            if self.save_to(path, false, window, cx) {
                self.finish_visit(next, window, cx);
            }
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
            Destination::EnterPreview => self.enter_preview_mode(window, cx),
            Destination::New => self.load(None, false, None, "", false, 0, window, cx),
            Destination::Close => {
                self.session.open_seq += 1;
                self.session.open_task = None;
                self.session.discard_draft_sync();
                self.capture_window_bounds(window, false, cx);
                self.session.flush_settings();
                self.session.closing = true;
                AppHub::unregister_window(self.session.window_id, cx);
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
        if self.editor_context_menu.open {
            self.close_editor_context_menu(false, window, cx);
        }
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
        if self.editor_context_menu.open {
            self.close_editor_context_menu(false, window, cx);
        }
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
            if self.save_to(path, true, window, cx)
                && let Some(next) = next
            {
                self.finish_visit(next, window, cx);
            }
            return;
        }
        self.session.modal = true;
        let default_ext = self.session.settings.file.effective_extension().to_owned();
        let fallback_name = format!("未命名.{default_ext}");
        let file_name = self
            .session
            .path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(ToOwned::to_owned)
            .unwrap_or(fallback_name);
        let default_filter_label = format!("默认文件 (.{default_ext})");
        let parent = file_dialog::parent_hwnd(window);
        let directory = self
            .session
            .path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let opts = file_dialog::SaveFileOptions {
            title: Some("另存为".to_owned()),
            filters: vec![
                file_dialog::FileFilter::new(default_filter_label, &[default_ext.as_str()]),
                file_dialog::FileFilter::new("Markdown 与文本文件", SUPPORTED_EXTENSIONS),
                file_dialog::FileFilter::new("所有文件", &["*"]),
            ],
            directory,
            file_name: Some(file_name),
            default_extension: Some(default_ext),
        };
        cx.spawn_in(window, async move |weak, cx| {
            let picked = file_dialog::save_file(parent, opts);
            _ = weak.update_in(cx, |this, window, cx| {
                this.session.modal = false;
                match picked {
                    Ok(Some(target)) => {
                        if this.save_to(target, true, window, cx)
                            && let Some(next) = next
                        {
                            this.finish_visit(next, window, cx);
                        }
                    }
                    Ok(None) => {}
                    Err(err) => this.note(format!("无法打开保存对话框：{err:#}"), cx),
                }
            });
        })
        .detach();
    }

    fn save_to(
        &mut self,
        mut target: PathBuf,
        show_toast: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if target.extension().is_none() {
            target.set_extension(self.session.settings.file.effective_extension());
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
                if show_toast {
                    self.toast.show("已保存", cx);
                }
                true
            }
            Err(error) => {
                self.session.check_disk(cx);
                self.note(format!("{error:#}"), cx);
                false
            }
        }
    }

    /// 供 1.5s 防抖自动保存调用的静默写盘逻辑（无 toast 干扰，不修改焦点）。
    pub fn silent_auto_save_to(&mut self, target: PathBuf, cx: &mut Context<Self>) {
        self.session.saving = true;
        cx.notify();
        let current = self.editor.read(cx).editor.doc.snapshot().to_string();
        let result = self.session.save_snapshot(&current, &target);

        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(360))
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
                        let len = ed.editor.doc.len();
                        ed.replace(0..len, &prepared, cx);
                    });
                }
                self.session.hash = Some(hash);
                self.session.conflict = false;
                self.editor.update(cx, |ed, cx| {
                    ed.editor.doc.mark_saved();
                    cx.notify();
                });
                self.session.discard_draft(cx);
                cx.notify();
            }
            Err(error) => {
                self.session.check_disk(cx);
                self.note(format!("自动保存失败：{error:#}"), cx);
            }
        }
    }

    fn offer_recovery(
        &mut self,
        draft_path: PathBuf,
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
                    let draft_for_handoff = draft.clone();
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
                    // 先将恢复内容落盘到当前窗口草稿，成功后再移除旧恢复记录，避免二次崩溃丢稿。
                    this.session
                        .handoff_recovered_draft(draft_path, draft_for_handoff, cx);
                } else if answer == Some(1) {
                    if let Some(store) = &this.session.store {
                        let _ = store.remove_pending_draft(&draft_path);
                    }
                    this.run_primary_startup(initial, window, cx);
                } else {
                    this.run_primary_startup(initial, window, cx);
                }
            });
        })
        .detach();
    }

    pub fn reload_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.modal {
            return;
        }
        let Some(path) = self.session.path.clone() else {
            self.toast.show("当前文档尚未保存到磁盘", cx);
            return;
        };
        if !self.editor.read(cx).editor.doc.is_dirty() {
            self.force_reload_path(path, window, cx);
            return;
        }
        self.session.modal = true;
        let reply = window.prompt(
            PromptLevel::Warning,
            "从磁盘重新加载？",
            Some("当前文档有未保存的修改，重新加载将放弃这些修改。"),
            &["重新加载", "取消"],
            cx,
        );
        cx.spawn_in(window, async move |weak, cx| {
            let answer = reply.await.ok();
            _ = weak.update_in(cx, |this, window, cx| {
                this.session.modal = false;
                if answer == Some(0) {
                    this.force_reload_path(path, window, cx);
                }
            });
        })
        .detach();
    }

    fn force_reload_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let options = self.session.markdown_options();
        self.session.open_seq += 1;
        let seq = self.session.open_seq;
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
                        this.apply_prebuilt_load(path, bom, hash, prebuilt, 0, window, cx);
                        this.toast.show("已从磁盘重新加载", cx);
                    }
                    Err(err) => this.note(format!("重新加载失败：{err:#}"), cx),
                }
            });
        }));
    }

    pub fn reveal_current_file(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.session.path.as_deref() else {
            self.toast.show("当前文档尚未保存到磁盘", cx);
            return;
        };
        if let Err(err) = reveal_in_explorer(path) {
            self.note(format!("{err:#}"), cx);
        }
    }

    pub fn remove_recent_file(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.session.remove_recent(path, cx);
        let recent = self.session.settings.recent.clone();
        self.sidebar
            .update(cx, |sb, cx| sb.sync_recent_files(recent, cx));
        cx.notify();
    }

    pub fn clear_recent_files_only(&mut self, cx: &mut Context<Self>) {
        self.session.clear_recent_files_only(cx);
        self.sidebar
            .update(cx, |sb, cx| sb.sync_recent_files(Vec::new(), cx));
        self.toast.show("已清除最近文件", cx);
        cx.notify();
    }

    pub fn toggle_file_menu(&mut self, cx: &mut Context<Self>) {
        crate::ui::dismiss_tooltip(cx);
        if !self.file_menu.open {
            self.view_menu.close();
            self.content_footer.close_word_count(cx);
            self.editor_toolbar.close_menus(cx);
            self.sidebar.update(cx, |sb, cx| sb.dismiss_menu(cx));
        }
        self.file_menu.toggle();
        self.sync_overlay_blocks(cx);
        cx.notify();
    }

    pub fn close_file_menu(&mut self, cx: &mut Context<Self>) {
        if self.file_menu.close() {
            self.sync_overlay_blocks(cx);
            cx.notify();
        }
    }

    pub fn toggle_view_menu(&mut self, cx: &mut Context<Self>) {
        crate::ui::dismiss_tooltip(cx);
        if !self.view_menu.open {
            self.file_menu.close();
            self.content_footer.close_word_count(cx);
            self.editor_toolbar.close_menus(cx);
            self.sidebar.update(cx, |sb, cx| sb.dismiss_menu(cx));
        }
        self.view_menu.toggle();
        self.sync_overlay_blocks(cx);
        cx.notify();
    }

    pub fn close_view_menu(&mut self, cx: &mut Context<Self>) {
        if self.view_menu.close() {
            self.sync_overlay_blocks(cx);
            cx.notify();
        }
    }

    pub fn show_outline_panel(&mut self, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |sb, cx| sb.show_outline_panel(cx));
        self.sync_overlay_blocks(cx);
        cx.notify();
    }

    pub fn show_file_list_panel(&mut self, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |sb, cx| {
            sb.show_files_panel(pumice_storage::SidebarViewMode::Library, cx)
        });
        self.sync_overlay_blocks(cx);
        cx.notify();
    }

    pub fn show_file_tree_panel(&mut self, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |sb, cx| {
            sb.show_files_panel(pumice_storage::SidebarViewMode::Tree, cx)
        });
        self.sync_overlay_blocks(cx);
        cx.notify();
    }

    pub fn open_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_file_menu(cx);
        self.close_view_menu(cx);
        self.close_palette(window, cx);
        self.content_footer.close_word_count(cx);
        let recent = self.session.settings.recent.clone();
        let root = self.sidebar.read(cx).current_root();
        let sidebar_cfg = self.session.settings.sidebar.clone();
        self.quick_open
            .open(recent, root, sidebar_cfg, window, cx);
        self.sync_overlay_blocks(cx);
        cx.notify();
    }

    pub fn close_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_open.close(cx) {
            self.sync_overlay_blocks(cx);
            self.editor.read(cx).focus_view(window);
            cx.notify();
        }
    }

    pub fn open_from_quick_open(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_quick_open(window, cx);
        self.visit(Destination::Open(path), window, cx);
    }

    pub fn open_rename_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.session.path.clone() else {
            self.toast.show("请先保存文档后再重命名", cx);
            return;
        };
        self.close_file_menu(cx);
        self.close_view_menu(cx);
        self.close_palette(window, cx);
        self.content_footer.close_word_count(cx);
        self.rename_modal.open(path, window, cx);
        self.sync_overlay_blocks(cx);
        cx.notify();
    }

    pub fn close_rename_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename_modal.close(cx) {
            self.sync_overlay_blocks(cx);
            self.editor.read(cx).focus_view(window);
            cx.notify();
        }
    }

    pub fn confirm_rename_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(old_path) = self.rename_modal.path.clone() else {
            return;
        };
        let new_name = self.rename_modal.field.read(cx).text();
        match rename_entry(&old_path, &new_name) {
            Ok(new_path) => {
                self.rename_modal.close(cx);
                self.sync_overlay_blocks(cx);
                self.update_paths_after_rename(&old_path, &new_path, false, window, cx);
                self.sidebar.update(cx, |sb, cx| sb.refresh(cx));
                self.toast.show("已重命名", cx);
                self.editor.read(cx).focus_view(window);
                cx.notify();
            }
            Err(err) => {
                self.rename_modal.error = Some(format!("{err:#}"));
                cx.notify();
            }
        }
    }

    pub fn open_table_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.read(cx).readonly {
            self.note("只读模式下无法编辑", cx);
            return;
        }
        crate::ui::dismiss_tooltip(cx);
        self.close_file_menu(cx);
        self.close_view_menu(cx);
        self.close_quick_open(window, cx);
        self.close_rename_modal(window, cx);
        self.close_palette(window, cx);
        self.content_footer.close_word_count(cx);
        self.editor_toolbar.close_menus(cx);
        if self.editor_context_menu.open {
            self.close_editor_context_menu(false, window, cx);
        }
        self.sidebar.update(cx, |sb, cx| sb.dismiss_menu(cx));
        self.table_modal.open(window, cx);
        self.sync_overlay_blocks(cx);
        cx.notify();
    }

    pub fn close_table_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.table_modal.close(cx) {
            self.sync_overlay_blocks(cx);
            self.editor.read(cx).focus_view(window);
            cx.notify();
        }
    }

    pub fn confirm_table_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.read(cx).readonly {
            self.table_modal.close(cx);
            self.sync_overlay_blocks(cx);
            cx.notify();
            return;
        }
        match self.table_modal.parse_dimensions(cx) {
            Ok((rows, cols)) => {
                self.table_modal.close(cx);
                self.sync_overlay_blocks(cx);
                self.editor
                    .update(cx, |ed, cx| ed.insert_table_with_size_cmd(rows, cols, window, cx));
                cx.notify();
            }
            Err(err) => {
                self.table_modal.error = Some(err);
                cx.notify();
            }
        }
    }

    fn update_paths_after_rename(
        &mut self,
        from: &Path,
        to: &Path,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let remap = |p: &Path| -> Option<PathBuf> {
            if is_dir {
                p.strip_prefix(from).ok().map(|rel| to.join(rel))
            } else if p == from {
                Some(to.to_path_buf())
            } else {
                None
            }
        };

        if let Some(current) = self.session.path.as_deref().and_then(remap) {
            self.session.path = Some(current.clone());
            self.editor
                .update(cx, |ed, cx| ed.set_document_path(Some(current), cx));
            self.update_title(window);
        }

        let mut settings_changed = false;
        for item in &mut self.session.settings.recent {
            if let Some(next) = remap(item) {
                *item = next;
                settings_changed = true;
            }
        }
        if let Some(next) = self
            .session
            .settings
            .file
            .last_opened_file
            .as_deref()
            .and_then(remap)
        {
            self.session.settings.file.last_opened_file = Some(next);
            settings_changed = true;
        }
        if settings_changed {
            self.session.schedule_save_settings(cx);
            AppHub::broadcast_settings(self.session.window_id, self.session.settings.clone(), cx);
        }
        let active = self.session.path.clone();
        let recent = self.session.settings.recent.clone();
        self.sidebar
            .update(cx, |sb, cx| sb.set_active_file(active, recent, cx));
    }

    /// 处理外部系统拖入窗口的文件与文件夹（按 `FileSettings` 三项规则分别响应）。
    fn handle_external_drop(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        self.close_file_menu(cx);
        self.close_view_menu(cx);

        let folder_action = self.session.settings.file.drop_folder_action;
        let md_action = self.session.settings.file.drop_markdown_action;
        let other_action = self.session.settings.file.drop_other_action;
        let readonly = self.editor.read(cx).readonly;

        let mut open_folder: Option<PathBuf> = None;
        let mut open_markdown: Option<PathBuf> = None;
        let mut snippets: Vec<String> = Vec::new();
        let mut blocked_insert = false;
        let doc_path = self.session.path.clone();

        for path in paths {
            match classify_dropped_path(path) {
                DroppedKind::Folder => match folder_action {
                    DropFolderAction::OpenInApp => {
                        if open_folder.is_none() {
                            open_folder = Some(path.clone());
                        }
                    }
                    DropFolderAction::InsertFolderLink => {
                        if readonly {
                            blocked_insert = true;
                        } else {
                            match format_markdown_link(doc_path.as_deref(), path) {
                                Ok(link) => snippets.push(link),
                                Err(err) => self.note(format!("{err:#}"), cx),
                            }
                        }
                    }
                },
                DroppedKind::Markdown => match md_action {
                    DropMarkdownAction::OpenInApp => {
                        if open_markdown.is_none() {
                            open_markdown = Some(path.clone());
                        }
                    }
                    DropMarkdownAction::InsertFileLink => {
                        if readonly {
                            blocked_insert = true;
                        } else {
                            match format_markdown_link(doc_path.as_deref(), path) {
                                Ok(link) => snippets.push(link),
                                Err(err) => self.note(format!("{err:#}"), cx),
                            }
                        }
                    }
                },
                DroppedKind::Image => {
                    if readonly {
                        blocked_insert = true;
                    } else {
                        match other_action {
                            DropOtherAction::InsertMediaOrLink => {
                                let source =
                                    self.editor.read(cx).editor.doc.snapshot().to_string();
                                match self.session.prepare_picture_insert(
                                    &source,
                                    Some(path.clone()),
                                    None,
                                ) {
                                    Ok(prepared) => {
                                        let alt = image_alt_text(path);
                                        let dest = if prepared.is_pending {
                                            format!("<{}>", prepared.target)
                                        } else {
                                            format_image_markdown_destination(&prepared.target)
                                        };
                                        snippets.push(format!("![{alt}]({dest})"));
                                        if let Some(warning) = prepared.warning {
                                            self.note(warning, cx);
                                        }
                                    }
                                    Err(err) => self.note(format!("{err:#}"), cx),
                                }
                            }
                            DropOtherAction::InsertFileLink => {
                                match format_markdown_link(doc_path.as_deref(), path) {
                                    Ok(link) => snippets.push(link),
                                    Err(err) => self.note(format!("{err:#}"), cx),
                                }
                            }
                        }
                    }
                }
                DroppedKind::OtherFile => {
                    if readonly {
                        blocked_insert = true;
                    } else {
                        match format_markdown_link(doc_path.as_deref(), path) {
                            Ok(link) => snippets.push(link),
                            Err(err) => self.note(format!("{err:#}"), cx),
                        }
                    }
                }
            }
        }

        if let Some(folder) = open_folder {
            if !self.sidebar.read(cx).visible {
                self.sidebar.update(cx, |sb, cx| sb.toggle_visible(cx));
            }
            self.sidebar
                .update(cx, |sb, cx| sb.mount_folder(folder, true, cx));
            self.sync_overlay_blocks(cx);
        }

        if blocked_insert {
            self.note("只读模式下无法插入内容", cx);
        } else if !snippets.is_empty() {
            let pending = self.session.pending.clone();
            let joined = snippets.join("\n");
            self.editor.update(cx, |ed, cx| {
                ed.set_pending_pictures(pending, cx);
                ed.insert(&joined, cx);
            });
            self.editor.read(cx).focus_view(window);
        }

        if let Some(md_path) = open_markdown {
            self.visit(Destination::Open(md_path), window, cx);
        }
    }

    pub(super) fn import_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.read(cx).readonly {
            self.note("只读模式下无法编辑", cx);
            return;
        }
        if self.session.modal {
            return;
        }
        self.editor.update(cx, |ed, cx| table::grid_leave(ed, window, cx));
        self.session.modal = true;
        let parent = file_dialog::parent_hwnd(window);
        let opts = file_dialog::OpenFileOptions {
            title: Some("插入图片".to_owned()),
            filters: vec![file_dialog::FileFilter::new(
                "图片",
                &["png", "jpg", "jpeg", "webp", "gif", "bmp", "tiff", "ico"],
            )],
            directory: None,
        };
        cx.spawn_in(window, async move |weak, cx| {
            let picked = file_dialog::pick_file(parent, opts);
            _ = weak.update_in(cx, |this, window, cx| {
                this.session.modal = false;
                if this.editor.read(cx).readonly {
                    this.note("只读模式下无法编辑", cx);
                    return;
                }
                match picked {
                    Ok(Some(path)) => {
                        let source = this.editor.read(cx).editor.doc.snapshot().to_string();
                        match this.session.prepare_picture_insert(&source, Some(path), None) {
                            Ok(prepared) => {
                                let pending = this.session.pending.clone();
                                let dest = if prepared.is_pending {
                                    format!("<{}>", prepared.target)
                                } else {
                                    format_image_markdown_destination(&prepared.target)
                                };
                                this.editor.update(cx, |ed, cx| {
                                    ed.set_pending_pictures(pending, cx);
                                    ed.insert(&format!("![图片]({dest})"), cx);
                                });
                                if let Some(warning) = prepared.warning {
                                    this.note(warning, cx);
                                }
                            }
                            Err(error) => this.note(format!("{error:#}"), cx),
                        }
                        this.editor.read(cx).focus_view(window);
                    }
                    Ok(None) => {}
                    Err(err) => this.note(format!("无法打开图片选择框：{err:#}"), cx),
                }
            });
        })
        .detach();
    }

    pub fn paste_image(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if self.editor.read(cx).readonly {
            return;
        }
        let source = self.editor.read(cx).editor.doc.snapshot().to_string();
        match self.session.prepare_picture_insert(&source, None, Some(bytes)) {
            Ok(prepared) => {
                let pending = self.session.pending.clone();
                let dest = if prepared.is_pending {
                    format!("<{}>", prepared.target)
                } else {
                    format_image_markdown_destination(&prepared.target)
                };
                self.editor.update(cx, |ed, cx| {
                    ed.set_pending_pictures(pending, cx);
                    ed.insert(&format!("![图片]({dest})"), cx);
                });
                if let Some(warning) = prepared.warning {
                    self.note(warning, cx);
                }
            }
            Err(error) => self.note(format!("{error:#}"), cx),
        }
    }

    /// 根据「对网络位置的图片应用上述规则」异步下载粘贴文本中的远程图片并替换链接。
    fn download_web_images(&mut self, urls: Vec<String>, cx: &mut Context<Self>) {
        if urls.is_empty() || self.editor.read(cx).readonly {
            return;
        }
        let source = self.editor.read(cx).editor.doc.snapshot().to_string();
        let (Some(directory), warning) = self.session.settings.images.directory_for_web(&source)
        else {
            return;
        };
        if let Some(warning) = warning {
            self.note(warning, cx);
        }
        let generation = self.editor.read(cx).editor.generation;
        let bg = cx.background_executor().clone();
        cx.spawn(async move |weak, cx| {
            let results = bg
                .spawn(async move {
                    urls.into_iter()
                        .map(|orig| {
                            let fetch_url = if orig.starts_with("//") {
                                format!("https:{orig}")
                            } else {
                                orig.clone()
                            };
                            let fetched = super::http::fetch_remote_image(&fetch_url);
                            (orig, fetched)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            _ = weak.update(cx, |this, cx| {
                // 异步过期守卫：文档已切换时不再写入旧文档的远程图片替换。
                if this.editor.read(cx).editor.generation != generation {
                    return;
                }
                let mut replacements = Vec::new();
                let mut failed = 0usize;
                for (orig, fetched) in results {
                    match fetched {
                        Ok(img) => {
                            match this.session.stage_image_bytes(
                                &img.bytes,
                                img.extension,
                                directory.clone(),
                            ) {
                                Ok(target) => replacements.push((orig, target)),
                                Err(_) => failed += 1,
                            }
                        }
                        Err(_) => failed += 1,
                    }
                }
                if !replacements.is_empty() {
                    let pending = this.session.pending.clone();
                    this.editor.update(cx, |ed, cx| {
                        ed.set_pending_pictures(pending, cx);
                        ed.replace_picture_targets(&replacements, cx);
                    });
                }
                if failed > 0 {
                    this.note(
                        format!("{failed} 张网络图片下载失败，已保留原链接"),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |ed, cx| table::grid_commit(ed, window, cx));
        self.close_file_menu(cx);
        self.close_view_menu(cx);
        self.close_quick_open(window, cx);
        self.close_rename_modal(window, cx);
        self.close_table_modal(window, cx);
        self.close_palette(window, cx);
        self.content_footer.close_word_count(cx);
        self.editor_toolbar.close_menus(cx);
        if self.editor_context_menu.open {
            self.close_editor_context_menu(false, window, cx);
        }
        self.sidebar.update(cx, |sb, cx| sb.dismiss_menu(cx));
        self.session.flush_settings();
        AppHub::open_settings_window(Some(self.session.settings.clone()), cx);
    }

    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 1. 主页文件菜单（含「打开最近文件」二级子菜单）与视图菜单
        if self.file_menu.open {
            self.close_file_menu(cx);
            return;
        }
        if self.view_menu.open {
            self.close_view_menu(cx);
            return;
        }
        // 1.5 编辑区右键上下文菜单（先收起二级子菜单，再关闭主菜单并交回编辑器焦点）
        if self.editor_context_menu.open {
            if self.editor_context_menu.nav.escape() {
                cx.notify();
            } else {
                self.close_editor_context_menu(true, window, cx);
            }
            return;
        }
        // 2. 重命名当前文件 / 插入表格模态框
        if self.rename_modal.open {
            self.close_rename_modal(window, cx);
            return;
        }
        if self.table_modal.open {
            self.close_table_modal(window, cx);
            return;
        }
        // 3. 快速打开弹窗（Ctrl+P）
        if self.quick_open.open {
            self.close_quick_open(window, cx);
            return;
        }
        // 4. 侧栏上下文菜单与底部上拉菜单
        if self.sidebar.update(cx, |sb, cx| sb.dismiss_menu(cx)) {
            return;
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
        // 7. 内容区字数统计浮层 / 编辑器工具栏菜单
        if self.content_footer.close_word_count(cx) {
            return;
        }
        if self.editor_toolbar.close_menus(cx) {
            return;
        }
        // 8. 查找条
        if self.find.open {
            self.close_find(window, cx);
            return;
        }
        // 9. 侧栏跨文件搜索
        if self.sidebar.update(cx, |sb, cx| sb.dismiss_search(cx)) {
            self.editor.read(cx).focus_view(window);
            return;
        }
        // 10. 编辑器内部层级（表格 / 代码块 / IME / 联想 / 实时块）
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
        self.close_file_menu(cx);
        self.close_view_menu(cx);
        self.close_quick_open(window, cx);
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
        if self.editor.read(cx).readonly
            && matches!(
                cmd,
                Command::Picture
                    | Command::Format(_)
                    | Command::PastePlain
                    | Command::FrontMatter
                    | Command::MathBlock
                    | Command::CodeBlock
                    | Command::TableSource
            )
        {
            self.note("只读模式下无法编辑", cx);
            return;
        }
        match cmd {
            Command::New => self.visit(Destination::New, window, cx),
            Command::NewWindow => self.open_new_window(cx),
            Command::Open => self.open_dialog(window, cx),
            Command::OpenFolder => self
                .sidebar
                .update(cx, |sb, cx| sb.choose_folder_dialog(window, cx)),
            Command::QuickOpen => self.open_quick_open(window, cx),
            Command::Save => self.save(false, None, window, cx),
            Command::SaveAs => self.save(true, None, window, cx),
            Command::Rename => self.open_rename_modal(window, cx),
            Command::ReloadFromDisk => self.reload_from_disk(window, cx),
            Command::RevealFile => self.reveal_current_file(cx),
            Command::Find => self.open_find(window, cx),
            Command::SearchFiles => {
                self.sidebar.update(cx, |sb, cx| sb.open_search(window, cx));
                self.sync_overlay_blocks(cx);
            }
            Command::Source => self.toggle_source_mode(window, cx),
            Command::TogglePreviewMode => self.toggle_preview_mode(window, cx),
            Command::Sidebar => self.toggle_sidebar(window, cx),
            Command::ShowOutline => self.show_outline_panel(cx),
            Command::ShowFileList => self.show_file_list_panel(cx),
            Command::ShowFileTree => self.show_file_tree_panel(cx),
            Command::ToggleStatusBar => self.toggle_status_bar(cx),
            Command::ToggleToolbar => self.toggle_toolbar(cx),
            Command::ToggleFocusMode => self.toggle_focus_mode(cx),
            Command::ToggleTypewriterMode => self.toggle_typewriter_mode(cx),
            Command::ZoomIn => self.step_zoom(1, cx),
            Command::ZoomOut => self.step_zoom(-1, cx),
            Command::ZoomReset => self.reset_zoom(cx),
            Command::ToggleView => self.sidebar.update(cx, |sb, cx| sb.toggle_view_mode(cx)),
            Command::Theme => self.toggle_theme(cx),
            Command::Settings => self.open_settings(window, cx),
            Command::CloseWindow => self.visit(Destination::Close, window, cx),
            Command::Picture => self.import_picture(window, cx),
            Command::Format(fmt) => self
                .editor
                .update(cx, |ed, cx| ed.apply_toolbar_format(fmt, window, cx)),
            Command::CopyMarkdown => self
                .editor
                .update(cx, |ed, cx| ed.copy_as_markdown_cmd(window, cx)),
            Command::CopyHtml => self
                .editor
                .update(cx, |ed, cx| ed.copy_as_html_cmd(window, cx)),
            Command::CopyPlain => self
                .editor
                .update(cx, |ed, cx| ed.copy_plain_cmd(window, cx)),
            Command::PastePlain => self
                .editor
                .update(cx, |ed, cx| ed.paste_as_plain_cmd(window, cx)),
            Command::FrontMatter => {
                self.editor.update(cx, |ed, cx| ed.insert_front_matter(window, cx));
            }
            Command::MathBlock => {
                self.editor
                    .update(cx, |ed, cx| ed.insert_math_block_cmd(window, cx));
            }
            Command::CodeBlock => {
                self.editor
                    .update(cx, |ed, cx| ed.insert_code_block_cmd(window, cx));
            }
            Command::TableSource => {
                self.editor.update(cx, |ed, cx| table::grid_toggle_source(ed, window, cx));
            }
        }
    }

    /// 当前是否存在依附编辑区的非抢占浮层（右键菜单、浮动工具栏菜单、字数统计、文件/视图菜单），
    /// 打开期间保持选区全强度高亮，避免「打开菜单后选区消失」的错觉。
    fn preserve_active_selection(&self) -> bool {
        self.editor_context_menu.open
            || self.editor_toolbar.open_menu.is_some()
            || self.content_footer.word_count_open
            || self.file_menu.open
            || self.view_menu.open
    }

    pub(super) fn sync_overlay_blocks(&mut self, cx: &mut Context<Self>) {
        let sb_visible = self.sidebar.read(cx).visible;
        let sb_width = if sb_visible {
            self.sidebar.read(cx).state.width
        } else {
            0.0
        };
        let blocked = self.palette.open
            || self.quick_open.open
            || self.rename_modal.open
            || self.table_modal.open
            || self.file_menu.open
            || self.view_menu.open
            || self.editor_context_menu.open;
        let preserve_selection = self.preserve_active_selection();
        self.editor.update(cx, |ed, cx| {
            ed.set_sidebar_reserved_width(sb_width);
            ed.set_overlay_state(blocked, preserve_selection, cx);
        });
    }

    fn handle_page_scroll(&mut self, direction: f32, cx: &mut Context<Self>) {
        if self.quick_open.open {
            if self.quick_open.scroll.page_scroll(direction) {
                cx.notify();
            }
            return;
        }
        if self.palette.open {
            if self.palette.scroll.page_scroll(direction) {
                cx.notify();
            }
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
        if self.quick_open.open {
            self.quick_open.scroll.advance(window);
        }
        let vp_now = window.viewport_size();
        if self.last_viewport_size.is_some_and(|prev| prev != vp_now)
            && self.editor_context_menu.open
        {
            self.editor_context_menu.close(cx);
            self.sync_overlay_blocks(cx);
        }
        self.last_viewport_size = Some(vp_now);
        // 幂等同步依附编辑区的浮层状态（覆盖工具栏菜单与字数统计等直接改状态的路径）
        let preserve_selection = self.preserve_active_selection();
        if self.editor.read(cx).preserve_active_selection != preserve_selection {
            self.editor.update(cx, |ed, cx| {
                ed.set_preserve_active_selection(preserve_selection, cx);
            });
        }
        let theme = *cx.theme();
        let entity = cx.entity().clone();

        let (doc_dirty, stats, lines, source_mode, sel_gen, sel_rev, selection, md_opts) = {
            let ed = self.editor.read(cx);
            (
                ed.editor.doc.is_dirty(),
                ed.editor.stats,
                ed.editor.doc.line_count(),
                ed.editor.source,
                ed.editor.generation,
                ed.editor.doc.revision(),
                ed.editor.selection,
                ed.markdown_options,
            )
        };
        let selection_stats = if selection.range().is_empty() {
            self.selection_stats_cache = None;
            None
        } else if let Some(cached) = self.selection_stats_cache
            && cached.generation == sel_gen
            && cached.revision == sel_rev
            && cached.selection == selection
            && cached.source_mode == source_mode
            && cached.markdown_options == md_opts
        {
            cached.stats
        } else {
            let computed = {
                let ed = self.editor.read(cx);
                let sel_range = selection.range();
                if sel_range.len() > 256 * 1024 {
                    let s = pumice_core::count_plain_stats(&ed.editor.doc.slice(sel_range));
                    Some(SelectionStats {
                        words: s.words,
                        chars: s.chars,
                    })
                } else {
                    count_selection_stats(&ed.editor.doc, selection, source_mode, md_opts)
                }
            };
            self.selection_stats_cache = Some(SelectionStatsCache {
                generation: sel_gen,
                revision: sel_rev,
                selection,
                source_mode,
                markdown_options: md_opts,
                stats: computed,
            });
            computed
        };
        let sb = self.sidebar.read(cx);
        let sidebar_visible = sb.visible;
        let sidebar_outline = sb.show_outline;
        let sidebar_search = sb.state.search_open;
        let sidebar_view_mode = sb.settings.view_mode;
        let sidebar_raw_w = sb.state.width;
        let sidebar_generation = sb.generation;
        let sidebar_w = if sidebar_visible { sidebar_raw_w } else { 0.0 };
        let content_w = (f32::from(window.viewport_size().width) - sidebar_w).max(0.0);
        let sidebar_overlay = self.sidebar.update(cx, |sb, cx| sb.render_overlays(window, cx));

        let titlebar = render_titlebar(
            TitlebarProps {
                doc_name: self.session.display_name(),
                dirty: doc_dirty,
                file_menu_open: self.file_menu.open,
                file_menu_trigger_bounds: self.file_menu.trigger_bounds.clone(),
                view_menu_open: self.view_menu.open,
                view_menu_trigger_bounds: self.view_menu.trigger_bounds.clone(),
                sidebar_open: sidebar_visible,
                sidebar_width: sidebar_raw_w,
                sidebar_generation,
                is_dark: theme.dark,
                is_maximized: window.is_maximized(),
            },
            &entity,
            cx,
        );

        let show_status_bar = self.session.settings.display.show_status_bar;
        let show_toolbar = self.session.settings.display.show_toolbar;
        let footer_props = ContentFooterProps {
            stats,
            lines,
            selection: selection_stats,
            source_mode,
            dirty: doc_dirty,
            saving: self.session.saving,
            conflict: self.session.conflict,
            wide: content_w >= metrics::CONTENT_FOOTER_WIDE_W,
            words_per_minute: self.session.settings.display.effective_words_per_minute(),
        };
        let toolbar_snapshot = (show_toolbar && !self.editor_toolbar.hint_mode)
            .then(|| self.editor.read(cx).toolbar_snapshot(cx));
        if let Some(snap) = toolbar_snapshot {
            self.editor_toolbar.last_snapshot = Some(snap);
        }

        let main_area: AnyElement = {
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
                        .when(show_status_bar, |el| {
                            el.child(render_content_footer(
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
                            )
                        })
                        .when(show_toolbar || self.editor_toolbar.hint_mode, |el| {
                            el.child(render_editor_toolbar(
                                toolbar_snapshot.unwrap_or_default(),
                                &self.editor_toolbar,
                                show_status_bar,
                                content_w,
                                &entity,
                                window,
                                cx,
                            ))
                        }),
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
                this.sidebar.update(cx, |sb, cx| sb.open_search(window, cx));
                this.sync_overlay_blocks(cx);
            }))
            .on_action(cx.listener(|this, _: &OpenFolder, window, cx| {
                this.sidebar
                    .update(cx, |sb, cx| sb.choose_folder_dialog(window, cx));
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
            .on_action(cx.listener(|this, _: &NewWindow, _, cx| {
                this.open_new_window(cx);
            }))
            .on_action(cx.listener(|this, _: &QuickOpen, window, cx| {
                this.open_quick_open(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleFileMenu, _, cx| {
                this.toggle_file_menu(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleViewMenu, _, cx| {
                this.toggle_view_menu(cx);
            }))
            .on_action(cx.listener(|this, _: &ShowOutline, _, cx| {
                this.show_outline_panel(cx);
            }))
            .on_action(cx.listener(|this, _: &ShowFileList, _, cx| {
                this.show_file_list_panel(cx);
            }))
            .on_action(cx.listener(|this, _: &ShowFileTree, _, cx| {
                this.show_file_tree_panel(cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.open_settings(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| {
                this.step_zoom(1, cx);
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| {
                this.step_zoom(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| {
                this.reset_zoom(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleStatusBar, _, cx| {
                this.toggle_status_bar(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleToolbar, _, cx| {
                this.toggle_toolbar(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleFocusMode, _, cx| {
                this.toggle_focus_mode(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleTypewriterMode, _, cx| {
                this.toggle_typewriter_mode(cx);
            }))
            .on_action(cx.listener(|this, _: &TogglePreviewMode, window, cx| {
                this.toggle_preview_mode(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseWindow, window, cx| {
                this.visit(Destination::Close, window, cx);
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
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style
                    .border_2()
                    .border_color(theme::fade(theme.accent.primary, 0.72))
            })
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.handle_external_drop(paths.paths(), window, cx);
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let mut resized = false;
                this.sidebar.update(cx, |sb, cx| {
                    resized = sb.handle_resize_move(event, cx);
                });
                if resized {
                    let w = if this.sidebar.read(cx).visible {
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
        if let Some(quick_open_el) = self.quick_open.render(&entity, cx) {
            root = root.child(quick_open_el);
        }
        if let Some(rename_el) = self.rename_modal.render(&entity, cx) {
            root = root.child(rename_el);
        }
        if let Some(table_el) = self.table_modal.render(&entity, window, cx) {
            root = root.child(table_el);
        }
        if let Some(file_menu_el) = self.file_menu.render(
            self.session.path.is_some(),
            self.session.conflict,
            &self.session.settings.recent,
            window.viewport_size(),
            &entity,
            cx,
        ) {
            root = root.child(file_menu_el);
        }
        if let Some(view_menu_el) = self.view_menu.render(
            ViewMenuProps {
                sidebar_visible,
                sidebar_outline,
                sidebar_search,
                sidebar_view_mode,
                source_mode,
                readonly: self.editor.read(cx).readonly,
                focus_mode: self.session.settings.editor.focus_mode,
                typewriter_mode: self.session.settings.editor.typewriter_mode,
                show_status_bar,
                show_toolbar_active: show_toolbar && !self.editor_toolbar.hint_mode,
                is_actual_size: self.session.settings.display.zoom_percent() == 100,
            },
            &entity,
            cx,
        ) {
            root = root.child(view_menu_el);
        }
        if let Some(ctx_menu_el) =
            self.editor_context_menu
                .render(window.viewport_size(), &entity, cx)
        {
            root = root.child(ctx_menu_el);
        }
        if let Some(toast_el) = self.toast.render(show_status_bar, cx) {
            root = root.child(toast_el);
        }
        if window.is_window_active()
            && let Some(tooltip_el) = crate::ui::render_active_tooltip(cx)
        {
            root = root.child(tooltip_el);
        }

        root
    }
}

#[allow(dead_code)]
fn _use_selection(_: Selection) {}
