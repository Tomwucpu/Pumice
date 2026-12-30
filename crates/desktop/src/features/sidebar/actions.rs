//! 侧栏目录挂载、目录监听、CRUD、拖拽移动、键盘导航与跨文件搜索执行。

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, atomic::{AtomicBool, Ordering as AtomicOrdering}},
    time::{Duration, Instant},
};

use gpui::*;
use pumice_storage::{
    FileEntry, FileFilter, FolderWatcher, LIBRARY_OVERSIZE_LIMIT, MAX_RECENT_FOLDERS, MoveConflict,
    SidebarTab, SidebarViewMode, SortBy, SortOrder, create_file_with_ext, create_folder,
    duplicate_file, is_editable_text, list_folder, move_entry, open_with_default_app,
    rename_entry, scan_library, search_folder, split_name_parts, trash_entry,
};

use super::{
    SidebarEvent, SidebarView,
    state::{ContextMenuState, ContextTarget, DraggedEntry, InlineEdit, step_selection},
};
use crate::ui::{Field, file_dialog, theme::metrics};

impl SidebarView {
    pub(super) fn set_item_hover(&mut self, key: SharedString, hovered: bool, cx: &mut Context<Self>) {
        if hovered && self.state.overlay_open() {
            return;
        }
        if self.state.item_hover.set_hover(key, hovered, Instant::now()) {
            cx.notify();
        }
    }

    pub(super) fn set_overlay_hover(
        &mut self,
        key: SharedString,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        if self.state.overlay_hover.set_hover(key, hovered, Instant::now()) {
            cx.notify();
        }
    }

    pub fn sync_hover_from_window(&mut self, window: &Window) {
        let bounds = self.state.sidebar_bounds.get();
        let inside = self.visible
            && bounds.size.width > px(0.)
            && bounds.size.height > px(0.)
            && bounds.contains(&window.mouse_position());
        self.state.hovered = inside;
        if !inside {
            self.state.footer_hovered = false;
        }
    }

    fn clear_background_hovers(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.state.item_hover.clear(true, now);
        self.state.resize_hovered = false;
        self.outline.update(cx, |outline, cx| outline.clear_hover(cx));
    }

    pub(super) fn open_context_menu(
        &mut self,
        position: Point<Pixels>,
        target: ContextTarget,
        cx: &mut Context<Self>,
    ) {
        self.state.footer_menu_open = false;
        self.state.context_menu = Some(ContextMenuState { position, target });
        self.clear_background_hovers(cx);
        self.state.overlay_hover.clear(true, Instant::now());
        cx.notify();
    }

    pub fn close_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.state.context_menu.take().is_some() {
            self.state.overlay_hover.clear(true, Instant::now());
            cx.notify();
        }
    }

    pub fn set_footer_menu_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.state.footer_menu_open == open {
            return;
        }
        self.state.footer_menu_open = open;
        if open {
            self.state.context_menu = None;
            self.clear_background_hovers(cx);
        }
        self.state.overlay_hover.clear(true, Instant::now());
        cx.notify();
    }

    /// 挂载或切换侧栏根目录，记录最近目录、启动监听并刷新视图。
    pub fn mount_folder(&mut self, path: PathBuf, persist: bool, cx: &mut Context<Self>) {
        let path = std::path::absolute(&path).unwrap_or(path);
        if !path.is_dir() {
            cx.emit(SidebarEvent::Notice(format!("目录不存在：{}", path.display())));
            return;
        }
        self.state.root = Some(path.clone());
        self.state.folders.clear();
        self.state.invalidate_tree_cache();
        self.state.library = None;
        self.state.reset_library_heights();
        self.state.selected_path = None;
        self.state.footer_menu_open = false;
        self.state.context_menu = None;
        self.state.inline_edit = None;
        self.state.search_cancel.store(true, AtomicOrdering::Relaxed);
        self.state.search_task = None;
        self.state.search_searching = false;
        self.state.search_submitted_query = None;
        self.state.search_results.clear();
        self.state.search_error = None;
        self.state.search_collapsed.clear();
        self.state.clear_hover();
        self.state.active_anim.reset();
        self.state.reset_footer_hidden();

        let before = self.settings.clone();
        self.settings.root_folder = Some(path.clone());
        self.record_recent_folder(&path);
        if persist {
            self.emit_settings_change(before, cx);
        }

        self.start_folder_watcher(&path, cx);
        self.refresh(cx);

        if let Some(doc_path) = self.active_path.clone()
            && doc_path.starts_with(&path)
        {
            self.reveal_in_tree(&doc_path, cx);
        }
    }

    fn record_recent_folder(&mut self, path: &Path) {
        if !self.remember_recent {
            return;
        }
        let recent = &mut self.settings.recent_folders;
        recent.retain(|p| p != path);
        recent.insert(0, path.to_owned());
        recent.truncate(MAX_RECENT_FOLDERS);
    }

    fn start_folder_watcher(&mut self, root: &Path, cx: &mut Context<Self>) {
        self.state.watcher = None;
        self.state.watcher_task = None;
        match FolderWatcher::watch_split(root) {
            Ok((watcher, mut receiver)) => {
                self.state.watcher = Some(watcher);
                let watched_root = root.to_path_buf();
                self.state.watcher_task = Some(cx.spawn(async move |weak, cx| {
                    // 事件驱动阻塞等待：空闲时零定时器唤醒与零 CPU，突发变更在 300ms 静默期合并刷新一次。
                    loop {
                        let (changed, next_rx) = cx
                            .background_executor()
                            .spawn(async move {
                                let changed = receiver.wait_debounced(Duration::from_millis(300));
                                (changed, receiver)
                            })
                            .await;
                        receiver = next_rx;
                        if !changed {
                            break;
                        }
                        let keep_going = weak
                            .update(cx, |this, cx| {
                                if this.state.root.as_ref() != Some(&watched_root) {
                                    return false;
                                }
                                this.refresh(cx);
                                true
                            })
                            .unwrap_or(false);
                        if !keep_going {
                            break;
                        }
                    }
                }));
            }
            Err(error) => {
                cx.emit(SidebarEvent::Notice(format!("无法监听目录变化：{error:#}")));
            }
        }
    }

    pub fn choose_folder_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_busy {
            return;
        }
        self.modal_busy = true;
        let parent = file_dialog::parent_hwnd(window);
        let opts = file_dialog::PickFolderOptions {
            title: Some("打开文件夹".to_owned()),
            directory: None,
        };
        cx.spawn_in(window, async move |weak, cx| {
            let picked = file_dialog::pick_folder(parent, opts);
            _ = weak.update_in(cx, |this, window, cx| {
                this.modal_busy = false;
                this.sync_hover_from_window(window);
                match picked {
                    Ok(Some(path)) => this.mount_folder(path, true, cx),
                    Ok(None) => cx.notify(),
                    Err(err) => {
                        cx.emit(SidebarEvent::Notice(format!("无法打开文件夹选择框：{err:#}")));
                    }
                }
            });
        })
        .detach();
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.state.root.clone() else {
            return;
        };
        self.state.refresh_gen += 1;
        let generation = self.state.refresh_gen;

        let mut expanded: Vec<PathBuf> = self
            .state
            .folders
            .keys()
            .filter(|dir| dir.exists() && dir.starts_with(&root))
            .cloned()
            .collect();
        if !expanded.contains(&root) {
            expanded.insert(0, root.clone());
        }

        let settings = self.settings.clone();
        let tree_filter = FileFilter::compile_tree(&settings).unwrap_or_else(|_| {
            let mut fallback = settings.clone();
            fallback.tree_filter_mode = pumice_storage::TreeFilterMode::Supported;
            FileFilter::compile_tree(&fallback).unwrap()
        });

        self.state.folders.clear();
        for dir in &expanded {
            self.state.folders.insert(dir.clone(), None);
        }
        self.state.invalidate_tree_cache();

        let sort_by = settings.sort_by;
        let sort_order = settings.sort_order;
        let group_by_folder = settings.group_by_folder;
        let root_for_tree = root.clone();
        cx.spawn(async move |weak, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let mut map = BTreeMap::new();
                    for dir in expanded {
                        if let Ok(entries) = list_folder(
                            &dir,
                            &root_for_tree,
                            &tree_filter,
                            sort_by,
                            sort_order,
                            group_by_folder,
                        ) {
                            map.insert(dir, entries);
                        }
                    }
                    map
                })
                .await;
            _ = weak.update(cx, |this, cx| {
                if this.state.refresh_gen == generation && this.state.root.as_ref() == Some(&root)
                {
                    this.state.folders.clear();
                    for (dir, entries) in loaded {
                        this.state.folders.insert(dir, Some(entries));
                    }
                    this.state.invalidate_tree_cache();
                    cx.notify();
                }
            });
        })
        .detach();

        if settings.view_mode == SidebarViewMode::Library {
            self.refresh_library(generation, cx);
        } else {
            self.state.library = None;
            self.state.reset_library_heights();
            self.state.library_loading = false;
        }
        cx.notify();
    }

    fn refresh_library(&mut self, generation: u64, cx: &mut Context<Self>) {
        let Some(root) = self.state.root.clone() else {
            return;
        };
        let settings = self.settings.clone();
        let lib_filter = FileFilter::compile_library(&settings).unwrap_or_else(|_| {
            let mut fallback = settings.clone();
            fallback.library_filter_mode = pumice_storage::LibraryFilterMode::Supported;
            FileFilter::compile_library(&fallback).unwrap()
        });
        self.state.library_loading = true;
        let sort_by = settings.sort_by;
        let sort_order = settings.sort_order;
        let group_by_folder = settings.group_by_folder;
        cx.spawn(async move |weak, cx| {
            let root_scan = root.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    scan_library(
                        &root_scan,
                        &lib_filter,
                        sort_by,
                        sort_order,
                        group_by_folder,
                        LIBRARY_OVERSIZE_LIMIT,
                    )
                })
                .await;
            _ = weak.update(cx, |this, cx| {
                if this.state.refresh_gen == generation && this.state.root.as_ref() == Some(&root)
                {
                    this.state.library_loading = false;
                    match result {
                        Ok(res) => {
                            this.state.library = Some(res);
                            this.state.reset_library_heights();
                        }
                        Err(err) => {
                            cx.emit(SidebarEvent::Notice(format!("扫描文件库失败：{err:#}")));
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn toggle_tree_folder(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let Some(root) = self.state.root.clone() else {
            return;
        };
        if self.state.folders.contains_key(&dir) {
            let to_remove: Vec<PathBuf> = self
                .state
                .folders
                .keys()
                .filter(|k| *k == &dir || k.starts_with(&dir))
                .cloned()
                .collect();
            for key in to_remove {
                self.state.folders.remove(&key);
            }
            self.state.invalidate_tree_cache();
            cx.notify();
            return;
        }
        self.expand_tree_folder(dir, root, cx);
    }

    fn expand_tree_folder(&mut self, dir: PathBuf, root: PathBuf, cx: &mut Context<Self>) {
        if self.state.folders.contains_key(&dir) {
            return;
        }
        self.state.folders.insert(dir.clone(), None);
        self.state.invalidate_tree_cache();
        let settings = self.settings.clone();
        let filter = FileFilter::compile_tree(&settings).unwrap_or_else(|_| {
            let mut fallback = settings.clone();
            fallback.tree_filter_mode = pumice_storage::TreeFilterMode::Supported;
            FileFilter::compile_tree(&fallback).unwrap()
        });
        let generation = self.state.refresh_gen;
        cx.spawn(async move |weak, cx| {
            let dir_bg = dir.clone();
            let root_bg = root.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    list_folder(
                        &dir_bg,
                        &root_bg,
                        &filter,
                        settings.sort_by,
                        settings.sort_order,
                        settings.group_by_folder,
                    )
                })
                .await;
            _ = weak.update(cx, |this, cx| {
                if this.state.refresh_gen == generation
                    && this.state.root.as_ref() == Some(&root)
                    && matches!(this.state.folders.get(&dir), Some(None))
                {
                    match res {
                        Ok(entries) => {
                            this.state.folders.insert(dir, Some(entries));
                        }
                        Err(err) => {
                            this.state.folders.remove(&dir);
                            cx.emit(SidebarEvent::Notice(format!("无法读取目录：{err:#}")));
                        }
                    }
                    this.state.invalidate_tree_cache();
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// 自动展开文件所在的祖先目录并更新侧栏选中态。
    pub fn reveal_in_tree(&mut self, file: &Path, cx: &mut Context<Self>) {
        let Some(root) = self.state.root.clone() else {
            return;
        };
        if !file.starts_with(&root) {
            return;
        }
        self.state.selected_path = Some(file.to_path_buf());
        let mut cur = file.parent();
        let mut ancestors = Vec::new();
        while let Some(dir) = cur {
            if dir.starts_with(&root) {
                ancestors.push(dir.to_path_buf());
            }
            if dir == root {
                break;
            }
            cur = dir.parent();
        }
        ancestors.reverse();
        for dir in ancestors {
            if !self.state.folders.contains_key(&dir) {
                self.expand_tree_folder(dir, root.clone(), cx);
            }
        }
    }

    pub fn set_view_mode(&mut self, mode: SidebarViewMode, cx: &mut Context<Self>) {
        let before = self.settings.clone();
        self.switch_view_mode(mode, cx);
        self.emit_settings_change(before, cx);
    }

    pub(super) fn switch_view_mode(&mut self, mode: SidebarViewMode, cx: &mut Context<Self>) {
        if self.settings.view_mode == mode {
            return;
        }
        self.settings.view_mode = mode;
        self.settings.active_tab = SidebarTab::Files;
        self.show_outline = false;
        self.state.search_open = false;
        self.state.search_expand.set_target(0.0, Instant::now(), true);
        self.state.inline_edit = None;
        self.state.search_cancel.store(true, AtomicOrdering::Relaxed);
        self.state.search_task = None;
        self.state.search_searching = false;
        self.state.search_submitted_query = None;
        self.state.search_results.clear();
        self.state.search_error = None;
        self.state.search_collapsed.clear();
        self.state.clear_hover();
        self.state.active_anim.reset();
        self.refresh(cx);
    }

    pub fn toggle_view_mode(&mut self, cx: &mut Context<Self>) {
        let next = match self.settings.view_mode {
            SidebarViewMode::Tree => SidebarViewMode::Library,
            SidebarViewMode::Library => SidebarViewMode::Tree,
        };
        self.set_view_mode(next, cx);
    }

    pub(super) fn set_sort(&mut self, by: SortBy, cx: &mut Context<Self>) {
        let before = self.settings.clone();
        if self.settings.sort_by == by {
            self.settings.sort_order = match self.settings.sort_order {
                SortOrder::Asc => SortOrder::Desc,
                SortOrder::Desc => SortOrder::Asc,
            };
        } else {
            self.settings.sort_by = by;
            self.settings.sort_order = match by {
                SortBy::Modified | SortBy::Created => SortOrder::Desc,
                SortBy::Natural | SortBy::Name => SortOrder::Asc,
            };
        }
        self.emit_settings_change(before, cx);
        self.refresh(cx);
    }

    pub(super) fn toggle_group_by_folder(&mut self, cx: &mut Context<Self>) {
        let before = self.settings.clone();
        self.settings.group_by_folder = !self.settings.group_by_folder;
        self.emit_settings_change(before, cx);
        self.refresh(cx);
    }

    pub(super) fn toggle_pin_folder(&mut self, folder: &Path, cx: &mut Context<Self>) {
        let before = self.settings.clone();
        let pinned = &mut self.settings.pinned_folders;
        if let Some(pos) = pinned.iter().position(|p| p == folder) {
            pinned.remove(pos);
        } else {
            pinned.push(folder.to_path_buf());
        }
        self.emit_settings_change(before, cx);
        cx.notify();
    }

    pub(super) fn remove_folder_from_list(&mut self, folder: &Path, cx: &mut Context<Self>) {
        let before = self.settings.clone();
        self.settings.pinned_folders.retain(|p| p != folder);
        self.settings.recent_folders.retain(|p| p != folder);
        self.emit_settings_change(before, cx);
        cx.notify();
    }

    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 已处于浮层展开态时保持浮层搜索，不强行挤占正文布局；完全收起态则正常展开侧边栏。
        if !self.visible && !self.floating {
            let before = self.settings.clone();
            self.ensure_visible();
            self.emit_settings_change(before, cx);
        }
        let was_open = self.state.search_open;
        self.state.search_open = true;
        self.state
            .search_expand
            .set_target(1.0, Instant::now(), false);
        self.state.footer_menu_open = false;
        self.state.context_menu = None;
        if !was_open {
            self.state.search_cancel.store(true, AtomicOrdering::Relaxed);
            self.state.search_task = None;
            self.state.search_searching = false;
            self.state.search_submitted_query = None;
            self.state.search_results.clear();
            self.state.search_error = None;
            self.state.search_collapsed.clear();
        }
        self.state.clear_hover();
        let field = self.state.search_field.clone();
        field.update(cx, |f, cx| f.select_all(cx));
        field.read(cx).focus().focus(window);
        cx.notify();
    }

    pub fn close_search(&mut self, cx: &mut Context<Self>) {
        if !self.state.search_open {
            return;
        }
        self.state.search_cancel.store(true, AtomicOrdering::Relaxed);
        self.state.search_task = None;
        self.state.search_open = false;
        self.state
            .search_expand
            .set_target(0.0, Instant::now(), false);
        self.state.search_searching = false;
        if self.show_outline {
            self.outline.update(cx, |o, cx| o.wake_for_visible(cx));
        }
        cx.emit(SidebarEvent::FocusEditor);
        cx.notify();
    }

    /// 按下回车提交跨文件搜索；若输入为空则清除已有结果。
    pub(super) fn submit_cross_search(&mut self, cx: &mut Context<Self>) {
        if !self.state.search_open {
            return;
        }
        let query = self.state.search_field.read(cx).text();
        if query.is_empty() {
            self.state.search_cancel.store(true, AtomicOrdering::Relaxed);
            self.state.search_gen += 1;
            self.state.search_submitted_query = None;
            self.state.search_results.clear();
            self.state.search_error = None;
            self.state.search_searching = false;
            self.state.search_task = None;
            self.state.search_collapsed.clear();
            cx.notify();
            return;
        }
        self.state.search_submitted_query = Some(query.clone());
        self.run_cross_search(query, cx);
    }

    /// 切换大小写/全字/正则选项时，若已提交过搜索则使用已提交关键词自动重搜。
    pub(super) fn rerun_cross_search_if_submitted(&mut self, cx: &mut Context<Self>) {
        if !self.state.search_open {
            return;
        }
        if let Some(query) = self.state.search_submitted_query.clone() {
            self.run_cross_search(query, cx);
        } else {
            cx.notify();
        }
    }

    fn run_cross_search(&mut self, query: String, cx: &mut Context<Self>) {
        if !self.state.search_open {
            return;
        }
        self.state.search_cancel.store(true, AtomicOrdering::Relaxed);
        self.state.search_gen += 1;
        let generation = self.state.search_gen;
        if query.is_empty() {
            self.state.search_results.clear();
            self.state.search_error = None;
            self.state.search_searching = false;
            self.state.search_task = None;
            cx.notify();
            return;
        }
        let Some(root) = self.state.root.clone() else {
            self.state.search_results.clear();
            self.state.search_error = Some("请先打开一个文件夹".into());
            self.state.search_searching = false;
            cx.notify();
            return;
        };

        let cancel = Arc::new(AtomicBool::new(false));
        self.state.search_cancel = cancel.clone();
        self.state.search_searching = true;
        self.state.search_error = None;
        let options = self.state.search_options;
        let filter = FileFilter::compile_tree(&self.settings).unwrap_or_else(|_| {
            let mut fallback = self.settings.clone();
            fallback.tree_filter_mode = pumice_storage::TreeFilterMode::Supported;
            FileFilter::compile_tree(&fallback).unwrap()
        });

        self.state.search_task = Some(cx.spawn(async move |weak, cx| {
            let bg_cancel = cancel.clone();
            let result = cx
                .background_executor()
                .spawn(async move { search_folder(&root, &query, &options, &filter, &bg_cancel) })
                .await;
            if cancel.load(AtomicOrdering::Relaxed) {
                return;
            }
            _ = weak.update(cx, |this, cx| {
                if this.state.search_gen != generation {
                    return;
                }
                this.state.search_searching = false;
                match result {
                    Ok(groups) => {
                        this.state.search_results = groups;
                        this.state.search_error = None;
                    }
                    Err(err) => {
                        this.state.search_results.clear();
                        this.state.search_error = Some(format!("{err:#}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn start_inline_create(
        &mut self,
        dir: PathBuf,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.state.root.clone() else {
            self.choose_folder_dialog(window, cx);
            return;
        };
        if self.settings.view_mode == SidebarViewMode::Library {
            self.set_view_mode(SidebarViewMode::Tree, cx);
        }
        self.show_outline = false;
        self.state.search_open = false;
        self.state.search_expand.set_target(0.0, Instant::now(), true);
        self.state.context_menu = None;
        self.state.footer_menu_open = false;
        self.state.overlay_hover.clear(true, Instant::now());
        if dir != root {
            self.expand_tree_folder(dir.clone(), root, cx);
        }
        let placeholder = if is_dir {
            "新建文件夹名称…".to_owned()
        } else {
            format!("新建文件名（默认 .{}）…", self.default_extension)
        };
        let field = cx.new(|cx| {
            Field::new("", cx)
                .placeholder(placeholder)
                .compact()
                .with_font_size(px(metrics::SIDEBAR_FONT_BASE))
                .with_height(px(metrics::SIDEBAR_INLINE_FIELD_H))
        });
        let focus = field.read(cx).focus().clone();
        self.state.inline_sub = Some(cx.on_blur(&focus, window, |this, _, cx| {
            if this.state.inline_edit.is_some() {
                this.cancel_inline_edit(cx);
            }
        }));
        self.state.inline_edit = Some(InlineEdit::Create { dir, is_dir, field });
        focus.focus(window);
        cx.notify();
    }

    pub(super) fn start_inline_rename(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_dir = path.is_dir();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        let (stem, _) = split_name_parts(&name, is_dir);
        let field = cx.new(|cx| {
            Field::new(&name, cx)
                .compact()
                .with_font_size(px(metrics::SIDEBAR_FONT_BASE))
                .with_height(px(metrics::SIDEBAR_INLINE_FIELD_H))
        });
        let focus = field.read(cx).focus().clone();
        field.update(cx, |f, cx| {
            f.select_range(0..stem.len(), cx);
        });
        self.state.inline_sub = Some(cx.on_blur(&focus, window, |this, _, cx| {
            if this.state.inline_edit.is_some() {
                this.cancel_inline_edit(cx);
            }
        }));
        self.state.inline_edit = Some(InlineEdit::Rename {
            path,
            is_dir,
            field,
        });
        self.state.context_menu = None;
        self.state.overlay_hover.clear(true, Instant::now());
        focus.focus(window);
        cx.notify();
    }

    pub fn cancel_inline_edit(&mut self, cx: &mut Context<Self>) {
        self.state.inline_edit = None;
        self.state.inline_sub = None;
        cx.notify();
    }

    pub(super) fn commit_inline_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.state.inline_edit.take() else {
            return;
        };
        self.state.inline_sub = None;
        let text = edit.field().read(cx).text();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            cx.emit(SidebarEvent::FocusEditor);
            cx.notify();
            return;
        }
        match edit {
            InlineEdit::Create { dir, is_dir, .. } => {
                let res = if is_dir {
                    create_folder(&dir, trimmed)
                } else {
                    create_file_with_ext(&dir, trimmed, &self.default_extension)
                };
                match res {
                    Ok(created) => {
                        self.refresh(cx);
                        if !is_dir {
                            cx.emit(SidebarEvent::OpenFile(created));
                        } else {
                            self.state.selected_path = Some(created);
                            self.state.focus.focus(window);
                        }
                    }
                    Err(err) => cx.emit(SidebarEvent::Notice(format!("{err:#}"))),
                }
            }
            InlineEdit::Rename { path, is_dir, .. } => match rename_entry(&path, trimmed) {
                Ok(new_path) => {
                    cx.emit(SidebarEvent::FileRenamed {
                        from: path.clone(),
                        to: new_path.clone(),
                        is_dir,
                    });
                    if self.state.selected_path.as_ref() == Some(&path) {
                        self.state.selected_path = Some(new_path);
                    }
                    self.refresh(cx);
                    self.state.focus.focus(window);
                }
                Err(err) => cx.emit(SidebarEvent::Notice(format!("{err:#}"))),
            },
        }
        cx.notify();
    }

    pub(super) fn duplicate_sidebar_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        match duplicate_file(&path) {
            Ok(copy) => {
                self.refresh(cx);
                cx.emit(SidebarEvent::OpenFile(copy));
            }
            Err(err) => cx.emit(SidebarEvent::Notice(format!("{err:#}"))),
        }
    }

    pub(super) fn confirm_trash_entry(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_busy {
            return;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("此项目")
            .to_owned();
        self.modal_busy = true;
        self.state.context_menu = None;
        self.state.overlay_hover.clear(true, Instant::now());
        let reply = window.prompt(
            PromptLevel::Warning,
            &format!("将“{name}”移至回收站？"),
            Some("您可以从系统回收站恢复该文件或文件夹。"),
            &["移至回收站", "取消"],
            cx,
        );
        cx.spawn_in(window, async move |weak, cx| {
            let answer = reply.await.ok();
            _ = weak.update_in(cx, |this, _, cx| {
                this.modal_busy = false;
                if answer == Some(0) {
                    match trash_entry(&path) {
                        Ok(()) => {
                            if this
                                .state
                                .selected_path
                                .as_ref()
                                .is_some_and(|sel| sel == &path || sel.starts_with(&path))
                            {
                                this.state.selected_path = None;
                            }
                            this.refresh(cx);
                            cx.emit(SidebarEvent::FileTrashed(path));
                            cx.emit(SidebarEvent::Toast("已移至回收站".into()));
                        }
                        Err(err) => cx.emit(SidebarEvent::Notice(format!("{err:#}"))),
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn handle_drop(
        &mut self,
        drag: &DraggedEntry,
        target_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if drag.path.parent() == Some(target_dir.as_path()) {
            return;
        }
        if drag.is_dir && (target_dir == drag.path || target_dir.starts_with(&drag.path)) {
            cx.emit(SidebarEvent::Notice(
                "不能将文件夹移动到自身或其子目录中".into(),
            ));
            return;
        }
        let dest = target_dir.join(&drag.name);
        if !dest.exists() {
            self.execute_move(drag.path.clone(), target_dir, drag.is_dir, MoveConflict::Abort, cx);
            return;
        }
        if self.modal_busy {
            return;
        }
        self.modal_busy = true;
        let from = drag.path.clone();
        let is_dir = drag.is_dir;
        let name = drag.name.clone();
        let reply = window.prompt(
            PromptLevel::Warning,
            &format!("目标位置已存在同名项目“{name}”"),
            Some("是否继续移动并处理重名冲突？"),
            &["保留两者", "替换", "取消"],
            cx,
        );
        cx.spawn_in(window, async move |weak, cx| {
            let answer = reply.await.ok();
            _ = weak.update_in(cx, |this, _, cx| {
                this.modal_busy = false;
                let conflict = match answer {
                    Some(0) => MoveConflict::KeepBoth,
                    Some(1) => MoveConflict::Replace,
                    _ => return,
                };
                this.execute_move(from, target_dir, is_dir, conflict, cx);
            });
        })
        .detach();
    }

    fn execute_move(
        &mut self,
        from: PathBuf,
        target_dir: PathBuf,
        is_dir: bool,
        conflict: MoveConflict,
        cx: &mut Context<Self>,
    ) {
        match move_entry(&from, &target_dir, conflict) {
            Ok(Some(dest)) => {
                cx.emit(SidebarEvent::FileRenamed {
                    from: from.clone(),
                    to: dest.clone(),
                    is_dir,
                });
                if self.state.selected_path.as_ref() == Some(&from) {
                    self.state.selected_path = Some(dest);
                }
                self.refresh(cx);
            }
            Ok(None) => {}
            Err(err) => cx.emit(SidebarEvent::Notice(format!("{err:#}"))),
        }
    }

    pub(super) fn open_entry(&mut self, entry: &FileEntry, cx: &mut Context<Self>) {
        if entry.is_dir {
            self.toggle_tree_folder(entry.path.clone(), cx);
        } else if entry.editable {
            cx.emit(SidebarEvent::OpenFile(entry.path.clone()));
        } else if let Err(err) = open_with_default_app(&entry.path) {
            cx.emit(SidebarEvent::Notice(format!("{err:#}")));
        }
    }

    pub(super) fn open_path_smart(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if path.is_dir() {
            self.toggle_tree_folder(path, cx);
        } else if is_editable_text(&path) {
            cx.emit(SidebarEvent::OpenFile(path));
        } else if let Err(err) = open_with_default_app(&path) {
            cx.emit(SidebarEvent::Notice(format!("{err:#}")));
        }
    }

    pub(super) fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.inline_edit.is_some() || self.state.search_open || self.show_outline {
            return;
        }
        let key = event.keystroke.key.as_str();
        let mode = self.settings.view_mode;
        match key {
            "up" | "down" => {
                let paths = self.state.visible_nav_paths(mode);
                let delta = if key == "up" { -1 } else { 1 };
                if let Some(next) = step_selection(&paths, self.state.selected_path.as_deref(), delta)
                {
                    self.state.selected_path = Some(next);
                    cx.notify();
                }
                cx.stop_propagation();
            }
            "right" if mode == SidebarViewMode::Tree => {
                if let Some(sel) = self.state.selected_path.clone() {
                    let items = self.state.cached_tree_items();
                    if let Some(pos) = items.iter().position(|it| it.entry.path == sel) {
                        let item = &items[pos];
                        if item.entry.is_dir {
                            if !item.expanded {
                                if let Some(root) = self.state.root.clone() {
                                    self.expand_tree_folder(sel, root, cx);
                                }
                            } else if let Some(child) = items.get(pos + 1)
                                && child.depth > item.depth
                            {
                                self.state.selected_path = Some(child.entry.path.clone());
                                cx.notify();
                            }
                        }
                    }
                }
                cx.stop_propagation();
            }
            "left" if mode == SidebarViewMode::Tree => {
                if let Some(sel) = self.state.selected_path.clone() {
                    let items = self.state.cached_tree_items();
                    if let Some(item) = items.iter().find(|it| it.entry.path == sel) {
                        if item.entry.is_dir && item.expanded {
                            self.toggle_tree_folder(sel, cx);
                        } else if item.depth > 0 {
                            self.state.selected_path = Some(item.parent.clone());
                            cx.notify();
                        }
                    }
                }
                cx.stop_propagation();
            }
            "enter" => {
                if let Some(sel) = self.state.selected_path.clone() {
                    self.open_path_smart(sel, cx);
                }
                cx.stop_propagation();
            }
            "f2" => {
                if let Some(sel) = self.state.selected_path.clone() {
                    self.start_inline_rename(sel, window, cx);
                }
                cx.stop_propagation();
            }
            "delete" => {
                if let Some(sel) = self.state.selected_path.clone() {
                    self.confirm_trash_entry(sel, window, cx);
                }
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    pub fn handle_resize_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        let Some((start_x, start_w)) = self.state.resizing else {
            return false;
        };
        let delta = f32::from(event.position.x - start_x);
        let next = (start_w + delta).clamp(metrics::SIDEBAR_MIN_W, metrics::SIDEBAR_MAX_W);
        if (next - self.state.width).abs() > 0.25 {
            self.state.width = next;
            cx.notify();
        }
        true
    }

    pub fn handle_resize_up(&mut self, cx: &mut Context<Self>) -> bool {
        if self.state.resizing.take().is_none() {
            return false;
        }
        let before = self.settings.clone();
        self.settings.width = self.state.width;
        self.emit_settings_change(before, cx);
        cx.notify();
        true
    }
}
