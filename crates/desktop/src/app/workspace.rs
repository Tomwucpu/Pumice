//! 顶层应用编排壳 `Workspace`：组合独立特征实体并协调窗口焦点、快捷键、Esc 栈与弹窗仲裁。

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    time::Duration,
};

use gpui::{prelude::*, *};
use pumice_core::{Selection, overlaps_sorted_ranges};
use pumice_storage::{
    Appearance, AppearanceSettings, DEFAULT_ZOOM_FACTOR, Draft, DropFolderAction,
    DropMarkdownAction, DropOtherAction, SUPPORTED_EXTENSIONS, Settings, StartupAction,
    extract_front_matter_yaml, format_image_markdown_destination, format_image_reference_with_yaml,
    parse_file_uri_path, read_document, rename_entry, reveal_in_explorer,
};

use super::{
    AppHub, WindowLaunch,
    content_footer::{
        ContentFooterProps, ContentFooterState, render_content_footer, render_word_count_popover,
    },
    drop::{
        DroppedBinaryImage, DroppedKind, DroppedWebImage, HtmlMediaItem, ResolvedDropAction,
        classify_dropped_path, classify_ole_drop_payload, extract_html_media,
        format_markdown_image_snippet, format_markdown_link, join_dropped_snippets,
        needs_leading_space_before_image,
    },
    editor_context_menu::EditorContextMenuState,
    editor_toolbar::{EditorToolbarState, render_editor_toolbar},
    empty_workspace::render_empty_workspace,
    file_menu::FileMenuState,
    files::{
        AutoSaveCommit, CloseSequence, Destination, DocumentTab, LocalImagePlan, PaneId,
        PaneState, TabDocState, TabId, WindowSession,
    },
    find_bar::{FindBarState, FindDocument, FindRequest, FindText},
    image_folder_modal::{
        ImageFolderModalState, PendingImageBatchKind, PendingImageCopyBatch, PendingImageCopyItem,
        PendingWebDownloadItem,
    },
    palette::{Command, PaletteState},
    quick_open::QuickOpenState,
    rename_modal::RenameModalState,
    sidebar_hover::{
        HoverAction, HoverEvalInput, SIDEBAR_HOVER_CLOSE_MS, SIDEBAR_HOVER_OPEN_MS,
        SidebarHoverState, decide_hover_action, should_dismiss_on_mouse_down,
    },
    table_modal::InsertTableModalState,
    tabs_bar::TabsBarState,
    titlebar::{TitlebarProps, render_titlebar},
    toast::ToastState,
    view_menu::{ViewMenuProps, ViewMenuState},
    zoom_bar::ZoomBarState,
};
#[path = "panes.rs"]
mod panes;
use panes::{ClosingTabs, SplitState, build_tab};

use crate::features::{
    editor::{
        EditorEvent, EditorToolbarSnapshot, EditorView, PrebuiltDocument, SelectionStats,
        count_selection_stats,
    },
    outline::{OutlineEvent, OutlineView},
    sidebar::{DraggedEntry, SidebarEvent, SidebarView},
    table,
};
use crate::ui::{
    actions::{
        CloseWindow, Dismiss, Find, InsertPicture, New, NewWindow, Open, OpenFolder, OpenSettings,
        PageDown, PageUp, Palette, QuickOpen, Replace, Save, SaveAs, SearchFiles, ShowFileList,
        ShowFileTree, ShowOutline, ToggleFileMenu, ToggleFocusMode, TogglePreviewMode,
        ToggleSidebar, ToggleSource, ToggleStatusBar, ToggleToolbar, ToggleTypewriterMode,
        ToggleViewMenu, ZoomIn, ZoomOut, ZoomReset,
    },
    file_dialog,
    theme::{self, ActiveTheme, EditorScale, metrics},
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct SelectionStatsKey {
    tab_id: TabId,
    generation: u64,
    revision: u64,
    selection: Selection,
    source_mode: bool,
    markdown_options: pumice_core::MarkdownOptions,
}

impl SelectionStatsKey {
    fn new(tab_id: TabId, view: &EditorView) -> Self {
        let ed = &view.editor;
        Self {
            tab_id,
            generation: ed.generation,
            revision: ed.doc.revision(),
            selection: ed.selection,
            source_mode: ed.source,
            markdown_options: view.markdown_options,
        }
    }
}

#[derive(Clone, Copy)]
struct SelectionStatsCache {
    key: SelectionStatsKey,
    stats: Option<SelectionStats>,
}

pub struct Workspace {
    pub(super) left: PaneState,
    pub(super) right: PaneState,
    pub(super) split: SplitState,
    pub(super) tabs_bar: TabsBarState,
    next_tab_id: u64,
    pub(super) workspace_focus: FocusHandle,
    close_sequence: Option<ClosingTabs>,
    pub sidebar: Entity<SidebarView>,
    sidebar_view: AnyView,
    sidebar_hover: SidebarHoverState,
    pub outline: Entity<OutlineView>,
    pub session: WindowSession,
    pub find: FindBarState,
    pub palette: PaletteState,
    pub quick_open: QuickOpenState,
    pub rename_modal: RenameModalState,
    pub table_modal: InsertTableModalState,
    pub image_folder_modal: ImageFolderModalState,
    pub file_menu: FileMenuState,
    pub view_menu: ViewMenuState,
    pub content_footer: ContentFooterState,
    pub editor_toolbar: EditorToolbarState,
    pub editor_context_menu: EditorContextMenuState,
    pub toast: ToastState,
    pub zoom_bar: ZoomBarState,
    last_viewport_size: Option<Size<Pixels>>,
    last_window_title: String,
    selection_stats_cache: Option<SelectionStatsCache>,
    selection_stats_task: Option<Task<()>>,
    selection_stats_pending: Option<SelectionStatsKey>,
    /// 当前窗口是否正在执行对外原生 OLE 拖放（用于防重入及拦截拖回同一窗口的自投）。
    pub(super) external_drag_active: bool,
    /// 外部跨进程 OLE 拖入悬停期间是否显示窗口高亮边框。
    external_drop_hover: bool,
    /// 外部拖入悬停期间最近一次上报的窗口坐标（用于释放时命中分屏窗格与插入偏移）。
    last_external_drop_pos: Option<Point<Pixels>>,
    _ole_drop_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(
        window_id: u64,
        launch: WindowLaunch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let session = WindowSession::new(window_id, AppHub::settings(cx).clone());
        let resolved = theme::resolve_theme(session.settings.appearance, window);
        cx.set_global(resolved);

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
        let sidebar_view = AnyView::from(sidebar.clone());
        let initial_sidebar_w = if sidebar_visible {
            sidebar.read(cx).state.width
        } else {
            0.
        };
        let start_empty = matches!(
            (&launch, session.settings.file.startup_action),
            (
                WindowLaunch::Primary { initial: None },
                StartupAction::RestoreLastFilesAndFolders
            )
        ) && session.settings.workspace_session.empty_session
            && !session
                .settings
                .workspace_session
                .left_tabs
                .iter()
                .chain(&session.settings.workspace_session.right_tabs)
                .any(|p| p.is_file());
        let (left, next_tab_id) = if start_empty {
            (PaneState::default(), 1)
        } else {
            let first_id = TabId(1);
            let first = build_tab(&session, first_id, 1, initial_sidebar_w, window, cx);
            (
                PaneState {
                    tabs: vec![first],
                    active_id: first_id,
                },
                2,
            )
        };

        let find = FindBarState::new(cx);
        let palette = PaletteState::new(cx);
        let quick_open = QuickOpenState::new(cx);
        let rename_modal = RenameModalState::new(cx);
        let table_modal = InsertTableModalState::new(cx);
        let image_folder_modal = ImageFolderModalState::new(cx);
        let file_menu = FileMenuState::default();
        let view_menu = ViewMenuState::default();
        let editor_context_menu = EditorContextMenuState::new(cx);

        let mut subscriptions = vec![
            cx.subscribe_in(&outline, window, |this, _, event, window, cx| match event {
                OutlineEvent::JumpTo(offset) => {
                    if let Some(ed) = this.active_editor() {
                        ed.update(cx, |ed, cx| {
                            ed.scroll_top_preserving_caret(*offset, window, cx)
                        });
                    }
                }
            }),
            cx.subscribe_in(&sidebar, window, |this, _, event, window, cx| match event {
                SidebarEvent::OpenFile(path) => {
                    this.visit(Destination::Open(path.clone()), window, cx);
                }
                SidebarEvent::OpenFileSilent(path) => {
                    this.open_file_silent(path.clone(), None, window, cx);
                }
                SidebarEvent::OpenFileInOtherPane(path) => {
                    if !this.has_tabs() {
                        this.open_file_in_pane(PaneId::Left, path.clone(), None, window, cx);
                        return;
                    }
                    let target = this.split.focused.other();
                    if let Some(id) = this.find_open_tab(path) {
                        if this.pane_of(id).is_some_and(|(pane, _)| pane == target) {
                            this.activate_tab(id, window, cx);
                        } else {
                            this.move_tab_to_pane(
                                id,
                                target,
                                this.pane(target).tabs.len(),
                                window,
                                cx,
                            );
                        }
                    } else {
                        this.open_file_in_pane(target, path.clone(), None, window, cx);
                    }
                }
                SidebarEvent::OpenFileInNewWindow(path) => {
                    AppHub::open_workspace_window(WindowLaunch::OpenFile(path.clone()), cx);
                }
                SidebarEvent::OpenFileAt { path, offset } => {
                    this.visit(Destination::OpenAt(path.clone(), *offset), window, cx);
                }
                SidebarEvent::OpenFileAtSilent { path, offset } => {
                    this.open_file_silent(path.clone(), Some(*offset), window, cx);
                }
                SidebarEvent::NewDocument => {
                    this.visit(Destination::New, window, cx);
                }
                SidebarEvent::SettingsChanged(change) => {
                    this.save_settings(|settings| change.apply_to(&mut settings.sidebar), cx);
                    let w = if this.sidebar.read(cx).visible {
                        this.sidebar.read(cx).state.width
                    } else {
                        0.0
                    };
                    for tab in this.all_tabs() {
                        tab.editor
                            .update(cx, |ed, _| ed.set_sidebar_reserved_width(w));
                    }
                }
                SidebarEvent::FileRenamed { from, to, is_dir } => {
                    this.update_paths_after_rename(from, to, *is_dir, window, cx);
                }
                SidebarEvent::FileTrashed(trashed) => {
                    this.update_paths_after_trash(trashed, cx);
                    AppHub::broadcast_file_trashed(this.session.window_id, trashed, cx);
                    this.update_title(window);
                }
                SidebarEvent::Toast(msg) => this.toast.show(msg.clone(), cx),
                SidebarEvent::Notice(msg) => this.note(msg.clone(), cx),
                SidebarEvent::FocusEditor => {
                    this.focus_active_editor(window, cx);
                }
                SidebarEvent::BlurToEditor(cleared_focus) => {
                    let sidebar_focused = this.sidebar.read(cx).has_focus(window, cx)
                        || cleared_focus
                            .as_ref()
                            .is_some_and(|handle| handle.is_focused(window));
                    if sidebar_focused {
                        this.focus_active_editor(window, cx);
                    }
                }
            }),
        ];

        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| {
                if this.session.closing {
                    return true;
                }
                let weak = weak.clone();
                window.defer(cx, move |window, cx| {
                    _ = weak.update(cx, |this, cx| {
                        this.start_close(CloseSequence::CloseWindow, window, cx)
                    });
                });
                false
            })
            .unwrap_or(true)
        });

        subscriptions.push(cx.observe_window_bounds(window, |this, window, cx| {
            this.capture_window_bounds(window, true, cx);
        }));

        subscriptions.push(cx.observe(&find.field, |this, field, cx| {
            let version = field.read(cx).content_version();
            if version == this.find.last_query_version {
                return;
            }
            this.find.last_query_version = version;
            if !this.find.open {
                return;
            }
            let query = field.read(cx).text();
            if query.is_empty() {
                this.find.clear_results();
                if let Some(ed) = this.active_editor() {
                    ed.update(cx, |ed, cx| {
                        ed.editor.hits.clear();
                        ed.editor.hit = None;
                        cx.notify();
                    });
                }
                cx.notify();
            } else {
                this.find.submitted_query = Some(query);
                this.refresh_find(false, true, cx);
            }
        }));

        subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                if let Some(id) = this.active_tab_id() {
                    this.check_tab_disk(id, cx);
                }
            } else {
                crate::ui::dismiss_tooltip(cx);
                if !this.sidebar.read(cx).modal_busy {
                    this.dismiss_floating_sidebar(false, cx);
                }
            }
        }));

        subscriptions.push(cx.observe_window_appearance(window, |this, window, cx| {
            if this.session.settings.appearance == Appearance::System {
                let next = theme::resolve_theme(Appearance::System, window);
                this.apply_theme(next, cx);
            }
        }));

        cx.on_next_frame(window, move |this, window, cx| match launch {
            WindowLaunch::NewBlank => this.focus_active_editor(window, cx),
            WindowLaunch::OpenFile(path) => this.open(path, window, cx),
            WindowLaunch::Primary { initial } => {
                if let Some(store) = &this.session.store
                    && let Err(error) = store.cleanup_obsolete_drafts()
                {
                    this.note(format!("无法清理旧版草稿：{error:#}"), cx);
                }
                let pending = this
                    .session
                    .store
                    .as_ref()
                    .and_then(|store| store.list_pending_drafts().ok())
                    .unwrap_or_default();
                this.offer_next_recovery(pending.into(), initial, false, window, cx);
            }
        });

        let ole_drop_task = match crate::ui::ole_drop::install_drop_target(window) {
            Ok(rx) => Some(cx.spawn_in(window, async move |weak, cx| {
                while let Some(event) = rx.recv().await {
                    let updated = weak.update_in(cx, |this, window, cx| match event {
                        crate::ui::ole_drop::OleDropEvent::Enter { position }
                        | crate::ui::ole_drop::OleDropEvent::Over { position } => {
                            if this.external_drag_active {
                                return;
                            }
                            this.external_drop_hover = true;
                            this.last_external_drop_pos = Some(position);
                            this.update_external_drop_indicator(position, cx);
                            cx.notify();
                        }
                        crate::ui::ole_drop::OleDropEvent::Leave => {
                            this.external_drop_hover = false;
                            this.clear_external_drop_indicator(cx);
                            cx.notify();
                        }
                        crate::ui::ole_drop::OleDropEvent::Drop { position, payload } => {
                            this.external_drop_hover = false;
                            this.clear_external_drop_indicator(cx);
                            this.handle_ole_drop(payload, position, window, cx);
                            cx.notify();
                        }
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            })),
            Err(_) => None,
        };

        let mut work = Self {
            left,
            right: PaneState::default(),
            split: SplitState::default(),
            tabs_bar: TabsBarState::default(),
            next_tab_id,
            workspace_focus: cx.focus_handle(),
            close_sequence: None,
            sidebar,
            sidebar_view,
            sidebar_hover: SidebarHoverState::default(),
            outline,
            session,
            find,
            palette,
            quick_open,
            rename_modal,
            table_modal,
            image_folder_modal,
            file_menu,
            view_menu,
            content_footer: ContentFooterState::default(),
            editor_toolbar: EditorToolbarState::default(),
            editor_context_menu,
            toast: ToastState::default(),
            zoom_bar: ZoomBarState::default(),
            last_viewport_size: None,
            last_window_title: String::new(),
            selection_stats_cache: None,
            selection_stats_task: None,
            selection_stats_pending: None,
            external_drag_active: false,
            external_drop_hover: false,
            last_external_drop_pos: None,
            _ole_drop_task: ole_drop_task,
            _subscriptions: subscriptions,
        };
        work.update_title(window);
        work
    }

    pub fn update_title(&mut self, window: &mut Window) {
        let title = match self.active_tab() {
            Some(tab) => format!("{} — Pumice", tab.doc.display_name()),
            None => "Pumice".to_string(),
        };
        if self.last_window_title != title {
            window.set_window_title(&title);
            self.last_window_title = title;
        }
    }

    pub fn note(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        let message = message.into();
        self.session.notice = Some(message.clone());
        self.toast.show(message, cx);
    }

    /// 刷新当前窗口编辑器渲染缓存及侧栏、大纲、设置等缓存子视图以应用新主题。
    pub fn refresh_theme_views(&mut self, cx: &mut Context<Self>) {
        for tab in self.all_tabs() {
            tab.editor.update(cx, |ed, cx| ed.clear_render_cache(cx));
        }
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
        self.save_settings(|settings| settings.appearance = appearance, cx);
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
        let current = &AppHub::settings(cx).window;
        let new_size = (w.is_finite()
            && h.is_finite()
            && w >= pumice_storage::WINDOW_MIN_WIDTH
            && h >= pumice_storage::WINDOW_MIN_HEIGHT
            && ((current.width - w).abs() > 0.5 || (current.height - h).abs() > 0.5))
            .then(|| (w.round(), h.round()));
        let new_maximized = next_maximized.filter(|maximized| current.maximized != *maximized);
        if new_size.is_none() && new_maximized.is_none() {
            return;
        }
        self.session.update_window_bounds_settings(
            |settings| {
                if let Some((width, height)) = new_size {
                    settings.window.width = width;
                    settings.window.height = height;
                }
                if let Some(maximized) = new_maximized {
                    settings.window.maximized = maximized;
                }
            },
            cx,
        );
        if debounced {
            AppHub::schedule_save_settings(cx);
        }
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
            if !settings.sidebar.hover_reveal {
                self.dismiss_floating_sidebar(false, cx);
            }
        }
        if prev.editor != settings.editor || prev.markdown != settings.markdown {
            let opts = self.session.markdown_options();
            let edit_opts = self.session.edit_options();
            let editor_cfg = settings.editor;
            let md_cfg = settings.markdown.clone();
            for tab in self.all_tabs() {
                tab.editor.update(cx, |ed, cx| {
                    if prev.editor != settings.editor {
                        ed.apply_editor_settings(editor_cfg, edit_opts.clone(), cx);
                    }
                    if prev.markdown != settings.markdown {
                        ed.apply_markdown_settings(md_cfg.clone(), opts, edit_opts.clone(), cx);
                    }
                });
            }
        }
        if prev.file.auto_save != settings.file.auto_save {
            for tab in self.all_tabs_mut() {
                if tab.editor.read(cx).editor.doc.is_dirty() {
                    tab.doc.schedule_auto_save(settings.file.auto_save, cx);
                } else {
                    tab.doc.auto_save_timer.take();
                }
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
        for tab in self.all_tabs() {
            tab.editor.update(cx, |ed, cx| {
                ed.set_scale(scale, cx);
                ed.set_zoom_by_mouse(display.zoom_by_mouse);
                ed.apply_layout_display_settings(
                    display.show_live_line_numbers,
                    display.content_width_mode,
                    display.effective_content_width_percent(),
                    cx,
                );
                ed.set_bottom_inset(bottom_inset, cx);
            });
        }
        if !display.show_status_bar {
            self.content_footer.close_word_count(cx);
        }
        if !display.show_toolbar {
            self.editor_toolbar.close_menus(cx);
            self.editor_toolbar.reset_hint_mode();
        }
    }

    fn save_settings(&mut self, update: impl FnOnce(&mut Settings), cx: &mut Context<Self>) {
        self.session.update_settings(update, cx);
        if let Err(err) = AppHub::flush_settings(cx) {
            self.note(format!("无法保存设置：{err:#}"), cx);
        }
    }

    fn change_display(
        &mut self,
        update: impl FnOnce(&mut AppearanceSettings),
        cx: &mut Context<Self>,
    ) {
        self.save_settings(|settings| update(&mut settings.display), cx);
        self.sync_display_settings(cx);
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
        let clamped = factor.clamp(
            pumice_storage::MIN_ZOOM_FACTOR,
            pumice_storage::MAX_ZOOM_FACTOR,
        );
        let current = self.session.settings.display.effective_zoom_factor();
        if (current - clamped).abs() > 1e-4 {
            self.change_display(|display| display.zoom_factor = clamped, cx);
        }
        let pct = self.session.settings.display.zoom_percent();
        self.toast.clear();
        self.zoom_bar.sync_edit_text(pct, cx);
        self.zoom_bar.show(cx);
    }

    pub fn begin_zoom_bar_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pct = self.session.settings.display.zoom_percent();
        self.zoom_bar.begin_edit(pct, window, cx);
    }

    pub fn commit_zoom_bar_edit(
        &mut self,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(target) = self.zoom_bar.commit_edit(window, restore_focus, cx) {
            self.set_zoom_factor(target, cx);
        }
    }

    pub fn cancel_zoom_bar_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_bar.cancel_edit(window, cx);
    }

    pub fn toggle_status_bar(&mut self, cx: &mut Context<Self>) {
        self.change_display(
            |display| display.show_status_bar = !display.show_status_bar,
            cx,
        );
    }

    pub fn toggle_toolbar(&mut self, cx: &mut Context<Self>) {
        let next = !self.session.settings.display.show_toolbar;
        if next {
            self.editor_toolbar.reset_hint_mode();
        }
        self.change_display(|display| display.show_toolbar = next, cx);
    }

    pub fn toggle_live_line_numbers(&mut self, cx: &mut Context<Self>) {
        self.change_display(
            |display| display.show_live_line_numbers = !display.show_live_line_numbers,
            cx,
        );
    }

    pub fn toggle_focus_mode(&mut self, cx: &mut Context<Self>) {
        let next = !self.session.settings.editor.focus_mode;
        self.save_settings(|settings| settings.editor.focus_mode = next, cx);
        let edit_opts = self.session.edit_options();
        let cfg = self.session.settings.editor;
        for tab in self.all_tabs() {
            tab.editor.update(cx, |ed, cx| {
                ed.apply_editor_settings(cfg, edit_opts.clone(), cx)
            });
        }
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
        self.save_settings(|settings| settings.editor.typewriter_mode = next, cx);
        let edit_opts = self.session.edit_options();
        let cfg = self.session.settings.editor;
        for tab in self.all_tabs() {
            tab.editor.update(cx, |ed, cx| {
                ed.apply_editor_settings(cfg, edit_opts.clone(), cx)
            });
        }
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
            self.change_display(|display| display.show_toolbar = false, cx);
        } else {
            cx.notify();
        }
    }

    pub fn open_new_window(&mut self, cx: &mut Context<Self>) {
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
            self.session
                .update_settings(|settings| settings.file.has_launched = true, cx);
            AppHub::schedule_save_settings(cx);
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
                if self.restore_workspace(window, cx) {
                    return;
                }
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
        self.sidebar_hover.cancel_all();
        self.sidebar.update(cx, |s, cx| s.toggle_visible(cx));
        self.sync_overlay_blocks(cx);
        cx.notify();
    }

    pub fn toggle_source_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::ui::dismiss_tooltip(cx);
        if let Some(ed) = self.active_editor() {
            ed.update(cx, |ed, cx| ed.toggle_source(window, cx));
        }
    }

    pub fn toggle_preview_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ed) = self.active_editor().cloned() else {
            return;
        };
        if ed.read(cx).readonly {
            ed.update(cx, |ed, cx| ed.set_readonly(false, window, cx));
            self.note("已退出只读模式", cx);
            cx.notify();
            return;
        }
        if self.session.modal {
            return;
        }
        ed.update(cx, |ed, cx| table::grid_commit(ed, window, cx));
        if !ed.read(cx).editor.doc.is_dirty() {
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
        let Some(ed) = self.active_editor().cloned() else {
            return;
        };
        self.editor_toolbar.close_menus(cx);
        if self.editor_context_menu.open {
            self.close_editor_context_menu(false, window, cx);
        }
        ed.update(cx, |ed, cx| ed.set_readonly(true, window, cx));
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
        match next {
            Destination::Open(path) => self.open(path, window, cx),
            Destination::OpenAt(path, offset) => {
                self.open_file_in_pane(self.split.focused, path, Some(offset), window, cx)
            }
            Destination::EnterPreview => self.enter_preview_mode(window, cx),
            Destination::New => self.new_tab(self.split.focused, window, cx),
            Destination::Close => self.start_close(CloseSequence::CloseWindow, window, cx),
            Destination::ContinueClose => self.advance_close(window, cx),
        }
    }

    fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.open_file_in_pane(self.split.focused, path, None, window, cx);
    }

    fn find_open_tab(&self, path: &Path) -> Option<TabId> {
        let key = super::files::document_path_key(path);
        self.all_tabs()
            .find(|tab| {
                tab.doc
                    .path
                    .iter()
                    .chain(&tab.doc.opening_path)
                    .any(|candidate| super::files::document_path_key(candidate) == key)
            })
            .map(|tab| tab.id)
    }

    fn reusable_tab(&self, pane: PaneId, cx: &App) -> Option<TabId> {
        let tab = self.pane(pane).active()?;
        let doc = &tab.editor.read(cx).editor.doc;
        (tab.doc.path.is_none() && tab.doc.open_task.is_none() && !doc.is_dirty() && doc.is_empty())
            .then_some(tab.id)
    }

    fn open_file_in_pane(
        &mut self,
        pane: PaneId,
        path: PathBuf,
        caret: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.modal || self.close_sequence.is_some() {
            return;
        }
        let path = std::path::absolute(&path).unwrap_or(path);
        if let Some(id) = self.find_open_tab(&path) {
            self.activate_tab(id, window, cx);
            if let Some(offset) = caret
                && let Some(tab) = self.tab_by_id_mut(id)
            {
                if tab.doc.open_task.is_some() {
                    tab.doc.opening_caret = Some(offset);
                } else {
                    tab.editor
                        .update(cx, |ed, cx| ed.jump_top(offset, window, cx));
                    self.workspace_focus.focus(window);
                }
            }
            return;
        }
        let was_empty = !self.has_tabs();
        let pane = if was_empty { PaneId::Left } else { pane };
        let id = self
            .reusable_tab(pane, cx)
            .unwrap_or_else(|| {
                let id = self.create_tab(pane, window, cx);
                self.tabs_bar.mark_tab_entered(id);
                id
            });
        if pane == PaneId::Right {
            self.enable_split();
        }
        if was_empty {
            self.pane_mut(pane).active_id = id;
            self.split.focused = pane;
            self.workspace_focus.focus(window);
            self.sync_active_tab(window, cx);
        } else {
            self.activate_tab(id, window, cx);
        }
        self.start_open(id, path, caret, false, window, cx);
    }

    fn start_open(
        &mut self,
        id: TabId,
        path: PathBuf,
        caret: Option<usize>,
        reload: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let options = self.session.markdown_options();
        let Some(tab) = self.tab_by_id_mut(id) else {
            return;
        };
        tab.doc.auto_save_timer.take();
        tab.finish_auto_save(cx);
        let content_width = tab.editor.read(cx).fallback_content_width();
        let ed = &tab.editor.read(cx).editor;
        let (generation, revision) = (ed.generation, ed.doc.revision());
        tab.doc.open_seq += 1;
        let seq = tab.doc.open_seq;
        tab.doc.opening_path = Some(path.clone());
        tab.doc.opening_caret = caret;
        let read_path = path.clone();
        tab.doc.open_task = Some(cx.spawn_in(window, async move |weak, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let file = read_document(&read_path)?;
                    let prebuilt =
                        PrebuiltDocument::build_with_width(&file.source, options, content_width);
                    anyhow::Ok((file.bom, file.hash, prebuilt))
                })
                .await;
            _ = weak.update_in(cx, |this, window, cx| {
                let Some(tab) = this.tab_by_id_mut(id) else {
                    return;
                };
                if tab.doc.open_seq != seq {
                    return;
                }
                tab.doc.open_task = None;
                tab.doc.opening_path = None;
                let offset = tab.doc.opening_caret.take().unwrap_or(0);
                let ed = &tab.editor.read(cx).editor;
                if ed.generation != generation || ed.doc.revision() != revision {
                    this.note("文档已修改，已取消后台载入。", cx);
                } else {
                    match loaded {
                        Ok((bom, hash, prebuilt)) => {
                            this.apply_prebuilt_load(
                                id,
                                path.clone(),
                                bom,
                                hash,
                                prebuilt,
                                offset,
                                window,
                                cx,
                            );
                            if reload {
                                this.toast.show("已从磁盘重新加载", cx);
                            } else {
                                this.session.add_recent(&path, cx);
                                if !this.sidebar.read(cx).state.root.is_some()
                                    && let Some(parent) = path.parent()
                                {
                                    this.sidebar.update(cx, |sb, cx| {
                                        sb.mount_folder(parent.to_path_buf(), true, cx)
                                    });
                                }
                            }
                        }
                        Err(error) => this.note(format!("{error:#}"), cx),
                    }
                }
                if this.active_tab_id() == Some(id) {
                    this.sync_active_tab(window, cx);
                }
                cx.notify();
            });
        }));
        if self.active_tab_id() == Some(id) {
            self.sync_active_tab(window, cx);
        }
        cx.notify();
    }

    /// 将后台预构建文档回填到发起读取的标签。
    #[allow(clippy::too_many_arguments)]
    fn apply_prebuilt_load(
        &mut self,
        id: TabId,
        path: PathBuf,
        bom: bool,
        hash: [u8; 32],
        prebuilt: PrebuiltDocument,
        caret: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tab_by_id_mut(id) else {
            return;
        };
        tab.doc.discard_draft(cx);
        tab.doc.path = Some(path.clone());
        tab.doc.bom = bom;
        tab.doc.hash = Some(hash);
        tab.doc.conflict = false;
        tab.editor.update(cx, |ed, cx| {
            ed.load_prebuilt_document(Some(path), prebuilt, caret, window, cx)
        });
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
        if !self.has_tabs() {
            let id = self.create_tab(PaneId::Left, window, cx);
            self.left.active_id = id;
            self.split.focused = PaneId::Left;
        }
        let Some(id) = self.active_tab_id() else {
            return;
        };
        if let Some(tab) = self.tab_by_id_mut(id) {
            tab.doc.open_seq += 1;
            tab.doc.open_task = None;
            tab.doc.auto_save_timer.take();
            tab.finish_auto_save(cx);
            if !recovered {
                tab.doc.discard_draft(cx);
            }
            tab.doc.path = path.clone();
            tab.doc.bom = bom;
            tab.doc.hash = hash;
            tab.doc.conflict = false;
            tab.doc.opening_path = None;
        }
        self.session.notice = None;
        self.toast.clear();

        self.outline.update(cx, |o, cx| o.prepare_reset(cx));
        self.find.reset(cx);
        self.content_footer.close_word_count(cx);
        if self.editor_context_menu.open {
            self.close_editor_context_menu(false, window, cx);
        }
        let recent = self.session.settings.recent.clone();
        self.sidebar
            .update(cx, |sb, cx| sb.set_active_file(path.clone(), recent, cx));
        if let Some(tab) = self.tab_by_id(id) {
            let editor = tab.editor.clone();
            editor.update(cx, |ed, cx| {
                ed.load_document(path, source, recovered, caret, window, cx);
            });
        }
        self.workspace_focus.focus(window);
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
        let Some(tab) = self.active_tab() else {
            return;
        };
        let active_id = tab.id;
        let active_path = tab.doc.path.clone();
        let active_conflict = tab.doc.conflict;
        let display_name = tab.doc.display_name();
        let editor = tab.editor.clone();
        editor.update(cx, |ed, cx| table::grid_commit(ed, window, cx));
        if !as_new
            && let Some(path) = active_path.clone()
            && self.find_open_tab(&path) == Some(active_id)
            && !(matches!(next, Some(Destination::ContinueClose)) && active_conflict)
        {
            let saved = self.save_to(path, true, window, cx);
            self.resume_after_save(saved, next, window, cx);
            return;
        }
        self.session.modal = true;
        let default_ext = self.session.settings.file.effective_extension().to_owned();
        let fallback_name = format!("{display_name}.{default_ext}");
        let file_name = active_path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(ToOwned::to_owned)
            .unwrap_or(fallback_name);
        let default_filter_label = format!("默认文件 (.{default_ext})");
        let parent = file_dialog::parent_hwnd(window);
        let directory = active_path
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
                let saved = match picked {
                    Ok(Some(target)) => this.save_to(target, true, window, cx),
                    Ok(None) => false,
                    Err(err) => {
                        this.note(format!("无法打开保存对话框：{err:#}"), cx);
                        false
                    }
                };
                this.resume_after_save(saved, next, window, cx);
            });
        })
        .detach();
    }

    fn resume_after_save(
        &mut self,
        saved: bool,
        next: Option<Destination>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if saved {
            if let Some(next) = next {
                self.visit(next, window, cx);
            }
        } else if matches!(next, Some(Destination::ContinueClose)) {
            self.cancel_close(cx);
        }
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
        let Some(id) = self.active_tab_id() else {
            return false;
        };
        if self.find_open_tab(&target).is_some_and(|other| other != id) {
            self.note("该文件已在另一个标签打开。", cx);
            return false;
        }
        let Some(tab) = self.tab_by_id_mut(id) else {
            return false;
        };
        tab.doc.saving = true;
        tab.finish_auto_save(cx);
        let editor = tab.editor.clone();
        cx.notify();
        let current = editor.read(cx).editor.doc.snapshot().to_string();
        let result = self
            .tab_by_id(id)
            .expect("保存标签有效")
            .doc
            .save_snapshot(&current, &target);

        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(420))
                .await;
            _ = weak.update(cx, |this, cx| {
                if let Some(tab) = this.tab_by_id_mut(id) {
                    tab.doc.saving = false;
                    cx.notify();
                }
            });
        })
        .detach();

        match result {
            Ok(hash) => {
                // 保存期间可能还有后台读盘，写入成功后取消旧的打开请求。
                if let Some(tab) = self.tab_by_id_mut(id) {
                    let doc = &mut tab.doc;
                    doc.open_seq += 1;
                    doc.open_task.take();
                    doc.opening_path = None;
                    doc.opening_caret = None;
                }
                if let Some(tab) = self.tab_by_id_mut(id) {
                    tab.doc.path = Some(target.clone());
                    tab.doc.hash = Some(hash);
                    tab.doc.conflict = false;
                    tab.doc.discard_draft(cx);
                }
                editor.update(cx, |ed, cx| {
                    ed.editor.doc.mark_saved();
                    ed.set_document_path(Some(target.clone()), cx);
                });
                self.session.add_recent(&target, cx);
                self.update_title(window);
                self.session.notice = None;
                let recent = self.session.settings.recent.clone();
                self.sidebar.update(cx, |sb, cx| {
                    sb.set_active_file(Some(target.clone()), recent, cx);
                    if sb
                        .state
                        .root
                        .as_ref()
                        .is_some_and(|root| target.starts_with(root))
                    {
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
                self.check_tab_disk(id, cx);
                let auto_save = self.session.settings.file.auto_save;
                if let Some(tab) = self.tab_by_id_mut(id) {
                    tab.ensure_auto_save(auto_save, cx);
                }
                self.note(format!("{error:#}"), cx);
                false
            }
        }
    }

    /// 防抖与离开标签共用静默保存入口，单标签仅允许一个写盘任务。
    pub fn silent_auto_save_to(&mut self, id: TabId, target: PathBuf, cx: &mut Context<Self>) {
        // 多份恢复草稿可保留同一原路径，只允许首个标签自动写回。
        if self.close_sequence.is_some() || self.find_open_tab(&target) != Some(id) {
            return;
        }
        let Some(tab) = self.tab_by_id_mut(id) else {
            return;
        };
        let (snapshot, save_point, saved_rev, generation) = {
            let ed = &tab.editor.read(cx).editor;
            if tab.doc.path.as_ref() != Some(&target) || tab.doc.conflict || !ed.doc.is_dirty() {
                return;
            }
            (
                ed.doc.snapshot(),
                ed.doc.save_point(),
                ed.doc.revision(),
                ed.generation,
            )
        };
        let Some(write) = tab.doc.begin_auto_save() else {
            return;
        };
        let orig_hash = tab.doc.hash;
        let bom = tab.doc.bom;
        let bg_target = target.clone();
        let bg_write = write.clone();

        cx.spawn(async move |weak, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let current = snapshot.to_string();
                    bg_write.run(|| {
                        let hash = super::files::save_snapshot_detached(
                            Some(&bg_target),
                            orig_hash,
                            bom,
                            &current,
                            &bg_target,
                        )?;
                        let commit = AutoSaveCommit::new(hash, Some(save_point));
                        Ok((current, commit))
                    })
                })
                .await;
            _ = weak.update(cx, |this, cx| {
                let Some(outcome) = outcome else {
                    return;
                };
                let auto_save = this.session.settings.file.auto_save;
                let auto_save_on_switch = this.session.settings.file.auto_save_on_switch;
                let closing = this.close_sequence.is_some();
                let Some(tab) = this.tab_by_id_mut(id) else {
                    return;
                };
                let Some(queued) = tab.doc.complete_auto_save(&write) else {
                    return;
                };
                if tab.editor.read(cx).editor.generation != generation
                    || tab.doc.path.as_ref() != Some(&target)
                {
                    return;
                }
                match outcome {
                    Ok((_, commit)) => {
                        tab.doc.hash = Some(commit.hash);
                        tab.doc.conflict = false;
                        let same_rev = tab.editor.read(cx).editor.doc.revision() == saved_rev;
                        let dirty = tab.editor.update(cx, |ed, cx| {
                            if same_rev {
                                ed.editor.doc.mark_saved();
                            } else {
                                // 撤销可能已回到旧的干净状态，仍以实际落盘版本为准。
                                commit.apply_save_point(&mut ed.editor.doc);
                            }
                            cx.notify();
                            ed.editor.doc.is_dirty()
                        });
                        if !dirty {
                            tab.doc.discard_draft(cx);
                        } else if !closing {
                            tab.doc.schedule_draft(cx);
                            if queued && (auto_save || auto_save_on_switch) {
                                // 已到期的请求直接使用最新版本和刚提交的哈希继续保存。
                                this.silent_auto_save_to(id, target, cx);
                            } else {
                                tab.ensure_auto_save(auto_save, cx);
                            }
                        }
                        cx.notify();
                    }
                    Err(error) => {
                        this.check_tab_disk(id, cx);
                        this.note(format!("自动保存失败：{error:#}"), cx);
                    }
                }
            });
        })
        .detach();
    }

    /// 逐份确认，恢复文件之间保留独立标签及草稿归属。
    fn offer_next_recovery(
        &mut self,
        mut queue: VecDeque<(PathBuf, Draft)>,
        initial: Option<PathBuf>,
        recovered: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((draft_path, draft)) = queue.pop_front() else {
            if !recovered {
                self.run_primary_startup(initial, window, cx);
            }
            return;
        };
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
                    if recovered || !this.has_tabs() {
                        // 恢复确认连续进行时保留每份草稿的待保存状态。
                        let id = this.create_tab(PaneId::Left, window, cx);
                        this.left.active_id = id;
                        this.split.focused = PaneId::Left;
                    }
                    let Some(id) = this.active_tab_id() else {
                        return;
                    };
                    this.load(
                        draft.path.clone(),
                        draft.bom,
                        draft.disk_hash,
                        &draft.source,
                        true,
                        draft.caret,
                        window,
                        cx,
                    );
                    let default_ext = this.session.settings.file.effective_extension().to_owned();
                    if let Some(tab) = this.tab_by_id_mut(id) {
                        tab.doc.handoff_recovered_draft(draft_path, draft, &default_ext, cx);
                    }
                    this.check_tab_disk(id, cx);
                } else if answer == Some(1)
                    && let Some(store) = &this.session.store
                {
                    let _ = store.remove_pending_draft(&draft_path);
                }
                this.offer_next_recovery(
                    queue,
                    initial,
                    recovered || answer == Some(0),
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    pub fn reload_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.modal {
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        let id = tab.id;
        let Some(path) = tab.doc.path.clone() else {
            self.toast.show("当前文档尚未保存到磁盘", cx);
            return;
        };
        if let Some(tab) = self.tab_by_id_mut(id) {
            tab.finish_auto_save(cx);
        }
        let dirty = self
            .tab_by_id(id)
            .is_some_and(|tab| tab.editor.read(cx).editor.doc.is_dirty());
        if !dirty {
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
                } else {
                    let auto_save = this.session.settings.file.auto_save;
                    if let Some(tab) = this.tab_by_id_mut(id) {
                        tab.ensure_auto_save(auto_save, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn force_reload_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.active_tab_id() {
            self.start_open(id, path, None, true, window, cx);
        }
    }

    pub fn reveal_current_file(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.active_tab().and_then(|tab| tab.doc.path.as_deref()) else {
            if self.has_tabs() {
                self.toast.show("当前文档尚未保存到磁盘", cx);
            }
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
            if self.editor_context_menu.open {
                self.editor_context_menu.close(cx);
            }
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
            if self.editor_context_menu.open {
                self.editor_context_menu.close(cx);
            }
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
        self.sidebar_hover.cancel_all();
        self.sidebar.update(cx, |sb, cx| sb.show_outline_panel(cx));
        self.sync_overlay_blocks(cx);
        cx.notify();
    }

    pub fn show_file_list_panel(&mut self, cx: &mut Context<Self>) {
        self.sidebar_hover.cancel_all();
        self.sidebar.update(cx, |sb, cx| {
            sb.show_files_panel(pumice_storage::SidebarViewMode::Library, cx)
        });
        self.sync_overlay_blocks(cx);
        cx.notify();
    }

    pub fn show_file_tree_panel(&mut self, cx: &mut Context<Self>) {
        self.sidebar_hover.cancel_all();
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
        self.quick_open.open(recent, root, sidebar_cfg, window, cx);
        self.sync_overlay_blocks(cx);
        cx.notify();
    }

    pub fn close_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_open.close(cx) {
            self.sync_overlay_blocks(cx);
            self.focus_active_editor(window, cx);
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
        let Some(path) = self.active_tab().and_then(|tab| tab.doc.path.clone()) else {
            if self.has_tabs() {
                self.toast.show("请先保存文档后再重命名", cx);
            }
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
            self.focus_active_editor(window, cx);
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
                self.focus_active_editor(window, cx);
                cx.notify();
            }
            Err(err) => {
                self.rename_modal.error = Some(format!("{err:#}"));
                cx.notify();
            }
        }
    }

    pub fn open_table_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ed) = self.active_editor() else {
            return;
        };
        if ed.read(cx).readonly {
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
            self.focus_active_editor(window, cx);
            cx.notify();
        }
    }

    pub fn confirm_table_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ed) = self.active_editor().cloned() else {
            self.table_modal.close(cx);
            self.sync_overlay_blocks(cx);
            cx.notify();
            return;
        };
        if ed.read(cx).readonly {
            self.table_modal.close(cx);
            self.sync_overlay_blocks(cx);
            cx.notify();
            return;
        }
        match self.table_modal.parse_dimensions(cx) {
            Ok((rows, cols)) => {
                self.table_modal.close(cx);
                self.sync_overlay_blocks(cx);
                ed.update(cx, |ed, cx| {
                    ed.insert_table_with_size_cmd(rows, cols, window, cx)
                });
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

        self.remap_tab_paths(from, to, is_dir, cx);
        AppHub::broadcast_file_renamed(self.session.window_id, from, to, is_dir, cx);
        self.update_title(window);

        let settings = AppHub::settings(cx);
        let next_last_opened = settings.file.last_opened_file.as_deref().and_then(remap);
        if next_last_opened.is_some()
            || settings.recent.iter().any(|item| remap(item).is_some())
            || settings
                .workspace_session
                .left_tabs
                .iter()
                .chain(&settings.workspace_session.right_tabs)
                .any(|item| remap(item).is_some())
        {
            self.session.update_settings(
                |settings| {
                    for item in settings
                        .recent
                        .iter_mut()
                        .chain(&mut settings.workspace_session.left_tabs)
                        .chain(&mut settings.workspace_session.right_tabs)
                    {
                        if let Some(next) = remap(item) {
                            *item = next;
                        }
                    }
                    if let Some(next) = next_last_opened {
                        settings.file.last_opened_file = Some(next);
                    }
                },
                cx,
            );
            AppHub::schedule_save_settings(cx);
        }
        let active = self.active_tab().and_then(|tab| tab.doc.path.clone());
        let recent = self.session.settings.recent.clone();
        self.sidebar
            .update(cx, |sb, cx| sb.set_active_file(active, recent, cx));
    }

    pub(super) fn remap_tab_paths(
        &mut self,
        from: &Path,
        to: &Path,
        is_dir: bool,
        cx: &mut Context<Self>,
    ) {
        let remap = |path: &Path| {
            if is_dir {
                path.strip_prefix(from)
                    .ok()
                    .map(|relative| to.join(relative))
            } else if super::files::document_path_key(path) == super::files::document_path_key(from)
            {
                Some(to.to_owned())
            } else {
                None
            }
        };
        for tab in self.all_tabs_mut() {
            if tab.doc.opening_path.as_deref().and_then(remap).is_some() {
                tab.doc.open_seq += 1;
                tab.doc.open_task.take();
                tab.doc.opening_path = None;
            }
            if let Some(path) = tab.doc.path.as_deref().and_then(remap) {
                tab.doc.auto_save_timer.take();
                tab.finish_auto_save(cx);
                tab.doc.path = Some(path.clone());
                tab.editor
                    .update(cx, |ed, cx| ed.set_document_path(Some(path), cx));
                if tab.editor.read(cx).editor.doc.is_dirty() {
                    tab.doc.schedule_draft(cx);
                }
            }
        }
        self.sync_sidebar_active(cx);
    }

    pub(super) fn detach_trashed_tabs(&mut self, trashed: &Path, cx: &mut Context<Self>) {
        for id in self
            .all_tabs()
            .filter(|tab| {
                tab.doc
                    .path
                    .as_ref()
                    .is_some_and(|p| p.starts_with(trashed))
                    || tab
                        .doc
                        .opening_path
                        .as_ref()
                        .is_some_and(|p| p.starts_with(trashed))
            })
            .map(|tab| tab.id)
            .collect::<Vec<_>>()
        {
            let index = self.alloc_untitled_index();
            let tab = self.tab_by_id_mut(id).expect("回收站变更标签仍在窗口中");
            tab.doc.open_seq += 1;
            tab.doc.open_task.take();
            tab.doc.opening_path = None;
            tab.doc.auto_save_timer.take();
            tab.finish_auto_save(cx);
            tab.doc.path = None;
            tab.doc.hash = None;
            tab.doc.conflict = false;
            tab.doc.untitled_index = index;
            tab.editor
                .update(cx, |ed, cx| ed.set_document_path(None, cx));
            if tab.editor.read(cx).editor.doc.is_dirty() {
                tab.doc.schedule_draft(cx);
            }
        }
        self.sync_sidebar_active(cx);
    }

    fn update_paths_after_trash(&mut self, trashed: &Path, cx: &mut Context<Self>) {
        self.detach_trashed_tabs(trashed, cx);
        self.session.update_settings(
            |settings| {
                settings.recent.retain(|item| !item.starts_with(trashed));
                if settings
                    .file
                    .last_opened_file
                    .as_ref()
                    .is_some_and(|item| item.starts_with(trashed))
                {
                    settings.file.last_opened_file = None;
                }
                let session = &mut settings.workspace_session;
                for (paths, active) in [
                    (&mut session.left_tabs, &mut session.active_left),
                    (&mut session.right_tabs, &mut session.active_right),
                ] {
                    let active_path = active.and_then(|index| paths.get(index).cloned());
                    paths.retain(|path| !path.starts_with(trashed));
                    *active = active_path
                        .and_then(|path| paths.iter().position(|candidate| *candidate == path));
                }
            },
            cx,
        );
        AppHub::schedule_save_settings(cx);
        self.sync_sidebar_active(cx);
    }

    fn sync_sidebar_active(&mut self, cx: &mut Context<Self>) {
        let active = self.active_tab().and_then(|tab| tab.doc.path.clone());
        let recent = self.session.settings.recent.clone();
        self.sidebar
            .update(cx, |sb, cx| sb.set_active_file(active, recent, cx));
        cx.notify();
    }

    /// 将侧边栏条目交接给 Windows 原生 OLE 拖放，使其可拖入 Antigravity 等任意外部窗口。
    pub(super) fn begin_external_file_drag(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.external_drag_active || self.session.modal || !path.exists() {
            return;
        }
        let _ = cx.stop_active_drag(window);
        self.tabs_bar.clear_sidebar_drop();
        self.external_drag_active = true;
        cx.notify();

        // 在主 UI 线程无 AppCell 借用上下文中运行 SHDoDragDrop，避免 OLE 模态循环重入报错。
        cx.spawn_in(window, async move |weak, cx| {
            let outcome = crate::ui::external_drag::start_file_drag(&path);
            _ = weak.update_in(cx, |this, window, cx| {
                this.external_drag_active = false;
                let _ = cx.stop_active_drag(window);
                this.sidebar
                    .update(cx, |sb, _| sb.sync_hover_from_window(window));
                if let Err(err) = outcome {
                    this.note(format!("无法启动外部拖放：{err:#}"), cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn pane_at_position(&self, pos: Point<Pixels>, cx: &App) -> Option<PaneId> {
        let panes: &[PaneId] = if self.split.enabled {
            &[PaneId::Left, PaneId::Right]
        } else {
            &[PaneId::Left]
        };
        panes.iter().copied().find(|&pane| {
            self.pane(pane)
                .active()
                .is_some_and(|tab| tab.editor.read(cx).viewport_contains(pos))
        })
    }

    fn update_external_drop_indicator(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let target_pane = self.pane_at_position(pos, cx);
        let panes: &[PaneId] = if self.split.enabled {
            &[PaneId::Left, PaneId::Right]
        } else {
            &[PaneId::Left]
        };
        for &pane in panes {
            if let Some(tab) = self.pane(pane).active() {
                let hit = (target_pane == Some(pane)).then_some(pos);
                tab.editor
                    .update(cx, |ed, cx| ed.update_drop_indicator(hit, cx));
            }
        }
    }

    fn clear_external_drop_indicator(&mut self, cx: &mut Context<Self>) {
        self.last_external_drop_pos = None;
        for tab in self.all_tabs() {
            tab.editor
                .update(cx, |ed, cx| ed.update_drop_indicator(None, cx));
        }
    }

    /// 后台异步复制一批本地图片到目标目录（期间维持「复制中…」遮罩，完成后替换链接且不因普通正文编辑取消）。
    #[allow(clippy::too_many_arguments)]
    fn spawn_async_image_copy(
        &mut self,
        tab_id: TabId,
        doc_path: Option<PathBuf>,
        generation: u64,
        target_dir: PathBuf,
        items: Vec<PendingImageCopyItem>,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        let Some(tab) = self.tab_by_id(tab_id) else {
            return;
        };
        let editor = tab.editor.clone();
        let doc_source = editor.read(cx).editor.doc.snapshot().to_string();
        let images = self.session.settings.images.clone();
        editor.update(cx, |ed, cx| {
            for item in &items {
                ed.set_picture_moving(&item.fallback_target, true, cx);
            }
        });
        let bg = cx.background_executor().clone();
        let bg_doc_path = doc_path.clone();
        let bg_items = items.clone();
        cx.spawn(async move |weak, cx| {
            let outcome = bg
                .spawn(async move {
                    let mut replacements = Vec::new();
                    let mut first_error = None;
                    for item in bg_items {
                        match pumice_storage::copy_image_typora(
                            &item.source_path,
                            &target_dir,
                            bg_doc_path.as_deref(),
                            &doc_source,
                            &images,
                        ) {
                            Ok((_, new_target)) => {
                                replacements.push((item.fallback_target, new_target));
                            }
                            Err(err) => {
                                if first_error.is_none() {
                                    first_error = Some(format!("{err:#}"));
                                }
                            }
                        }
                    }
                    (replacements, first_error)
                })
                .await;
            _ = weak.update(cx, |this, cx| {
                let (replacements, first_error) = outcome;
                let Some(tab) = this.tab_by_id(tab_id) else {
                    return;
                };
                let ed_entity = tab.editor.clone();
                ed_entity.update(cx, |ed, cx| {
                    for item in &items {
                        ed.set_picture_moving(&item.fallback_target, false, cx);
                    }
                });
                let still_same_doc = tab.doc.path == doc_path
                    && ed_entity.read(cx).editor.generation == generation
                    && !ed_entity.read(cx).readonly;
                if still_same_doc && !replacements.is_empty() {
                    ed_entity.update(cx, |ed, cx| {
                        ed.replace_picture_targets(&replacements, cx);
                    });
                }
                if let Some(err) = first_error {
                    this.note(format!("创建目录或复制图片失败：{err}"), cx);
                }
            });
        })
        .detach();
    }

    /// 后台异步下载一批网络图片到目标目录（期间维持 `.md-on-moving` 遮罩；403/网络失败时自动用 `FileContents` 字节兜底）。
    #[allow(clippy::too_many_arguments)]
    fn spawn_async_web_download(
        &mut self,
        tab_id: TabId,
        doc_path: Option<PathBuf>,
        generation: u64,
        explicit_dir: Option<PathBuf>,
        items: Vec<PendingWebDownloadItem>,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        let Some(tab) = self.tab_by_id(tab_id) else {
            return;
        };
        let editor = tab.editor.clone();
        let doc_source = editor.read(cx).editor.doc.snapshot().to_string();
        let images = self.session.settings.images.clone();
        let dest_dir = match explicit_dir {
            Some(dir) => dir,
            None => {
                let (target_dir_opt, _) =
                    images.resolve_web_insert_target_dir(&doc_source, doc_path.as_deref());
                match target_dir_opt {
                    Some(info) => info.dir,
                    None => match tab.doc.draft_assets_dir() {
                        Some(dir) => dir,
                        None => return,
                    },
                }
            }
        };
        editor.update(cx, |ed, cx| {
            for item in &items {
                ed.set_picture_moving(&item.orig_url, true, cx);
            }
        });
        let bg = cx.background_executor().clone();
        let bg_doc_path = doc_path.clone();
        let bg_items = items.clone();
        cx.spawn(async move |weak, cx| {
            let outcome = bg
                .spawn(async move {
                    let mut replacements = Vec::new();
                    let mut failed = 0usize;
                    for item in bg_items {
                        let fetched = super::http::fetch_remote_image_with_referer(
                            &item.orig_url,
                            item.referer.as_deref(),
                        );
                        let saved = match fetched {
                            Ok(img) => {
                                let name = super::editor_context_menu::remote_file_name(
                                    &item.orig_url,
                                    img.extension,
                                );
                                pumice_storage::save_bytes_image_typora(
                                    &img.bytes,
                                    &name,
                                    &dest_dir,
                                    bg_doc_path.as_deref(),
                                    &doc_source,
                                    &images,
                                )
                            }
                            Err(err) => {
                                if let Some(fb_bytes) = item.fallback_bytes {
                                    let ext = super::http::detect_image_extension(
                                        &fb_bytes,
                                        None,
                                        item.fallback_name
                                            .as_deref()
                                            .unwrap_or(&item.orig_url),
                                    )
                                    .unwrap_or("png");
                                    let name = item
                                        .fallback_name
                                        .filter(|n| !n.trim().is_empty())
                                        .unwrap_or_else(|| {
                                            super::editor_context_menu::remote_file_name(
                                                &item.orig_url,
                                                ext,
                                            )
                                        });
                                    pumice_storage::save_bytes_image_typora(
                                        &fb_bytes,
                                        &name,
                                        &dest_dir,
                                        bg_doc_path.as_deref(),
                                        &doc_source,
                                        &images,
                                    )
                                } else {
                                    Err(err)
                                }
                            }
                        };
                        match saved {
                            Ok((_, new_target)) => replacements.push((item.orig_url, new_target)),
                            Err(_) => failed += 1,
                        }
                    }
                    (replacements, failed)
                })
                .await;
            _ = weak.update(cx, |this, cx| {
                let (replacements, failed) = outcome;
                let Some(tab) = this.tab_by_id(tab_id) else {
                    return;
                };
                let ed_entity = tab.editor.clone();
                ed_entity.update(cx, |ed, cx| {
                    for item in &items {
                        ed.set_picture_moving(&item.orig_url, false, cx);
                    }
                });
                let still_same_doc = tab.doc.path == doc_path
                    && ed_entity.read(cx).editor.generation == generation
                    && !ed_entity.read(cx).readonly;
                if still_same_doc && !replacements.is_empty() {
                    ed_entity.update(cx, |ed, cx| {
                        ed.replace_picture_targets(&replacements, cx);
                    });
                }
                if failed > 0 {
                    this.note(format!("{failed} 张网络图片下载失败，已保留原链接"), cx);
                }
            });
        })
        .detach();
    }

    /// 统一调度网络图片的异步落盘：仅开启 `apply_to_web` 时执行，目标目录不存在时弹出创建确认框。
    fn maybe_schedule_web_downloads(
        &mut self,
        tab_id: TabId,
        items: Vec<PendingWebDownloadItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        let Some(tab) = self.tab_by_id(tab_id) else {
            return;
        };
        if tab.editor.read(cx).readonly {
            return;
        }
        let doc_path = tab.doc.path.clone();
        let generation = tab.editor.read(cx).editor.generation;
        let doc_source = tab.editor.read(cx).editor.doc.snapshot().to_string();
        let images = self.session.settings.images.clone();
        let (Some(_), warning) = images.directory_for_web(&doc_source) else {
            return;
        };
        if let Some(warning) = warning {
            self.note(warning, cx);
        }
        let (target_dir_opt, warn2) =
            images.resolve_web_insert_target_dir(&doc_source, doc_path.as_deref());
        if let Some(w) = warn2 {
            self.note(w, cx);
        }
        match target_dir_opt {
            Some(info) if !info.exists => {
                self.open_image_folder_modal(
                    PendingImageCopyBatch {
                        tab_id,
                        doc_path,
                        generation,
                        target_dir: info.dir,
                        kind: PendingImageBatchKind::WebDownload(items),
                    },
                    window,
                    cx,
                );
            }
            Some(info) => {
                self.spawn_async_web_download(
                    tab_id,
                    doc_path,
                    generation,
                    Some(info.dir),
                    items,
                    cx,
                );
            }
            None => {
                self.spawn_async_web_download(tab_id, doc_path, generation, None, items, cx);
            }
        }
    }

    /// 统一处理自定义 Win32 `IDropTarget` 捕获的跨软件拖放载荷。
    fn handle_ole_drop(
        &mut self,
        payload: crate::ui::ole_drop::OleDropPayload,
        drop_pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.external_drag_active || payload.is_empty() {
            return;
        }
        self.close_file_menu(cx);
        self.close_view_menu(cx);

        match classify_ole_drop_payload(payload) {
            ResolvedDropAction::LocalFiles(paths) => {
                self.handle_external_drop(&paths, drop_pos, window, cx);
            }
            ResolvedDropAction::WebImages(items) => {
                let target_pane = self.pane_at_position(drop_pos, cx);
                if let Some(pane) = target_pane
                    && pane != self.split.focused
                    && self.pane(pane).active().is_some()
                {
                    self.split.focused = pane;
                    self.sync_active_tab(window, cx);
                }
                if let Some(id) = self.active_tab_id() {
                    self.insert_web_images(id, items, Some(drop_pos), window, cx);
                } else {
                    self.note("请先打开或新建文档后再插入图片", cx);
                }
            }
            ResolvedDropAction::InlineBinaryImages(items) => {
                self.insert_binary_images(items, Some(drop_pos), window, cx);
            }
            ResolvedDropAction::PlainTextOrLink(text) => {
                let target_pane = self.pane_at_position(drop_pos, cx);
                if let Some(pane) = target_pane
                    && pane != self.split.focused
                    && self.pane(pane).active().is_some()
                {
                    self.split.focused = pane;
                    self.sync_active_tab(window, cx);
                }
                let Some(editor) = self.active_editor().cloned() else {
                    return;
                };
                if editor.read(cx).readonly {
                    self.note("只读模式下无法插入内容", cx);
                    return;
                }
                let offset = match editor.read(cx).resolve_drop_target(drop_pos) {
                    Some(crate::features::editor::DropTarget::Offset(off)) => Some(off),
                    _ => None,
                };
                editor.update(cx, |ed, cx| {
                    if let Some(off) = offset {
                        ed.insert_images_collapsed(Some(off), &text, window, cx);
                    } else {
                        ed.insert(&text, cx);
                    }
                });
            }
            ResolvedDropAction::Empty => {}
        }
    }

    /// 插入拖入或富文本粘贴得到的网页图片 / `data:image/...`（保留 `<a><img></a>`，按需异步下载）。
    fn insert_web_images(
        &mut self,
        tab_id: TabId,
        items: Vec<DroppedWebImage>,
        drop_pos: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        // 富文本粘贴沿用发出事件的标签，拖放则由落点解析目标标签。
        let Some(editor) = self.tab_by_id(tab_id).map(|tab| tab.editor.clone()) else {
            return;
        };
        if editor.read(cx).readonly {
            self.note("只读模式下无法插入图片", cx);
            return;
        }
        if editor.read(cx).is_source_mode() {
            return;
        }

        let doc_snapshot = editor.read(cx).editor.doc.snapshot().to_string();
        let drop_target = drop_pos.and_then(|pos| editor.read(cx).resolve_drop_target(pos));
        let snippets: Vec<String> = items
            .iter()
            .map(|it| {
                format_markdown_image_snippet(
                    &it.src,
                    &it.alt,
                    it.title.as_deref(),
                    it.href.as_deref(),
                )
            })
            .collect();

        let replaced = if let Some(crate::features::editor::DropTarget::Picture(pic_range)) =
            drop_target.clone()
        {
            let first_src = &items[0].src;
            let replaced_end = editor.update(cx, |ed, cx| {
                ed.replace_picture_and_select_alt(pic_range, first_src, window, cx)
            });
            if let Some(after) = replaced_end
                && snippets.len() > 1
            {
                let rest = format!("\n\n{}", join_dropped_snippets(&snippets[1..], false));
                editor.update(cx, |ed, cx| {
                    ed.insert_after_replaced_picture(after, &rest, cx);
                });
            }
            replaced_end.is_some()
        } else {
            false
        };

        if !replaced {
            let insert_offset = match drop_target {
                Some(crate::features::editor::DropTarget::Offset(off)) => Some(off),
                _ => None,
            };
            let effective_off =
                insert_offset.unwrap_or_else(|| editor.read(cx).editor.selection.range().start);
            let leading_space = needs_leading_space_before_image(&doc_snapshot, effective_off);
            let joined = join_dropped_snippets(&snippets, leading_space);
            editor.update(cx, |ed, cx| {
                ed.insert_images_collapsed(insert_offset, &joined, window, cx);
            });
        }

        // 仅 http(s):// 网络图片受 apply_to_web 规则触发下载，data:image/... 原样保留。
        let web_downloads: Vec<PendingWebDownloadItem> = items
            .into_iter()
            .filter(|it| {
                let lower = it.src.to_ascii_lowercase();
                lower.starts_with("http://") || lower.starts_with("https://")
            })
            .map(|it| PendingWebDownloadItem {
                orig_url: it.src,
                referer: it.referer,
                fallback_bytes: it.fallback_bytes,
                fallback_name: it.fallback_name,
            })
            .collect();
        self.maybe_schedule_web_downloads(tab_id, web_downloads, window, cx);
    }

    /// 将拖入的二进制图片（虚拟文件 / `blob:` / 内存位图）直接落盘并插入文档。
    fn insert_binary_images(
        &mut self,
        items: Vec<DroppedBinaryImage>,
        drop_pos: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        if let Some(pos) = drop_pos {
            let target_pane = self.pane_at_position(pos, cx);
            if let Some(pane) = target_pane
                && pane != self.split.focused
                && self.pane(pane).active().is_some()
            {
                self.split.focused = pane;
                self.sync_active_tab(window, cx);
            }
        }
        let Some(editor) = self.active_editor().cloned() else {
            self.note("请先打开或新建文档后再插入图片", cx);
            return;
        };
        if editor.read(cx).readonly {
            self.note("只读模式下无法插入图片", cx);
            return;
        }
        if editor.read(cx).is_source_mode() {
            return;
        }
        let doc_snapshot = editor.read(cx).editor.doc.snapshot().to_string();
        let images = self.session.settings.images.clone();
        let drop_target = drop_pos.and_then(|pos| editor.read(cx).resolve_drop_target(pos));

        let mut saved_targets = Vec::new();
        let mut snippets = Vec::new();
        let mut first_warning = None;
        let mut first_error = None;
        {
            let Some(tab) = self.active_tab() else {
                return;
            };
            for item in items {
                match tab.doc.save_binary_image_bytes(
                    &images,
                    &doc_snapshot,
                    item.file_name.as_deref(),
                    item.extension,
                    &item.bytes,
                ) {
                    Ok(inserted) => {
                        if first_warning.is_none() {
                            first_warning = inserted.warning;
                        }
                        let alt = item.alt.unwrap_or(inserted.alt);
                        snippets.push(format_markdown_image_snippet(
                            &inserted.target,
                            &alt,
                            None,
                            item.href.as_deref(),
                        ));
                        saved_targets.push(inserted.target);
                    }
                    Err(err) => {
                        if first_error.is_none() {
                            first_error = Some(format!("保存图片失败：{err:#}"));
                        }
                    }
                }
            }
        }
        if let Some(err) = first_error {
            self.note(err, cx);
        }
        if let Some(warning) = first_warning {
            self.note(warning, cx);
        }
        if snippets.is_empty() {
            return;
        }

        let replaced = if let Some(crate::features::editor::DropTarget::Picture(pic_range)) =
            drop_target.clone()
        {
            let first_target = &saved_targets[0];
            let replaced_end = editor.update(cx, |ed, cx| {
                ed.replace_picture_and_select_alt(pic_range, first_target, window, cx)
            });
            if let Some(after) = replaced_end
                && snippets.len() > 1
            {
                let rest = format!("\n\n{}", join_dropped_snippets(&snippets[1..], false));
                editor.update(cx, |ed, cx| {
                    ed.insert_after_replaced_picture(after, &rest, cx);
                });
            }
            replaced_end.is_some()
        } else {
            false
        };

        if !replaced {
            let insert_offset = match drop_target {
                Some(crate::features::editor::DropTarget::Offset(off)) => Some(off),
                _ => None,
            };
            let effective_off =
                insert_offset.unwrap_or_else(|| editor.read(cx).editor.selection.range().start);
            let leading_space = needs_leading_space_before_image(&doc_snapshot, effective_off);
            let joined = join_dropped_snippets(&snippets, leading_space);
            editor.update(cx, |ed, cx| {
                ed.insert_images_collapsed(insert_offset, &joined, window, cx);
            });
        }
    }

    /// 处理外部系统拖入窗口的文件与文件夹（图片拖入严格对齐 Typora 1.14.18）。
    fn handle_external_drop(
        &mut self,
        paths: &[PathBuf],
        drop_pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_external_drop_indicator(cx);
        if self.external_drag_active || paths.is_empty() {
            return;
        }
        self.close_file_menu(cx);
        self.close_view_menu(cx);

        let folder_action = self.session.settings.file.drop_folder_action;
        let md_action = self.session.settings.file.drop_markdown_action;
        let other_action = self.session.settings.file.drop_other_action;

        let target_pane = self.pane_at_position(drop_pos, cx);
        if let Some(pane) = target_pane
            && pane != self.split.focused
            && self.pane(pane).active().is_some()
        {
            self.split.focused = pane;
            self.sync_active_tab(window, cx);
        }

        let has_doc = self.has_tabs();
        let active_tab_id = self.active_tab_id();
        let active_editor = self.active_editor().cloned();
        let readonly = active_editor.as_ref().is_some_and(|ed| ed.read(cx).readonly);
        let is_source = active_editor
            .as_ref()
            .is_some_and(|ed| ed.read(cx).is_source_mode());
        let doc_path = self.active_tab().and_then(|tab| tab.doc.path.clone());
        let images = self.session.settings.images.clone();
        let drop_target = if has_doc && !readonly {
            active_editor
                .as_ref()
                .and_then(|ed| ed.read(cx).resolve_drop_target(drop_pos))
        } else {
            None
        };

        let mut open_folder: Option<PathBuf> = None;
        let mut open_markdown = Vec::new();
        let mut snippets: Vec<(String, bool)> = Vec::new();
        let mut async_copy_batches: Vec<(PathBuf, Vec<PendingImageCopyItem>)> = Vec::new();
        let mut pending_folder_dir: Option<PathBuf> = None;
        let mut pending_folder_items: Vec<PendingImageCopyItem> = Vec::new();
        let mut blocked_insert = false;
        let mut missing_doc_insert = false;

        let doc_snapshot = active_editor
            .as_ref()
            .map(|ed| ed.read(cx).editor.doc.snapshot().to_string())
            .unwrap_or_default();

        for path in paths {
            match classify_dropped_path(path) {
                DroppedKind::Folder => match folder_action {
                    DropFolderAction::OpenInApp => {
                        if open_folder.is_none() {
                            open_folder = Some(path.clone());
                        }
                    }
                    DropFolderAction::InsertFolderLink => {
                        if !has_doc {
                            missing_doc_insert = true;
                        } else if readonly {
                            blocked_insert = true;
                        } else {
                            match format_markdown_link(doc_path.as_deref(), path) {
                                Ok(link) => snippets.push((link, false)),
                                Err(err) => self.note(format!("{err:#}"), cx),
                            }
                        }
                    }
                },
                DroppedKind::Markdown => match md_action {
                    DropMarkdownAction::OpenInApp => {
                        open_markdown.push(path.clone());
                    }
                    DropMarkdownAction::InsertFileLink => {
                        if !has_doc {
                            missing_doc_insert = true;
                        } else if readonly {
                            blocked_insert = true;
                        } else {
                            match format_markdown_link(doc_path.as_deref(), path) {
                                Ok(link) => snippets.push((link, false)),
                                Err(err) => self.note(format!("{err:#}"), cx),
                            }
                        }
                    }
                },
                DroppedKind::Image => {
                    if !has_doc {
                        missing_doc_insert = true;
                    } else if readonly {
                        blocked_insert = true;
                    } else if is_source {
                        // 严格对齐 Typora 1.14.18：源码模式下忽略外部图片拖入。
                    } else {
                        match other_action {
                            DropOtherAction::InsertMediaOrLink => {
                                let Some(tab) = self.active_tab() else {
                                    missing_doc_insert = true;
                                    continue;
                                };
                                match tab.doc.plan_local_picture_insert(
                                    &images,
                                    &doc_snapshot,
                                    path,
                                ) {
                                    Ok(LocalImagePlan::DirectReference {
                                        target,
                                        alt,
                                        warning,
                                    }) => {
                                        let dest = format_image_markdown_destination(&target);
                                        snippets.push((format!("![{alt}]({dest})"), true));
                                        if let Some(warning) = warning {
                                            self.note(warning, cx);
                                        }
                                    }
                                    Ok(LocalImagePlan::CopyNow {
                                        target_dir,
                                        alt,
                                        warning,
                                    }) => {
                                        match format_image_reference_with_yaml(
                                            tab.doc.path.as_deref(),
                                            extract_front_matter_yaml(&doc_snapshot),
                                            path,
                                            &images,
                                        ) {
                                            Ok(orig_target) => {
                                                let dest =
                                                    format_image_markdown_destination(&orig_target);
                                                snippets.push((format!("![{alt}]({dest})"), true));
                                                if let Some((_, list)) = async_copy_batches
                                                    .iter_mut()
                                                    .find(|(dir, _)| dir == &target_dir)
                                                {
                                                    if !list
                                                        .iter()
                                                        .any(|it| it.fallback_target == orig_target)
                                                    {
                                                        list.push(PendingImageCopyItem {
                                                            source_path: path.clone(),
                                                            fallback_target: orig_target,
                                                        });
                                                    }
                                                } else {
                                                    async_copy_batches.push((
                                                        target_dir,
                                                        vec![PendingImageCopyItem {
                                                            source_path: path.clone(),
                                                            fallback_target: orig_target,
                                                        }],
                                                    ));
                                                }
                                            }
                                            Err(err) => self.note(format!("{err:#}"), cx),
                                        }
                                        if let Some(warning) = warning {
                                            self.note(warning, cx);
                                        }
                                    }
                                    Ok(LocalImagePlan::NeedsCreateDir {
                                        target_dir,
                                        fallback_target,
                                        alt,
                                        warning,
                                    }) => {
                                        let dest =
                                            format_image_markdown_destination(&fallback_target);
                                        snippets.push((format!("![{alt}]({dest})"), true));
                                        if pending_folder_dir.is_none() {
                                            pending_folder_dir = Some(target_dir.clone());
                                        }
                                        if pending_folder_dir.as_ref() == Some(&target_dir)
                                            && !pending_folder_items
                                                .iter()
                                                .any(|it| it.fallback_target == fallback_target)
                                        {
                                            pending_folder_items.push(PendingImageCopyItem {
                                                source_path: path.clone(),
                                                fallback_target,
                                            });
                                        }
                                        if let Some(warning) = warning {
                                            self.note(warning, cx);
                                        }
                                    }
                                    Err(err) => self.note(format!("{err:#}"), cx),
                                }
                            }
                            DropOtherAction::InsertFileLink => {
                                match format_markdown_link(doc_path.as_deref(), path) {
                                    Ok(link) => snippets.push((link, false)),
                                    Err(err) => self.note(format!("{err:#}"), cx),
                                }
                            }
                        }
                    }
                }
                DroppedKind::OtherFile => {
                    if !has_doc {
                        missing_doc_insert = true;
                    } else if readonly {
                        blocked_insert = true;
                    } else {
                        match format_markdown_link(doc_path.as_deref(), path) {
                            Ok(link) => snippets.push((link, false)),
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
        } else if missing_doc_insert {
            self.note("请先打开或新建文档后再插入内容", cx);
        } else if !snippets.is_empty()
            && let Some(tab_id) = active_tab_id
            && let Some(editor) = active_editor
        {
            let first_is_image = snippets[0].1;
            let raw_texts: Vec<String> = snippets.iter().map(|(text, _)| text.clone()).collect();
            let replaced = if let Some(crate::features::editor::DropTarget::Picture(pic_range)) =
                drop_target.clone()
                && first_is_image
                && let Some(first_src) = paths
                    .iter()
                    .find(|p| classify_dropped_path(p) == DroppedKind::Image)
                && let Ok(first_ref) = format_image_reference_with_yaml(
                    doc_path.as_deref(),
                    extract_front_matter_yaml(&doc_snapshot),
                    first_src,
                    &images,
                )
            {
                let replaced_end = editor.update(cx, |ed, cx| {
                    ed.replace_picture_and_select_alt(pic_range, &first_ref, window, cx)
                });
                if let Some(after) = replaced_end
                    && raw_texts.len() > 1
                {
                    let rest = format!("\n\n{}", join_dropped_snippets(&raw_texts[1..], false));
                    editor.update(cx, |ed, cx| {
                        ed.insert_after_replaced_picture(after, &rest, cx);
                    });
                }
                replaced_end.is_some()
            } else {
                false
            };

            if !replaced {
                let insert_offset = match drop_target {
                    Some(crate::features::editor::DropTarget::Offset(off)) => Some(off),
                    _ => None,
                };
                let effective_off = insert_offset
                    .unwrap_or_else(|| editor.read(cx).editor.selection.range().start);
                let leading_space = !is_source
                    && first_is_image
                    && needs_leading_space_before_image(&doc_snapshot, effective_off);
                let joined = join_dropped_snippets(&raw_texts, leading_space);
                editor.update(cx, |ed, cx| {
                    ed.insert_images_collapsed(insert_offset, &joined, window, cx);
                });
            }

            let generation = editor.read(cx).editor.generation;
            for (target_dir, items) in async_copy_batches {
                self.spawn_async_image_copy(
                    tab_id,
                    doc_path.clone(),
                    generation,
                    target_dir,
                    items,
                    cx,
                );
            }
            if open_markdown.is_empty()
                && let Some(target_dir) = pending_folder_dir
                && !pending_folder_items.is_empty()
            {
                self.open_image_folder_modal(
                    PendingImageCopyBatch {
                        tab_id,
                        doc_path,
                        generation,
                        target_dir,
                        kind: PendingImageBatchKind::LocalCopy(pending_folder_items),
                    },
                    window,
                    cx,
                );
            }
        }

        for md_path in open_markdown {
            self.visit(Destination::Open(md_path), window, cx);
        }
    }

    pub(super) fn import_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ed) = self.active_editor().cloned() else {
            return;
        };
        if ed.read(cx).readonly {
            self.note("只读模式下无法编辑", cx);
            return;
        }
        if self.session.modal {
            return;
        }
        ed.update(cx, |ed, cx| table::grid_leave(ed, window, cx));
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
                let Some(ed) = this.active_editor().cloned() else {
                    return;
                };
                if ed.read(cx).readonly {
                    this.note("只读模式下无法编辑", cx);
                    return;
                }
                match picked {
                    Ok(Some(path)) => {
                        let source = ed.read(cx).editor.doc.snapshot().to_string();
                        let images = this.session.settings.images.clone();
                        let Some(tab) = this.active_tab() else {
                            return;
                        };
                        let tab_id = tab.id;
                        let doc_path = tab.doc.path.clone();
                        match tab.doc.plan_local_picture_insert(&images, &source, &path) {
                            Ok(LocalImagePlan::DirectReference {
                                target,
                                alt,
                                warning,
                            }) => {
                                let dest = format_image_markdown_destination(&target);
                                ed.update(cx, |ed, cx| {
                                    ed.insert(&format!("![{alt}]({dest})"), cx);
                                });
                                if let Some(warning) = warning {
                                    this.note(warning, cx);
                                }
                                ed.read(cx).focus_view(window);
                            }
                            Ok(LocalImagePlan::CopyNow {
                                target_dir,
                                alt,
                                warning,
                            }) => {
                                match tab.doc.copy_local_picture_now(
                                    &images,
                                    &source,
                                    &path,
                                    &target_dir,
                                ) {
                                    Ok(target) => {
                                        let dest = format_image_markdown_destination(&target);
                                        ed.update(cx, |ed, cx| {
                                            ed.insert(&format!("![{alt}]({dest})"), cx);
                                        });
                                    }
                                    Err(error) => this.note(format!("{error:#}"), cx),
                                }
                                if let Some(warning) = warning {
                                    this.note(warning, cx);
                                }
                                ed.read(cx).focus_view(window);
                            }
                            Ok(LocalImagePlan::NeedsCreateDir {
                                target_dir,
                                fallback_target,
                                alt,
                                warning,
                            }) => {
                                let dest = format_image_markdown_destination(&fallback_target);
                                ed.update(cx, |ed, cx| {
                                    ed.insert(&format!("![{alt}]({dest})"), cx);
                                });
                                if let Some(warning) = warning {
                                    this.note(warning, cx);
                                }
                                let generation = ed.read(cx).editor.generation;
                                this.open_image_folder_modal(
                                    PendingImageCopyBatch {
                                        tab_id,
                                        doc_path,
                                        generation,
                                        target_dir,
                                        kind: PendingImageBatchKind::LocalCopy(vec![
                                            PendingImageCopyItem {
                                                source_path: path,
                                                fallback_target,
                                            },
                                        ]),
                                    },
                                    window,
                                    cx,
                                );
                            }
                            Err(error) => {
                                this.note(format!("{error:#}"), cx);
                                ed.read(cx).focus_view(window);
                            }
                        }
                    }
                    Ok(None) => {
                        ed.read(cx).focus_view(window);
                    }
                    Err(err) => this.note(format!("无法打开图片选择框：{err:#}"), cx),
                }
            });
        })
        .detach();
    }

    fn paste_image_bytes(
        &mut self,
        id: TabId,
        bytes: Vec<u8>,
        extension: &'static str,
        cx: &mut Context<Self>,
    ) {
        let images = self.session.settings.images.clone();
        let Some(tab) = self.tab_by_id(id) else {
            return;
        };
        if tab.editor.read(cx).readonly {
            return;
        }
        let source = tab.editor.read(cx).editor.doc.snapshot().to_string();
        match tab
            .doc
            .save_binary_image_bytes(&images, &source, None, extension, &bytes)
        {
            Ok(inserted) => {
                let dest = format_image_markdown_destination(&inserted.target);
                let alt = inserted.alt;
                tab.editor.update(cx, |ed, cx| {
                    ed.insert(&format!("![{alt}]({dest})"), cx);
                });
                if let Some(warning) = inserted.warning {
                    self.note(warning, cx);
                }
            }
            Err(error) => self.note(format!("{error:#}"), cx),
        }
    }

    /// 剪贴板粘贴 `CF_HDROP` 本地文件列表（资源管理器/微信/QQ 复制的图片直接按图片规则插入，其它文件插入链接）。
    fn paste_files(
        &mut self,
        id: TabId,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let Some(tab) = self.tab_by_id(id) else {
            return;
        };
        let editor = tab.editor.clone();
        if editor.read(cx).readonly || editor.read(cx).is_source_mode() {
            return;
        }
        let doc_path = tab.doc.path.clone();
        let doc_snapshot = editor.read(cx).editor.doc.snapshot().to_string();
        let images = self.session.settings.images.clone();
        let yaml = extract_front_matter_yaml(&doc_snapshot);

        let mut snippets: Vec<(String, bool)> = Vec::new();
        let mut async_copy_batches: Vec<(PathBuf, Vec<PendingImageCopyItem>)> = Vec::new();
        let mut pending_folder_dir: Option<PathBuf> = None;
        let mut pending_folder_items: Vec<PendingImageCopyItem> = Vec::new();

        for path in &paths {
            if classify_dropped_path(path) == DroppedKind::Image {
                let Some(tab) = self.tab_by_id(id) else {
                    return;
                };
                match tab.doc.plan_local_picture_insert(&images, &doc_snapshot, path) {
                    Ok(LocalImagePlan::DirectReference {
                        target,
                        alt,
                        warning,
                    }) => {
                        let dest = format_image_markdown_destination(&target);
                        snippets.push((format!("![{alt}]({dest})"), true));
                        if let Some(warning) = warning {
                            self.note(warning, cx);
                        }
                    }
                    Ok(LocalImagePlan::CopyNow {
                        target_dir,
                        alt,
                        warning,
                    }) => {
                        if let Ok(orig_target) =
                            format_image_reference_with_yaml(doc_path.as_deref(), yaml, path, &images)
                        {
                            let dest = format_image_markdown_destination(&orig_target);
                            snippets.push((format!("![{alt}]({dest})"), true));
                            if let Some((_, list)) = async_copy_batches
                                .iter_mut()
                                .find(|(dir, _)| dir == &target_dir)
                            {
                                list.push(PendingImageCopyItem {
                                    source_path: path.clone(),
                                    fallback_target: orig_target,
                                });
                            } else {
                                async_copy_batches.push((
                                    target_dir,
                                    vec![PendingImageCopyItem {
                                        source_path: path.clone(),
                                        fallback_target: orig_target,
                                    }],
                                ));
                            }
                        }
                        if let Some(warning) = warning {
                            self.note(warning, cx);
                        }
                    }
                    Ok(LocalImagePlan::NeedsCreateDir {
                        target_dir,
                        fallback_target,
                        alt,
                        warning,
                    }) => {
                        let dest = format_image_markdown_destination(&fallback_target);
                        snippets.push((format!("![{alt}]({dest})"), true));
                        if pending_folder_dir.is_none() {
                            pending_folder_dir = Some(target_dir.clone());
                        }
                        if pending_folder_dir.as_ref() == Some(&target_dir) {
                            pending_folder_items.push(PendingImageCopyItem {
                                source_path: path.clone(),
                                fallback_target,
                            });
                        }
                        if let Some(warning) = warning {
                            self.note(warning, cx);
                        }
                    }
                    Err(err) => self.note(format!("{err:#}"), cx),
                }
            } else if let Ok(link) = format_markdown_link(doc_path.as_deref(), path) {
                snippets.push((link, false));
            }
        }

        if snippets.is_empty() {
            return;
        }
        let first_is_image = snippets[0].1;
        let raw_texts: Vec<String> = snippets.into_iter().map(|(s, _)| s).collect();
        let caret = editor.read(cx).editor.selection.range().start;
        let leading_space = first_is_image && needs_leading_space_before_image(&doc_snapshot, caret);
        let joined = join_dropped_snippets(&raw_texts, leading_space);
        editor.update(cx, |ed, cx| {
            ed.insert_images_collapsed(None, &joined, window, cx);
        });

        let generation = editor.read(cx).editor.generation;
        for (target_dir, items) in async_copy_batches {
            self.spawn_async_image_copy(id, doc_path.clone(), generation, target_dir, items, cx);
        }
        if let Some(target_dir) = pending_folder_dir
            && !pending_folder_items.is_empty()
        {
            self.open_image_folder_modal(
                PendingImageCopyBatch {
                    tab_id: id,
                    doc_path,
                    generation,
                    target_dir,
                    kind: PendingImageBatchKind::LocalCopy(pending_folder_items),
                },
                window,
                cx,
            );
        }
    }

    /// 剪贴板粘贴包含 `<img>` 的 `CF_HTML` 富文本片段（复用拖放媒体提取与落盘管线）。
    fn paste_rich_html(
        &mut self,
        id: TabId,
        html_fragment: String,
        source_url: Option<String>,
        plain: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let media = extract_html_media(&html_fragment, source_url.as_deref());
        if media.is_empty() {
            if let Some(text) = plain
                && let Some(tab) = self.tab_by_id(id)
            {
                tab.editor.update(cx, |ed, cx| ed.paste_plain_text(&text, cx));
            }
            return;
        }
        let mut local_paths = Vec::new();
        let mut web_items = Vec::new();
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
            let lower = src.to_ascii_lowercase();
            if lower.starts_with("file:") || lower.starts_with("wkfile:") {
                if let Some(p) = parse_file_uri_path(&src) {
                    local_paths.push(p);
                }
            } else if lower.starts_with("http://")
                || lower.starts_with("https://")
                || lower.starts_with("data:")
            {
                web_items.push(DroppedWebImage {
                    src,
                    alt,
                    title,
                    href,
                    referer: source_url.clone(),
                    fallback_bytes: None,
                    fallback_name: None,
                });
            }
        }
        let had_local = !local_paths.is_empty();
        if had_local {
            self.paste_files(id, local_paths, window, cx);
        }
        if !web_items.is_empty() {
            self.insert_web_images(id, web_items, None, window, cx);
        } else if !had_local
            && let Some(text) = plain
            && let Some(tab) = self.tab_by_id(id)
        {
            tab.editor.update(cx, |ed, cx| ed.paste_plain_text(&text, cx));
        }
    }

    pub(super) fn open_image_folder_modal(
        &mut self,
        batch: PendingImageCopyBatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        self.image_folder_modal.open(batch, window, cx);
        self.sync_overlay_blocks(cx);
    }

    pub(super) fn close_image_folder_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.image_folder_modal.close(cx).is_some() {
            self.sync_overlay_blocks(cx);
            self.focus_active_editor(window, cx);
            cx.notify();
        }
    }

    pub(super) fn confirm_image_folder_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(batch) = self.image_folder_modal.close(cx) else {
            return;
        };
        self.sync_overlay_blocks(cx);
        let Some(tab) = self.tab_by_id(batch.tab_id) else {
            self.focus_active_editor(window, cx);
            cx.notify();
            return;
        };
        let ed = tab.editor.clone();
        let valid = tab.doc.path == batch.doc_path
            && ed.read(cx).editor.generation == batch.generation
            && !ed.read(cx).readonly;
        if !valid {
            self.note("文档已切换或为只读，已保留原图片路径引用", cx);
            ed.read(cx).focus_view(window);
            cx.notify();
            return;
        }
        match batch.kind {
            PendingImageBatchKind::LocalCopy(items) => {
                self.spawn_async_image_copy(
                    batch.tab_id,
                    batch.doc_path,
                    batch.generation,
                    batch.target_dir,
                    items,
                    cx,
                );
            }
            PendingImageBatchKind::WebDownload(items) => {
                self.spawn_async_web_download(
                    batch.tab_id,
                    batch.doc_path,
                    batch.generation,
                    Some(batch.target_dir),
                    items,
                    cx,
                );
            }
        }
        ed.read(cx).focus_view(window);
        cx.notify();
    }

    /// 根据「对网络位置的图片应用上述规则」异步下载粘贴文本中的远程图片并替换为真实本地路径。
    fn download_web_images(
        &mut self,
        id: TabId,
        urls: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = urls
            .into_iter()
            .map(|orig_url| PendingWebDownloadItem {
                orig_url,
                referer: None,
                fallback_bytes: None,
                fallback_name: None,
            })
            .collect();
        self.maybe_schedule_web_downloads(id, items, window, cx);
    }

    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ed) = self.active_editor() {
            ed.update(cx, |ed, cx| table::grid_commit(ed, window, cx));
        }
        self.close_file_menu(cx);
        self.close_view_menu(cx);
        self.close_quick_open(window, cx);
        self.close_rename_modal(window, cx);
        self.close_table_modal(window, cx);
        self.close_image_folder_modal(window, cx);
        self.close_palette(window, cx);
        self.content_footer.close_word_count(cx);
        self.editor_toolbar.close_menus(cx);
        if self.editor_context_menu.open {
            self.close_editor_context_menu(false, window, cx);
        }
        self.sidebar.update(cx, |sb, cx| sb.dismiss_menu(cx));
        AppHub::open_settings_window(cx);
    }

    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs_bar.cancel_drag() {
            cx.notify();
            return;
        }
        if cx.stop_active_drag(window) {
            self.tabs_bar.clear_sidebar_drop();
            cx.notify();
            return;
        }
        // 1. 主页文件菜单（含「打开最近文件」二级子菜单）与视图菜单
        if self.file_menu.open {
            self.close_file_menu(cx);
            return;
        }
        if self.view_menu.open {
            self.close_view_menu(cx);
            return;
        }
        if self.tabs_bar.close_context() {
            cx.notify();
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
        if self.image_folder_modal.open {
            self.close_image_folder_modal(window, cx);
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
            self.focus_active_editor(window, cx);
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
        // 7.5 右下角缩放胶囊（先取消数字编辑并交回焦点，再收起胶囊）
        if self.zoom_bar.open {
            if self.zoom_bar.is_editing() {
                self.cancel_zoom_bar_edit(window, cx);
            } else {
                self.zoom_bar.close(cx);
            }
            return;
        }
        // 8. 标签下拉菜单、查找条
        if self.tabs_bar.close_list() {
            cx.notify();
            return;
        }
        if self.find.open {
            self.close_find(window, cx);
            return;
        }
        // 9. 侧栏跨文件搜索与悬浮侧栏
        if self.sidebar.update(cx, |sb, cx| sb.dismiss_search(cx)) {
            self.focus_active_editor(window, cx);
            return;
        }
        if self.sidebar.read(cx).floating {
            self.dismiss_floating_sidebar(false, cx);
            return;
        }
        // 10. 编辑器内部层级（表格 / 代码块 / IME / 联想 / 实时块）
        if let Some(ed) = self.active_editor() {
            ed.update(cx, |ed, cx| {
                let _ = ed.handle_esc_layer(window, cx);
            });
        }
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
            if let Some(ed) = self.active_editor() {
                ed.update(cx, |ed, cx| {
                    ed.editor.hits.clear();
                    ed.editor.hit = None;
                    cx.notify();
                });
            }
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

    fn active_find_document(&self, cx: &App) -> Option<FindDocument> {
        let tab = self.active_tab()?;
        let ed = &tab.editor.read(cx).editor;
        Some(FindDocument {
            tab_id: tab.id,
            generation: ed.generation,
            revision: ed.doc.revision(),
            source_mode: ed.source,
        })
    }

    pub fn refresh_find(&mut self, force: bool, reveal_hit: bool, cx: &mut Context<Self>) {
        if !self.find.open {
            return;
        }
        let Some(document) = self.active_find_document(cx) else {
            self.find.clear_results();
            return;
        };
        let Some(query) = self.find.submitted_query.clone() else {
            return;
        };
        let request = FindRequest {
            document,
            query,
            options: self.find.options,
        };
        if !force
            && (self.find.result_for.as_ref() == Some(&request)
                || self.find.pending_request.as_ref() == Some(&request))
        {
            return;
        }
        // 等待新结果期间，旧标签的高亮和查找导航都立即失效。
        if let Some(old_tab) = self.find.invalidate_results()
            && let Some(tab) = self.tab_by_id(old_tab)
        {
            tab.editor.update(cx, |ed, cx| {
                ed.editor.hits.clear();
                ed.editor.hit = None;
                cx.notify();
            });
        }
        let Some(active_ed) = self.active_editor() else {
            return;
        };
        let snapshot = FindText::from_editor(active_ed.read(cx));
        let seq = self.find.search_seq;
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.find.search_cancel = cancel.clone();
        self.find.pending_request = Some(request.clone());
        let options = request.options;
        let debounce_ms = if force { 0 } else { 80 };

        self.find.search_task = Some(cx.spawn(async move |weak, cx| {
            if debounce_ms > 0 {
                cx.background_executor()
                    .timer(Duration::from_millis(debounce_ms))
                    .await;
            }
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            let bg_cancel = cancel.clone();
            let bg_query = request.query.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    if bg_cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        return None;
                    }
                    let (text, fenced_skip) = snapshot.into_parts();
                    if bg_cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        return None;
                    }
                    Some(FindBarState::run_search_bg(
                        &text,
                        &bg_query,
                        options,
                        &fenced_skip,
                    ))
                })
                .await;
            let Some(result) = result else {
                return;
            };
            _ = weak.update(cx, |this, cx| {
                let Some(doc) = this.active_find_document(cx) else {
                    return;
                };
                if !this.find.open
                    || this.find.search_seq != seq
                    || !request.matches(
                        doc,
                        this.find.submitted_query.as_deref(),
                        this.find.options,
                    )
                {
                    return;
                }
                let (hits, active, first_offset) =
                    this.find.apply_async_result(request, result);
                if let Some(ed) = this.active_editor() {
                    ed.update(cx, |ed, cx| {
                        ed.editor.hits = hits;
                        ed.editor.hit = active;
                        if reveal_hit && let Some(off) = first_offset {
                            ed.scroll_find_hit_to_center(off, cx);
                        } else {
                            cx.notify();
                        }
                    });
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn find_step(&mut self, forward: bool, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.active_find_document(cx) else {
            return;
        };
        if let Some((hit_ix, offset)) = self.find.step(document, forward) {
            if let Some(ed) = self.active_editor() {
                ed.update(cx, |ed, cx| {
                    ed.editor.hit = Some(hit_ix);
                    ed.scroll_find_hit_to_center(offset, cx);
                });
            }
            cx.notify();
        }
    }

    pub fn open_find(
        &mut self,
        with_replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.has_tabs() {
            return;
        }
        self.content_footer.close_word_count(cx);
        let prefill = self
            .active_editor()
            .and_then(|ed| ed.read(cx).selected_single_line_text());
        let has_prefill = prefill.is_some();
        self.find.open(with_replace, prefill.as_deref(), window, cx);
        self.refresh_find(has_prefill, false, cx);
        cx.notify();
    }

    pub fn toggle_find_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find.open {
            return;
        }
        self.find.replace_open = !self.find.replace_open;
        if self.find.replace_open && !self.find.field.read(cx).text().is_empty() {
            self.find.focus_replace_field(window, cx);
        } else {
            self.find.focus_find_field(window, cx);
        }
        cx.notify();
    }

    pub fn replace_current_find(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(ed) = self.active_editor().cloned() else {
            return;
        };
        if ed.read(cx).readonly {
            self.note("只读模式下无法编辑", cx);
            return;
        }
        let query = self.find.field.read(cx).text();
        if query.is_empty() {
            return;
        }
        self.find.submitted_query = Some(query.clone());
        let Some(document) = self.active_find_document(cx) else {
            return;
        };

        let (text, fenced_skip) = FindText::from_editor(ed.read(cx)).into_parts();

        // 若防抖检索尚未落地或文档版本已变，先就地同步检索再执行替换。
        let synced = self
            .find
            .result_for
            .as_ref()
            .is_some_and(|req| req.matches(document, Some(query.as_str()), self.find.options));
        if !synced {
            let request = FindRequest {
                document,
                query: query.clone(),
                options: self.find.options,
            };
            let result =
                FindBarState::run_search_bg(&text, &query, self.find.options, &fenced_skip);
            let (hits, active, _) = self.find.apply_async_result(request, result);
            ed.update(cx, |view, cx| {
                view.editor.hits = hits;
                view.editor.hit = active;
                cx.notify();
            });
        }

        if self.find.hits.is_empty() {
            cx.notify();
            return;
        }
        let hit_idx = self.find.current.min(self.find.hits.len() - 1);
        let hit = self.find.hits[hit_idx].clone();
        // 即使缓存命中仍对应当前文档版本，执行前也用本次快照的围栏范围复核。
        if overlaps_sorted_ranges(&hit, &fenced_skip) {
            self.refresh_find(true, false, cx);
            return;
        }
        let replacement = self.find.replace_field.read(cx).text();
        let expanded = match pumice_core::expand_replacement(
            &text,
            hit.clone(),
            &query,
            &replacement,
            self.find.options,
        ) {
            Ok(out) => out,
            Err(err) => {
                self.find.error = Some(err);
                cx.notify();
                return;
            }
        };

        self.find.pending_select_from = Some(hit.start + expanded.len());
        let replaced = ed.update(cx, |view, cx| {
            view.replace_find_range(hit, &expanded, None, false, cx)
        });
        if replaced {
            self.refresh_find(true, true, cx);
        }
    }

    pub fn replace_all_find(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(ed) = self.active_editor().cloned() else {
            return;
        };
        if ed.read(cx).readonly {
            self.note("只读模式下无法编辑", cx);
            return;
        }
        let query = self.find.field.read(cx).text();
        if query.is_empty() {
            return;
        }
        let replacement = self.find.replace_field.read(cx).text();
        let (text, fenced_skip) = FindText::from_editor(ed.read(cx)).into_parts();
        let plan = match pumice_core::replace_all_matches(
            &text,
            &query,
            &replacement,
            self.find.options,
            &fenced_skip,
        ) {
            Ok(Some(plan)) => plan,
            Ok(None) => {
                self.toast.show("未找到匹配项", cx);
                return;
            }
            Err(err) => {
                self.find.error = Some(err);
                cx.notify();
                return;
            }
        };
        let count = plan.count;
        let caret = Selection::caret(plan.range.start + plan.replacement.len());
        let replaced = ed.update(cx, |view, cx| {
            view.replace_find_range(plan.range, &plan.replacement, Some(caret), false, cx)
        });
        if replaced {
            self.find.submitted_query = Some(query);
            self.find.pending_select_from = None;
            self.refresh_find(true, false, cx);
            self.toast.show(format!("已替换 {count} 处"), cx);
        }
    }

    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find.close(cx) {
            return;
        }
        if let Some(ed) = self.active_editor() {
            ed.update(cx, |ed, cx| {
                ed.editor.hits.clear();
                ed.editor.hit = None;
                ed.focus_view(window);
                cx.notify();
            });
        } else {
            self.workspace_focus.focus(window);
        }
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
            self.focus_active_editor(window, cx);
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
        let readonly = self.active_editor().is_some_and(|ed| ed.read(cx).readonly);
        if readonly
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
            Command::Find => self.open_find(false, window, cx),
            Command::Replace => self.open_find(true, window, cx),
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
            Command::Format(fmt) => {
                if let Some(ed) = self.active_editor() {
                    ed.update(cx, |ed, cx| ed.apply_toolbar_format(fmt, window, cx));
                }
            }
            Command::CopyMarkdown => {
                if let Some(ed) = self.active_editor() {
                    ed.update(cx, |ed, cx| ed.copy_as_markdown_cmd(window, cx));
                }
            }
            Command::CopyHtml => {
                if let Some(ed) = self.active_editor() {
                    ed.update(cx, |ed, cx| ed.copy_as_html_cmd(window, cx));
                }
            }
            Command::CopyPlain => {
                if let Some(ed) = self.active_editor() {
                    ed.update(cx, |ed, cx| ed.copy_plain_cmd(window, cx));
                }
            }
            Command::PastePlain => {
                if let Some(ed) = self.active_editor() {
                    ed.update(cx, |ed, cx| ed.paste_as_plain_cmd(window, cx));
                }
            }
            Command::FrontMatter => {
                if let Some(ed) = self.active_editor() {
                    ed.update(cx, |ed, cx| ed.insert_front_matter(window, cx));
                }
            }
            Command::MathBlock => {
                if let Some(ed) = self.active_editor() {
                    ed.update(cx, |ed, cx| ed.insert_math_block_cmd(window, cx));
                }
            }
            Command::CodeBlock => {
                if let Some(ed) = self.active_editor() {
                    ed.update(cx, |ed, cx| ed.insert_code_block_cmd(window, cx));
                }
            }
            Command::TableSource => {
                if let Some(ed) = self.active_editor() {
                    ed.update(cx, |ed, cx| table::grid_toggle_source(ed, window, cx));
                }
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
            || self.image_folder_modal.open
            || self.file_menu.open
            || self.view_menu.open
            || self.editor_context_menu.open;
        if blocked {
            self.dismiss_floating_sidebar(false, cx);
        }
        let preserve_selection = self.preserve_active_selection();
        let preserve_caret_tab = self
            .editor_context_menu
            .open
            .then_some(self.editor_context_menu.target_tab)
            .flatten();
        for tab in self.all_tabs() {
            let preserve_caret = preserve_caret_tab == Some(tab.id);
            tab.editor.update(cx, |ed, cx| {
                ed.set_sidebar_reserved_width(sb_width);
                ed.set_overlay_state(blocked, preserve_selection, preserve_caret, cx);
            });
        }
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
        if let Some(ed) = self.active_editor() {
            ed.update(cx, |ed, cx| ed.page_scroll(direction, cx));
        }
    }

    fn render_editor_pane(
        &self,
        pane: PaneId,
        width: f32,
        sidebar_w: f32,
        toolbar_snapshot: Option<EditorToolbarSnapshot>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(tab) = self.pane(pane).active() else {
            return div().into_any_element();
        };
        let is_split_layout = self.split.enabled || self.split.visibility.is_running();
        tab.editor.update(cx, |ed, cx| {
            ed.set_sidebar_reserved_width(sidebar_w);
            ed.set_pane_width(is_split_layout.then_some(width), cx);
        });
        let focused = self.split.focused == pane;
        let id = tab.id;
        let entity = cx.entity().clone();
        let readonly = tab.editor.read(cx).readonly;
        let show_toolbar = self.editor_toolbar.should_render();
        div()
            .id(match pane {
                PaneId::Left => "left-editor-pane",
                PaneId::Right => "right-editor-pane",
            })
            .relative()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .w(px(width))
            .h_full()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.focus_editor_tab(id, window, cx);
                }),
            )
            .child(
                tab.editor_view
                    .clone()
                    .cached(StyleRefinement::default().flex_1().min_h_0().w_full()),
            )
            .when(focused && show_toolbar, |el| {
                el.child(render_editor_toolbar(
                    toolbar_snapshot
                        .or(self.editor_toolbar.last_snapshot)
                        .unwrap_or_default(),
                    &self.editor_toolbar,
                    width,
                    &entity,
                    window,
                    cx,
                ))
            })
            .when(focused, |el| {
                el.children(self.find.render(width, readonly, &entity, cx))
            })
            .into_any_element()
    }

    fn is_sidebar_hover_blocked(&self) -> bool {
        self.palette.open
            || self.quick_open.open
            || self.rename_modal.open
            || self.table_modal.open
            || self.image_folder_modal.open
            || self.file_menu.open
            || self.view_menu.open
            || self.editor_context_menu.open
            || self.tabs_bar.is_dragging()
            || self.split.divider_dragging.is_some()
    }

    fn dismiss_floating_sidebar(&mut self, instant: bool, cx: &mut Context<Self>) {
        self.sidebar_hover.cancel_all();
        if self.sidebar.read(cx).floating || (instant && self.sidebar.read(cx).is_floating_rendered())
        {
            self.sidebar
                .update(cx, |sb, cx| sb.set_floating(false, instant, cx));
            cx.notify();
        }
    }

    fn schedule_floating_sidebar_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sidebar_hover.open_timer.is_some() {
            return;
        }
        let seq = self.sidebar_hover.next_seq();
        self.sidebar_hover.open_timer = Some(cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(SIDEBAR_HOVER_OPEN_MS))
                .await;
            _ = weak.update_in(cx, |this, window, cx| {
                if this.sidebar_hover.seq != seq {
                    return;
                }
                this.sidebar_hover.open_timer = None;
                if window.is_window_hovered()
                    && this.session.settings.sidebar.hover_reveal
                    && !this.sidebar.read(cx).visible
                    && !this.is_sidebar_hover_blocked()
                    && !cx.has_active_drag()
                {
                    this.sidebar
                        .update(cx, |sb, cx| sb.set_floating(true, false, cx));
                    cx.notify();
                }
            });
        }));
    }

    fn schedule_floating_sidebar_close(&mut self, cx: &mut Context<Self>) {
        if self.sidebar_hover.close_timer.is_some() {
            return;
        }
        let seq = self.sidebar_hover.next_seq();
        self.sidebar_hover.close_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(SIDEBAR_HOVER_CLOSE_MS))
                .await;
            _ = weak.update(cx, |this, cx| {
                if this.sidebar_hover.seq != seq {
                    return;
                }
                this.sidebar_hover.close_timer = None;
                let sb = this.sidebar.read(cx);
                if sb.floating && !sb.has_floating_interaction_lock() && !cx.has_active_drag() {
                    this.sidebar
                        .update(cx, |sb, cx| sb.set_floating(false, false, cx));
                    cx.notify();
                }
            });
        }));
    }

    fn update_sidebar_hover_reveal(
        &mut self,
        pos: Point<Pixels>,
        pointer_pressed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sb = self.sidebar.read(cx);
        let input = HoverEvalInput {
            enabled: self.session.settings.sidebar.hover_reveal,
            sidebar_docked: sb.visible,
            floating: sb.floating,
            blocked_by_overlay: self.is_sidebar_hover_blocked(),
            interaction_locked: sb.has_floating_interaction_lock(),
            active_drag: cx.has_active_drag(),
            pointer_pressed,
            pointer_x: f32::from(pos.x),
            pointer_y: f32::from(pos.y),
            titlebar_height: metrics::TITLEBAR_H,
            sidebar_width: sb.state.width,
        };
        match decide_hover_action(input) {
            HoverAction::ScheduleOpen => {
                self.sidebar_hover.cancel_close();
                self.schedule_floating_sidebar_open(window, cx);
            }
            HoverAction::CancelOpen => {
                self.sidebar_hover.cancel_open();
            }
            HoverAction::ScheduleClose => {
                self.sidebar_hover.cancel_open();
                self.schedule_floating_sidebar_close(cx);
            }
            HoverAction::CancelClose => {
                self.sidebar_hover.cancel_close();
            }
            HoverAction::ForceClose => {
                self.dismiss_floating_sidebar(false, cx);
            }
        }
    }

    fn handle_global_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 捕获阶段处理侧栏调宽与边缘悬停，避免浮层或工具栏的 `.occlude()` 阻断父级命中。
        let mut resized = false;
        self.sidebar.update(cx, |sb, cx| {
            resized = sb.handle_resize_move(event, cx);
        });
        if resized {
            let w = if self.sidebar.read(cx).visible {
                self.sidebar.read(cx).state.width
            } else {
                0.0
            };
            for tab in self.all_tabs() {
                tab.editor
                    .update(cx, |ed, _| ed.set_sidebar_reserved_width(w));
            }
        }
        self.update_sidebar_hover_reveal(event.position, event.pressed_button.is_some(), window, cx);
    }

    fn handle_window_mouse_exit(&mut self, cx: &mut Context<Self>) {
        self.sidebar_hover.cancel_open();
        let sb = self.sidebar.read(cx);
        if sb.floating && !sb.has_floating_interaction_lock() && !cx.has_active_drag() {
            self.schedule_floating_sidebar_close(cx);
        }
    }

    fn handle_global_mouse_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        // 按下时即取消待展开任务，避免指针保持静止而未触发下一次移动检查。
        self.sidebar_hover.cancel_open();
        let sb = self.sidebar.read(cx);
        if should_dismiss_on_mouse_down(
            sb.floating,
            sb.has_floating_interaction_lock(),
            f32::from(event.position.x),
            f32::from(event.position.y),
            metrics::TITLEBAR_H,
            sb.state.width,
        ) {
            self.dismiss_floating_sidebar(false, cx);
        }
    }

    fn handle_global_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor_context_menu.open && !self.editor_context_menu.contains_point(event.position)
        {
            // 对标 Typora：滚轮滚动时立即收起右键菜单并恢复编辑器焦点，同一次滚轮随即滚动正文。
            self.close_editor_context_menu(true, window, cx);
        }
    }

    fn finish_pointer_drag(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.finish_tab_drag(position, window, cx) {
            return;
        }
        self.split.divider_dragging = None;
        self.sidebar.update(cx, |sb, cx| {
            sb.handle_resize_up(cx);
        });
        cx.notify();
        if let Some(ed) = self.active_editor() {
            ed.update(cx, |ed, cx| ed.handle_mouse_up(position, window, cx));
        }
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Windows 的窗口离开消息只更新悬停状态并触发重绘，不派发鼠标离开事件。
        if !window.is_window_hovered()
            && (self.sidebar_hover.open_timer.is_some() || self.sidebar.read(cx).floating)
        {
            self.handle_window_mouse_exit(cx);
        }
        if !cx.has_active_drag() {
            self.tabs_bar.clear_sidebar_drop();
        }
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
        if let Some(ed) = self.active_editor().cloned()
            && ed.read(cx).preserve_active_selection != preserve_selection
        {
            ed.update(cx, |ed, cx| {
                ed.set_preserve_active_selection(preserve_selection, cx);
            });
        }
        let theme = *cx.theme();
        let entity = cx.entity().clone();
        let has_tabs = self.has_tabs();

        let (doc_dirty, stats, lines, source_mode, readonly, doc_saving, doc_conflict, doc_has_path, selection_stats) =
            if let Some(tab) = self.active_tab() {
                let ed = tab.editor.read(cx);
                let doc_dirty = ed.editor.doc.is_dirty();
                let stats = ed.editor.stats;
                let lines = ed.editor.doc.line_count();
                let selection_key = SelectionStatsKey::new(tab.id, ed);
                let readonly = ed.readonly;
                let doc_saving = tab.doc.saving;
                let doc_conflict = tab.doc.conflict;
                let doc_has_path = tab.doc.path.is_some();
                let SelectionStatsKey {
                    selection,
                    source_mode,
                    markdown_options: md_opts,
                    ..
                } = selection_key;
                let selection_stats = if selection.range().is_empty() {
                    self.selection_stats_cache = None;
                    self.selection_stats_pending = None;
                    self.selection_stats_task.take();
                    None
                } else if let Some(cached) = self.selection_stats_cache
                    && cached.key == selection_key
                {
                    cached.stats
                } else {
                    let sel_range = selection.range();
                    if sel_range.len() <= 64 * 1024 {
                        self.selection_stats_pending = None;
                        self.selection_stats_task.take();
                        let computed = {
                            let ed = self.active_editor().expect("当前存在活动标签").read(cx);
                            count_selection_stats(&ed.editor.doc, selection, source_mode, md_opts)
                        };
                        self.selection_stats_cache = Some(SelectionStatsCache {
                            key: selection_key,
                            stats: computed,
                        });
                        computed
                    } else {
                        // 大选区（如 4 MiB 全选 Ctrl+A）改为 120ms 防抖后台统计，不阻塞渲染帧。
                        if self.selection_stats_pending != Some(selection_key) {
                            self.selection_stats_pending = Some(selection_key);
                            let snapshot = self
                                .active_editor()
                                .expect("当前存在活动标签")
                                .read(cx)
                                .editor
                                .doc
                                .snapshot();
                            let range = sel_range.clone();
                            self.selection_stats_task = Some(cx.spawn(async move |weak, cx| {
                                cx.background_executor()
                                    .timer(Duration::from_millis(120))
                                    .await;
                                let computed = cx
                                    .background_executor()
                                    .spawn(async move {
                                        let end = range.end.min(snapshot.len_bytes());
                                        let start = range.start.min(end);
                                        let slice = snapshot.byte_slice(start..end).to_string();
                                        let s = if source_mode || slice.len() > 256 * 1024 {
                                            pumice_core::count_plain_stats(&slice)
                                        } else {
                                            let vis =
                                                pumice_core::markdown::stats::extract_visible_text(
                                                    &slice, false, md_opts,
                                                );
                                            pumice_core::DocStats {
                                                words: pumice_core::markdown::stats::count_typora_words(
                                                    &vis,
                                                ),
                                                chars: pumice_core::count_markdown_chars(&vis),
                                            }
                                        };
                                        Some(SelectionStats {
                                            words: s.words,
                                            chars: s.chars,
                                        })
                                    })
                                    .await;
                                _ = weak.update(cx, |this, cx| {
                                    if this.selection_stats_pending != Some(selection_key) {
                                        return;
                                    }
                                    this.selection_stats_pending = None;
                                    let Some(tab) = this.active_tab() else {
                                        return;
                                    };
                                    // 标签可在防抖或计算期间切换，回填前重新核对实际选区。
                                    if SelectionStatsKey::new(tab.id, tab.editor.read(cx))
                                        != selection_key
                                    {
                                        return;
                                    }
                                    this.selection_stats_cache = Some(SelectionStatsCache {
                                        key: selection_key,
                                        stats: computed,
                                    });
                                    cx.notify();
                                });
                            }));
                        }
                        None
                    }
                };
                (
                    doc_dirty,
                    stats,
                    lines,
                    source_mode,
                    readonly,
                    doc_saving,
                    doc_conflict,
                    doc_has_path,
                    selection_stats,
                )
            } else {
                self.selection_stats_cache = None;
                self.selection_stats_pending = None;
                self.selection_stats_task.take();
                (
                    false,
                    pumice_core::DocStats::default(),
                    0,
                    false,
                    false,
                    false,
                    false,
                    false,
                    None,
                )
            };
        let now = std::time::Instant::now();
        let sidebar_w = self.sidebar.update(cx, |sb, _| sb.sample_width(now));
        let sidebar_float_t = self
            .sidebar
            .update(cx, |sb, _| sb.sample_floating_progress(now));
        let sb = self.sidebar.read(cx);
        let sidebar_visible = sb.visible;
        let sidebar_floating_rendered = sb.is_floating_rendered();
        let sidebar_full_w = sb.state.width;
        let sidebar_outline = sb.show_outline;
        let sidebar_search = sb.state.search_open;
        let sidebar_view_mode = sb.settings.view_mode;
        if sb.is_width_animating()
            | sb.is_floating_animating()
            | self.split.ratio.advance(now)
            | self.split.visibility.advance(now)
        {
            window.request_animation_frame();
        }
        let content_w = (f32::from(window.viewport_size().width) - sidebar_w).max(0.0);
        let divider_w = content_w * self.split.ratio.value() / 100.;
        let split_visibility = self.split.visibility.value();
        let left_w = content_w - (content_w - divider_w) * split_visibility;
        let sidebar_overlay = self
            .sidebar
            .update(cx, |sb, cx| sb.render_overlays(window, cx));
        self.update_title(window);

        let tabs = self.render_tabs_wrapper(sidebar_w, sidebar_w + left_w, window, cx);
        let titlebar = render_titlebar(
            TitlebarProps {
                file_menu_open: self.file_menu.open,
                file_menu_trigger_bounds: self.file_menu.trigger_bounds.clone(),
                view_menu_open: self.view_menu.open,
                view_menu_trigger_bounds: self.view_menu.trigger_bounds.clone(),
                sidebar_open: sidebar_visible,
                sidebar_width: sidebar_w,
                is_dark: theme.dark,
                is_maximized: window.is_maximized(),
            },
            tabs,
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
            saving: doc_saving,
            conflict: doc_conflict,
            words_per_minute: self.session.settings.display.effective_words_per_minute(),
        };
        let toolbar_snapshot = (has_tabs && show_toolbar && !self.editor_toolbar.hint_mode)
            .then(|| {
                self.active_editor()
                    .map(|ed| ed.read(cx).toolbar_snapshot(cx))
            })
            .flatten();
        if let Some(snap) = toolbar_snapshot {
            self.editor_toolbar.last_snapshot = Some(snap);
        }
        let right_w_preview = content_w - left_w;
        let collapsed_right_preview =
            !self.split.enabled && self.split.collapse_keep == PaneId::Right;
        let main_w_preview = if collapsed_right_preview {
            content_w - divider_w * split_visibility
        } else {
            left_w
        };
        let focused_pane_w = if self.split.enabled && self.split.focused == PaneId::Right {
            right_w_preview
        } else {
            main_w_preview
        };
        let toolbar_visible = has_tabs && (show_toolbar || self.editor_toolbar.hint_mode);
        self.editor_toolbar.sync_frame(
            toolbar_visible,
            toolbar_snapshot
                .or(self.editor_toolbar.last_snapshot)
                .unwrap_or_default(),
            focused_pane_w,
            now,
            window,
            theme,
        );
        if self.editor_toolbar.advance(now) {
            window.request_animation_frame();
        }

        let main_area: AnyElement = {
            let (can_cache_sidebar, sb_cache_w) = {
                let sb = self.sidebar.read(cx);
                let cacheable = !sb.is_width_animating()
                    && sb.state.inline_edit.is_none()
                    && !sb.state.search_open;
                (cacheable, sidebar_w)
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
            let stage_bounds = self.split.stage_bounds.clone();
            let right_w = content_w - left_w;
            let collapsed_right = !self.split.enabled && self.split.collapse_keep == PaneId::Right;
            let gap = if collapsed_right {
                divider_w * split_visibility
            } else {
                0.
            };
            let main_w = if collapsed_right {
                content_w - gap
            } else {
                left_w
            };
            let mut row = div()
                .relative()
                .flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    canvas(
                        move |bounds, _, _| stage_bounds.set(bounds),
                        |_, _, _, _| (),
                    )
                    .absolute()
                    .inset_0(),
                );
            if has_tabs {
                row = row
                    .when(gap > 0., |el| el.child(div().w(px(gap)).flex_shrink_0()))
                    .child(self.render_editor_pane(
                        PaneId::Left,
                        main_w,
                        sidebar_w,
                        toolbar_snapshot,
                        window,
                        cx,
                    ));
                if self.split.enabled {
                    row = row
                        .child(self.render_editor_pane(
                            PaneId::Right,
                            right_w,
                            sidebar_w,
                            toolbar_snapshot,
                            window,
                            cx,
                        ))
                        .child(self.render_split_divider(left_w, cx));
                }
            } else {
                row = row.child(render_empty_workspace(&entity, cx));
            }
            row = row.children(self.render_split_drop_zone(cx));
            // 仅在常驻展开或常驻宽度的收起过渡期挂载文档流内侧栏；
            // 完全收起态（含悬停浮层展开/收起全程）不挂载流内节点，保证编辑区零像素抖动。
            let mount_docked_sidebar =
                !sidebar_floating_rendered && (sidebar_visible || sidebar_w > 0.01);
            div()
                .relative()
                .flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .when(mount_docked_sidebar, |el| el.child(sidebar_el))
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .child(row)
                        .when(has_tabs && show_status_bar, |el| {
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
                        }),
                )
                .when(sidebar_floating_rendered, |el| {
                    let offset_x = -sidebar_full_w * (1.0 - sidebar_float_t);
                    el.child(
                        div()
                            .id("sidebar-floating-overlay")
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(px(offset_x))
                            .w(px(sidebar_full_w))
                            .opacity(sidebar_float_t.clamp(0.0, 1.0))
                            .occlude()
                            .child(self.sidebar.clone()),
                    )
                })
                .into_any_element()
        };

        let show_external_drop_border = self.external_drop_hover && !self.external_drag_active;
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
                this.open_find(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Replace, window, cx| {
                this.open_find(true, window, cx);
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
            .when(show_external_drop_border, |el| {
                el.border_2()
                    .border_color(theme::fade(theme.accent.primary, 0.72))
            })
            .on_drag_move::<DraggedEntry>(cx.listener(|this, event, window, cx| {
                this.handle_sidebar_drag_move(event, window, cx);
            }))
            .on_drop(cx.listener(|this, drag: &DraggedEntry, window, cx| {
                this.handle_sidebar_drop(drag, window, cx);
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.last_external_drop_pos.is_some() {
                    this.clear_external_drop_indicator(cx);
                }
                if this.handle_tab_move(event, cx) {
                    return;
                }
                if this.move_split_divider(event, cx) {
                    return;
                }
                if let Some(ed) = this.active_editor() {
                    ed.update(cx, |ed, cx| ed.handle_mouse_move(event, cx));
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, window, cx| {
                    this.finish_pointer_drag(event.position, window, cx)
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, window, cx| {
                    this.finish_pointer_drag(event.position, window, cx)
                }),
            )
            // 窗口级捕获鼠标监听（置顶确保先于所有子元素捕获）：避免 `.occlude()` 浮层阻断侧栏悬停展开/收起与拖拽调宽。
            .child({
                let hover_entity = entity.clone();
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        let move_entity = hover_entity.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture {
                                _ = move_entity.update(cx, |this, cx| {
                                    this.handle_global_mouse_move(event, window, cx);
                                });
                            }
                        });
                        let down_entity = hover_entity.clone();
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture {
                                _ = down_entity.update(cx, |this, cx| {
                                    this.handle_global_mouse_down(event, cx);
                                });
                            }
                        });
                        let wheel_entity = hover_entity.clone();
                        window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture {
                                _ = wheel_entity.update(cx, |this, cx| {
                                    this.handle_global_wheel(event, window, cx);
                                });
                            }
                        });
                    },
                )
                .absolute()
                .size_0()
            })
            .child(titlebar)
            .child(main_area)
            // 键盘焦点的占位节点不参与标题栏的原生鼠标命中。
            .child(
                div()
                    .id("workspace-focus")
                    .absolute()
                    .size(px(0.))
                    .track_focus(&self.workspace_focus),
            );

        root = root
            .children(self.render_tab_menu(window, cx))
            .children(self.render_drag_ghost(cx));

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
        if let Some(image_folder_el) = self.image_folder_modal.render(&entity, cx) {
            root = root.child(image_folder_el);
        }
        if let Some(file_menu_el) = self.file_menu.render(
            has_tabs,
            doc_has_path,
            doc_conflict,
            &self.session.settings.recent,
            window.viewport_size(),
            &entity,
            cx,
        ) {
            root = root.child(file_menu_el);
        }
        if let Some(view_menu_el) = self.view_menu.render(
            ViewMenuProps {
                has_doc: has_tabs,
                sidebar_visible,
                sidebar_outline,
                sidebar_search,
                sidebar_view_mode,
                source_mode,
                readonly,
                focus_mode: self.session.settings.editor.focus_mode,
                typewriter_mode: self.session.settings.editor.typewriter_mode,
                show_status_bar,
                show_toolbar_active: show_toolbar && !self.editor_toolbar.hint_mode,
                show_live_line_numbers: self.session.settings.display.show_live_line_numbers,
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
        if let Some(zoom_el) = self.zoom_bar.render(
            self.session.settings.display.effective_zoom_factor(),
            self.session.settings.display.zoom_percent(),
            has_tabs && show_status_bar,
            &entity,
            window,
            cx,
        ) {
            root = root.child(zoom_el);
        }
        if let Some(toast_el) = self
            .toast
            .render(has_tabs && show_status_bar, self.zoom_bar.open, cx)
        {
            root = root.child(toast_el);
        }
        if window.is_window_active()
            && let Some(tooltip_el) = crate::ui::render_active_tooltip(window, cx)
        {
            root = root.child(tooltip_el);
        }

        root
    }
}

#[allow(dead_code)]
fn _use_selection(_: Selection) {}
