use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering as AtomicOrdering},
    },
    time::{Duration, Instant, SystemTime},
};

use gpui::{prelude::*, *};
use pumice_storage::{
    FileEntry, FileFilter, FileSearchGroup, FolderWatcher, LIBRARY_OVERSIZE_LIMIT,
    LibraryScanResult, MAX_RECENT_FOLDERS, MoveConflict, SearchOptions, SidebarSettings,
    SidebarViewMode, SortBy, SortOrder, create_file, create_folder, duplicate_file, list_folder,
    move_entry, open_with_default_app, rename_entry, reveal_in_explorer, scan_library,
    search_folder, split_name_parts, trash_entry,
};

use crate::{
    anim,
    field::Field,
    icons, outline,
    theme::{self, Theme, metrics},
    workspace::{Destination, Tip, Workspace},
};

const SETTLED_EPSILON: f32 = 0.0005;

/// 顶部「文件 / 大纲」分段控件的滑块几何参数（轨道内边距 3px、右侧搜索按钮 28px、间距 6px）。
pub fn segmented_metrics(sidebar_width: f32) -> (f32, f32) {
    let w = sidebar_width.clamp(metrics::SIDEBAR_MIN_W, metrics::SIDEBAR_MAX_W);
    let track_w = (w - 24. - 28. - 6. - 6.).max(80.);
    let thumb_w = track_w * 0.5;
    (3.0, thumb_w)
}

#[derive(Clone, Debug)]
pub struct DraggedEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
}

struct DragBadge {
    label: SharedString,
    theme: Theme,
}

impl Render for DragBadge {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(10.))
            .py(px(5.))
            .rounded(px(6.))
            .bg(self.theme.panel_bg)
            .border_1()
            .border_color(self.theme.accent)
            .text_size(px(12.))
            .text_color(self.theme.text)
            .shadow(vec![BoxShadow {
                color: self.theme.shadow.into(),
                offset: point(px(0.), px(6.)),
                blur_radius: px(16.),
                spread_radius: px(-4.),
            }])
            .child(self.label.clone())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextTarget {
    File(PathBuf),
    Folder(PathBuf),
    Empty,
}

#[derive(Clone, Debug)]
pub struct ContextMenuState {
    pub position: Point<Pixels>,
    pub target: ContextTarget,
}

#[derive(Clone)]
pub enum InlineEdit {
    Rename {
        path: PathBuf,
        is_dir: bool,
        field: Entity<Field>,
    },
    Create {
        dir: PathBuf,
        is_dir: bool,
        field: Entity<Field>,
    },
}

impl InlineEdit {
    fn field(&self) -> &Entity<Field> {
        match self {
            InlineEdit::Rename { field, .. } | InlineEdit::Create { field, .. } => field,
        }
    }
}

/// 树视图与键盘导航共享的可见行快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisibleTreeItem {
    pub entry: FileEntry,
    pub parent: PathBuf,
    pub depth: usize,
    pub expanded: bool,
}

/// 单个可中断缓动值：目标变更时从当前插值平滑转向，避免闪烁与跳变。
#[derive(Clone, Debug)]
pub(crate) struct Tween {
    from: f32,
    to: f32,
    value: f32,
    started: Option<Instant>,
    duration: Duration,
}

impl Tween {
    pub(crate) fn settled(value: f32, duration: Duration) -> Self {
        Self {
            from: value,
            to: value,
            value,
            started: None,
            duration,
        }
    }

    pub(crate) fn set_target(&mut self, target: f32, now: Instant, instant: bool) {
        if instant {
            self.from = target;
            self.to = target;
            self.value = target;
            self.started = None;
            return;
        }
        if (self.to - target).abs() <= 1e-4 {
            return;
        }
        self.advance(now);
        self.from = self.value;
        self.to = target;
        self.started = Some(now);
    }

    pub(crate) fn advance(&mut self, now: Instant) -> bool {
        let Some(started) = self.started else {
            return false;
        };
        let total = self.duration.as_secs_f32();
        let progress = if total <= f32::EPSILON {
            1.0
        } else {
            (now.saturating_duration_since(started).as_secs_f32() / total).clamp(0.0, 1.0)
        };
        self.value = anim::lerp(self.from, self.to, anim::ease_out(progress));
        if progress >= 1.0 {
            self.value = self.to;
            self.started = None;
            false
        } else {
            true
        }
    }

    fn is_idle_zero(&self) -> bool {
        self.started.is_none() && self.value <= SETTLED_EPSILON
    }

    pub(crate) fn value(&self) -> f32 {
        self.value
    }
}

/// 侧栏列表项悬停动画器：按 key 独立管理缓动，旧项离开事件不会误清已进入的新项。
#[derive(Clone, Debug, Default)]
pub struct HoverAnimator {
    current: Option<SharedString>,
    tweens: HashMap<SharedString, Tween>,
}

impl HoverAnimator {
    pub fn set_hover(&mut self, key: SharedString, hovered: bool, now: Instant) -> bool {
        let prev = self.current.clone();
        if hovered {
            if self.current.as_ref() == Some(&key) {
                return false;
            }
            self.current = Some(key);
        } else if self.current.as_ref() == Some(&key) {
            self.current = None;
        } else {
            return false;
        }

        if let Some(old) = prev
            && self.current.as_ref() != Some(&old)
            && let Some(tween) = self.tweens.get_mut(&old)
        {
            tween.set_target(0.0, now, false);
        }
        if let Some(active) = &self.current {
            self.tweens
                .entry(active.clone())
                .or_insert_with(|| Tween::settled(0.0, anim::HOVER))
                .set_target(1.0, now, false);
        }
        true
    }

    pub fn clear(&mut self, instant: bool, now: Instant) -> bool {
        let mut changed = self.current.take().is_some();
        if instant {
            if !self.tweens.is_empty() {
                self.tweens.clear();
                changed = true;
            }
            return changed;
        }
        for tween in self.tweens.values_mut() {
            if tween.to > SETTLED_EPSILON || tween.value > SETTLED_EPSILON {
                tween.set_target(0.0, now, false);
                changed = true;
            }
        }
        changed
    }

    pub fn is_hovered(&self, key: &str) -> bool {
        self.current.as_ref().is_some_and(|cur| cur.as_ref() == key)
    }

    pub fn progress(&self, key: &str) -> f32 {
        self.tweens.get(key).map_or(0.0, |tween| tween.value)
    }

    pub fn advance(&mut self, now: Instant) -> bool {
        let mut running = false;
        for tween in self.tweens.values_mut() {
            running |= tween.advance(now);
        }
        self.tweens.retain(|key, tween| {
            self.current.as_ref() == Some(key) || !tween.is_idle_zero()
        });
        running
    }
}

/// 侧栏当前激活文档高亮的平滑过渡状态，首次加载静默落位，切换文档时平滑切换。
#[derive(Clone, Debug)]
struct ActiveAnimator {
    current: Option<PathBuf>,
    tweens: HashMap<PathBuf, Tween>,
    pending: bool,
}

impl Default for ActiveAnimator {
    fn default() -> Self {
        Self {
            current: None,
            tweens: HashMap::new(),
            pending: true,
        }
    }
}

impl ActiveAnimator {
    fn reset(&mut self) {
        self.current = None;
        self.tweens.clear();
        self.pending = true;
    }

    fn sync(&mut self, active: Option<&Path>, now: Instant) {
        let instant = std::mem::take(&mut self.pending);
        if self.current.as_deref() == active {
            if instant
                && let Some(path) = active
                && !self.tweens.contains_key(path)
            {
                self.tweens
                    .insert(path.to_path_buf(), Tween::settled(1.0, anim::HOVER));
            }
            return;
        }
        if let Some(old) = self.current.take()
            && let Some(tween) = self.tweens.get_mut(&old)
        {
            tween.set_target(0.0, now, instant);
        }
        if let Some(path) = active {
            let owned = path.to_path_buf();
            self.tweens
                .entry(owned.clone())
                .or_insert_with(|| Tween::settled(if instant { 1.0 } else { 0.0 }, anim::HOVER))
                .set_target(1.0, now, instant);
            self.current = Some(owned);
        }
    }

    fn progress(&self, path: &Path) -> f32 {
        self.tweens.get(path).map_or(0.0, |tween| tween.value)
    }

    fn advance(&mut self, now: Instant) -> bool {
        let mut running = false;
        for tween in self.tweens.values_mut() {
            running |= tween.advance(now);
        }
        self.tweens
            .retain(|path, tween| self.current.as_ref() == Some(path) || !tween.is_idle_zero());
        running
    }
}

fn sidebar_hover_handler(
    key: SharedString,
) -> impl Fn(&mut Workspace, &bool, &mut Window, &mut Context<Workspace>) + 'static {
    move |this, hovered: &bool, _, cx| this.set_sidebar_item_hover(key.clone(), *hovered, cx)
}

fn overlay_hover_handler(
    key: SharedString,
) -> impl Fn(&mut Workspace, &bool, &mut Window, &mut Context<Workspace>) + 'static {
    move |this, hovered: &bool, _, cx| this.set_sidebar_overlay_hover(key.clone(), *hovered, cx)
}

pub struct SidebarState {
    pub width: f32,
    pub root: Option<PathBuf>,
    pub folders: BTreeMap<PathBuf, Option<Vec<FileEntry>>>,
    pub library: Option<LibraryScanResult>,
    pub library_loading: bool,
    pub hovered: bool,
    pub footer_menu_open: bool,
    pub context_menu: Option<ContextMenuState>,
    pub inline_edit: Option<InlineEdit>,
    pub search_open: bool,
    pub search_field: Entity<Field>,
    pub search_options: SearchOptions,
    pub search_results: Vec<FileSearchGroup>,
    pub search_error: Option<String>,
    pub search_searching: bool,
    pub search_collapsed: BTreeSet<PathBuf>,
    search_cancel: Arc<AtomicBool>,
    search_task: Option<Task<()>>,
    search_gen: u64,
    pub selected_path: Option<PathBuf>,
    pub resizing: Option<(Pixels, f32)>,
    pub resize_hovered: bool,
    pub focus: FocusHandle,
    pub footer_anim_gen: usize,
    last_footer_visible: bool,
    pub item_hover: HoverAnimator,
    pub overlay_hover: HoverAnimator,
    active_anim: ActiveAnimator,
    watcher: Option<FolderWatcher>,
    watcher_task: Option<Task<()>>,
    refresh_gen: u64,
    inline_sub: Option<Subscription>,
}

impl SidebarState {
    pub fn new(settings: &SidebarSettings, theme: Theme, cx: &mut Context<Workspace>) -> Self {
        let search_field = cx.new(|cx| {
            Field::new("", theme, cx)
                .placeholder("搜索文件内容…")
                .compact()
        });
        let raw_w = if settings.width.is_finite() && settings.width > 0.0 {
            settings.width
        } else {
            metrics::SIDEBAR_DEFAULT_W
        };
        Self {
            width: raw_w.clamp(metrics::SIDEBAR_MIN_W, metrics::SIDEBAR_MAX_W),
            root: None,
            folders: BTreeMap::new(),
            library: None,
            library_loading: false,
            hovered: false,
            footer_menu_open: false,
            context_menu: None,
            inline_edit: None,
            search_open: false,
            search_field,
            search_options: SearchOptions::default(),
            search_results: Vec::new(),
            search_error: None,
            search_searching: false,
            search_collapsed: BTreeSet::new(),
            search_cancel: Arc::new(AtomicBool::new(false)),
            search_task: None,
            search_gen: 0,
            selected_path: None,
            resizing: None,
            resize_hovered: false,
            focus: cx.focus_handle(),
            footer_anim_gen: 0,
            last_footer_visible: true,
            item_hover: HoverAnimator::default(),
            overlay_hover: HoverAnimator::default(),
            active_anim: ActiveAnimator::default(),
            watcher: None,
            watcher_task: None,
            refresh_gen: 0,
            inline_sub: None,
        }
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Workspace>) {
        self.search_field
            .update(cx, |field, cx| field.set_theme(theme, cx));
        if let Some(edit) = &self.inline_edit {
            edit.field()
                .update(cx, |field, cx| field.set_theme(theme, cx));
        }
    }

    pub fn overlay_open(&self) -> bool {
        self.context_menu.is_some() || self.footer_menu_open
    }

    pub fn footer_visible(&self) -> bool {
        self.hovered
            || self.footer_menu_open
            || self.context_menu.is_some()
            || self.root.is_none()
    }

    pub fn clear_hover(&mut self) {
        let now = Instant::now();
        self.item_hover.clear(true, now);
        self.overlay_hover.clear(true, now);
        self.resize_hovered = false;
    }

    pub fn advance_animations(&mut self, active: Option<&Path>, now: Instant) -> bool {
        self.active_anim.sync(active, now);
        let hover_running = self.item_hover.advance(now);
        let overlay_running = self.overlay_hover.advance(now);
        let active_running = self.active_anim.advance(now);
        hover_running || overlay_running || active_running
    }

    pub fn active_progress(&self, path: &Path) -> f32 {
        self.active_anim.progress(path)
    }

    fn sync_footer_anim(&mut self) {
        let visible = self.footer_visible();
        if visible != self.last_footer_visible {
            self.last_footer_visible = visible;
            self.footer_anim_gen += 1;
        }
    }

    pub fn visible_tree_items(&self) -> Vec<VisibleTreeItem> {
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            self.collect_tree_items(root, 0, &mut out);
        }
        out
    }

    fn collect_tree_items(&self, folder: &Path, depth: usize, out: &mut Vec<VisibleTreeItem>) {
        if depth > 64 {
            return;
        }
        let Some(Some(entries)) = self.folders.get(folder) else {
            return;
        };
        for entry in entries {
            let expanded = entry.is_dir && self.folders.contains_key(&entry.path);
            out.push(VisibleTreeItem {
                entry: entry.clone(),
                parent: folder.to_path_buf(),
                depth,
                expanded,
            });
            if expanded {
                self.collect_tree_items(&entry.path, depth + 1, out);
            }
        }
    }

    pub fn visible_nav_paths(&self, mode: SidebarViewMode) -> Vec<PathBuf> {
        match mode {
            SidebarViewMode::Tree => self
                .visible_tree_items()
                .into_iter()
                .map(|item| item.entry.path)
                .collect(),
            SidebarViewMode::Library => match &self.library {
                Some(LibraryScanResult::Items(items)) => {
                    items.iter().map(|item| item.entry.path.clone()).collect()
                }
                _ => Vec::new(),
            },
        }
    }
}

/// 键盘列表移动纯函数，便于单元测试。
pub fn step_selection(paths: &[PathBuf], current: Option<&Path>, delta: isize) -> Option<PathBuf> {
    if paths.is_empty() {
        return None;
    }
    let idx = current
        .and_then(|cur| paths.iter().position(|p| p.as_path() == cur))
        .map_or(0, |pos| {
            (pos as isize + delta).clamp(0, paths.len() as isize - 1) as usize
        });
    Some(paths[idx].clone())
}

impl Workspace {
    fn set_sidebar_item_hover(
        &mut self,
        key: SharedString,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        if hovered && self.sidebar.overlay_open() {
            return;
        }
        if self.sidebar.item_hover.set_hover(key, hovered, Instant::now()) {
            cx.notify();
        }
    }

    fn set_sidebar_overlay_hover(
        &mut self,
        key: SharedString,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        if self
            .sidebar
            .overlay_hover
            .set_hover(key, hovered, Instant::now())
        {
            cx.notify();
        }
    }

    fn clear_background_hovers(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.sidebar.item_hover.clear(true, now);
        self.sidebar.resize_hovered = false;
        self.outline_state.clear_hover();
        self.clear_hover(cx);
    }

    fn open_context_menu(
        &mut self,
        position: Point<Pixels>,
        target: ContextTarget,
        cx: &mut Context<Self>,
    ) {
        self.sidebar.footer_menu_open = false;
        self.sidebar.context_menu = Some(ContextMenuState { position, target });
        self.clear_background_hovers(cx);
        self.sidebar.overlay_hover.clear(true, Instant::now());
        cx.notify();
    }

    pub(crate) fn close_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.sidebar.context_menu.take().is_some() {
            self.sidebar.overlay_hover.clear(true, Instant::now());
            cx.notify();
        }
    }

    pub(crate) fn set_footer_menu_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.sidebar.footer_menu_open == open {
            return;
        }
        self.sidebar.footer_menu_open = open;
        if open {
            self.sidebar.context_menu = None;
            self.clear_background_hovers(cx);
        }
        self.sidebar.overlay_hover.clear(true, Instant::now());
        cx.notify();
    }

    pub(crate) fn init_sidebar(&mut self, cx: &mut Context<Self>) {
        let search_field = self.sidebar.search_field.clone();
        self._subscriptions
            .push(cx.observe(&search_field, |this, _, cx| this.schedule_cross_search(cx)));

        if let Some(root) = self.settings.sidebar.root_folder.clone()
            && root.is_dir()
        {
            self.mount_folder(root, false, cx);
        }
    }

    /// 挂载或切换侧栏根目录，自动记录最近目录、启动目录监听并刷新当前视图。
    pub fn mount_folder(&mut self, path: PathBuf, persist: bool, cx: &mut Context<Self>) {
        let path = std::path::absolute(&path).unwrap_or(path);
        if !path.is_dir() {
            self.note(format!("目录不存在：{}", path.display()), cx);
            return;
        }
        self.sidebar.root = Some(path.clone());
        self.sidebar.folders.clear();
        self.sidebar.library = None;
        self.sidebar.selected_path = None;
        self.sidebar.footer_menu_open = false;
        self.sidebar.context_menu = None;
        self.sidebar.inline_edit = None;
        self.sidebar.clear_hover();
        self.sidebar.active_anim.reset();
        self.sidebar.sync_footer_anim();

        self.settings.sidebar.root_folder = Some(path.clone());
        self.record_recent_folder(&path);
        if persist {
            self.persist_settings(cx);
        }

        self.start_folder_watcher(&path, cx);
        self.refresh_sidebar(cx);

        if let Some(doc_path) = self.path.clone()
            && doc_path.starts_with(&path)
        {
            self.reveal_in_tree(&doc_path, cx);
        }
    }

    fn record_recent_folder(&mut self, path: &Path) {
        let recent = &mut self.settings.sidebar.recent_folders;
        recent.retain(|p| p != path);
        recent.insert(0, path.to_owned());
        recent.truncate(MAX_RECENT_FOLDERS);
    }

    fn start_folder_watcher(&mut self, root: &Path, cx: &mut Context<Self>) {
        self.sidebar.watcher = None;
        self.sidebar.watcher_task = None;
        match FolderWatcher::watch(root) {
            Ok(watcher) => {
                self.sidebar.watcher = Some(watcher);
                let watched_root = root.to_path_buf();
                self.sidebar.watcher_task = Some(cx.spawn(async move |weak, cx| {
                    let mut pending_since: Option<std::time::Instant> = None;
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(180))
                            .await;
                        let keep_going = weak
                            .update(cx, |this, cx| {
                                if this.sidebar.root.as_ref() != Some(&watched_root) {
                                    return false;
                                }
                                let changed = this
                                    .sidebar
                                    .watcher
                                    .as_ref()
                                    .is_some_and(FolderWatcher::take_changed);
                                if changed {
                                    pending_since = Some(std::time::Instant::now());
                                } else if let Some(since) = pending_since
                                    && since.elapsed() >= Duration::from_millis(300)
                                {
                                    pending_since = None;
                                    this.refresh_sidebar(cx);
                                }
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
                self.note(format!("无法监听目录变化：{error:#}"), cx);
            }
        }
    }

    pub(crate) fn choose_folder_dialog(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = rfd::FileDialog::new().pick_folder() {
            self.mount_folder(path, true, cx);
        }
    }

    pub fn refresh_sidebar(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.sidebar.root.clone() else {
            return;
        };
        self.sidebar.refresh_gen += 1;
        let generation = self.sidebar.refresh_gen;

        // 保留当前已展开的目录集合并重新加载；默认始终包含根目录。
        let mut expanded: Vec<PathBuf> = self
            .sidebar
            .folders
            .keys()
            .filter(|dir| dir.exists() && dir.starts_with(&root))
            .cloned()
            .collect();
        if !expanded.contains(&root) {
            expanded.insert(0, root.clone());
        }

        let settings = self.settings.sidebar.clone();
        let tree_filter = FileFilter::compile_tree(&settings)
            .unwrap_or_else(|_| {
                let mut fallback = settings.clone();
                fallback.tree_filter_mode = pumice_storage::TreeFilterMode::Supported;
                FileFilter::compile_tree(&fallback).unwrap()
            });

        self.sidebar.folders.clear();
        for dir in &expanded {
            self.sidebar.folders.insert(dir.clone(), None);
        }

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
                if this.sidebar.refresh_gen == generation
                    && this.sidebar.root.as_ref() == Some(&root)
                {
                    this.sidebar.folders.clear();
                    for (dir, entries) in loaded {
                        this.sidebar.folders.insert(dir, Some(entries));
                    }
                    cx.notify();
                }
            });
        })
        .detach();

        if settings.view_mode == SidebarViewMode::Library {
            self.refresh_library(generation, cx);
        } else {
            self.sidebar.library = None;
            self.sidebar.library_loading = false;
        }
        cx.notify();
    }

    fn refresh_library(&mut self, generation: u64, cx: &mut Context<Self>) {
        let Some(root) = self.sidebar.root.clone() else {
            return;
        };
        let settings = self.settings.sidebar.clone();
        let lib_filter = FileFilter::compile_library(&settings)
            .unwrap_or_else(|_| {
                let mut fallback = settings.clone();
                fallback.library_filter_mode = pumice_storage::LibraryFilterMode::Supported;
                FileFilter::compile_library(&fallback).unwrap()
            });
        self.sidebar.library_loading = true;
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
                if this.sidebar.refresh_gen == generation
                    && this.sidebar.root.as_ref() == Some(&root)
                {
                    this.sidebar.library_loading = false;
                    match result {
                        Ok(res) => this.sidebar.library = Some(res),
                        Err(err) => this.note(format!("扫描文件库失败：{err:#}"), cx),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn toggle_tree_folder(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let Some(root) = self.sidebar.root.clone() else {
            return;
        };
        if self.sidebar.folders.contains_key(&dir) {
            // 折叠该目录及所有已展开的后代目录。
            let to_remove: Vec<PathBuf> = self
                .sidebar
                .folders
                .keys()
                .filter(|k| *k == &dir || k.starts_with(&dir))
                .cloned()
                .collect();
            for key in to_remove {
                self.sidebar.folders.remove(&key);
            }
            cx.notify();
            return;
        }
        self.expand_tree_folder(dir, root, cx);
    }

    fn expand_tree_folder(&mut self, dir: PathBuf, root: PathBuf, cx: &mut Context<Self>) {
        if self.sidebar.folders.contains_key(&dir) {
            return;
        }
        self.sidebar.folders.insert(dir.clone(), None);
        let settings = self.settings.sidebar.clone();
        let filter = FileFilter::compile_tree(&settings)
            .unwrap_or_else(|_| {
                let mut fallback = settings.clone();
                fallback.tree_filter_mode = pumice_storage::TreeFilterMode::Supported;
                FileFilter::compile_tree(&fallback).unwrap()
            });
        let generation = self.sidebar.refresh_gen;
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
                if this.sidebar.refresh_gen == generation
                    && this.sidebar.root.as_ref() == Some(&root)
                    && matches!(this.sidebar.folders.get(&dir), Some(None))
                {
                    match res {
                        Ok(entries) => {
                            this.sidebar.folders.insert(dir, Some(entries));
                        }
                        Err(err) => {
                            this.sidebar.folders.remove(&dir);
                            this.note(format!("无法读取目录：{err:#}"), cx);
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// 自动展开文件所在的祖先目录并更新侧栏选中态。
    pub(crate) fn reveal_in_tree(&mut self, file: &Path, cx: &mut Context<Self>) {
        let Some(root) = self.sidebar.root.clone() else {
            return;
        };
        if !file.starts_with(&root) {
            return;
        }
        self.sidebar.selected_path = Some(file.to_path_buf());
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
            if !self.sidebar.folders.contains_key(&dir) {
                self.expand_tree_folder(dir, root.clone(), cx);
            }
        }
    }

    pub(crate) fn set_sidebar_view_mode(&mut self, mode: SidebarViewMode, cx: &mut Context<Self>) {
        if self.settings.sidebar.view_mode == mode {
            return;
        }
        self.settings.sidebar.view_mode = mode;
        self.show_outline = false;
        self.sidebar.search_open = false;
        self.sidebar.inline_edit = None;
        self.sidebar.clear_hover();
        self.sidebar.active_anim.reset();
        self.persist_settings(cx);
        self.refresh_sidebar(cx);
    }

    pub(crate) fn toggle_sidebar_view_mode(&mut self, cx: &mut Context<Self>) {
        let next = match self.settings.sidebar.view_mode {
            SidebarViewMode::Tree => SidebarViewMode::Library,
            SidebarViewMode::Library => SidebarViewMode::Tree,
        };
        self.set_sidebar_view_mode(next, cx);
    }

    fn set_sort(&mut self, by: SortBy, cx: &mut Context<Self>) {
        if self.settings.sidebar.sort_by == by {
            self.settings.sidebar.sort_order = match self.settings.sidebar.sort_order {
                SortOrder::Asc => SortOrder::Desc,
                SortOrder::Desc => SortOrder::Asc,
            };
        } else {
            self.settings.sidebar.sort_by = by;
            self.settings.sidebar.sort_order = match by {
                SortBy::Modified | SortBy::Created => SortOrder::Desc,
                SortBy::Natural | SortBy::Name => SortOrder::Asc,
            };
        }
        self.persist_settings(cx);
        self.refresh_sidebar(cx);
    }

    fn toggle_group_by_folder(&mut self, cx: &mut Context<Self>) {
        self.settings.sidebar.group_by_folder = !self.settings.sidebar.group_by_folder;
        self.persist_settings(cx);
        self.refresh_sidebar(cx);
    }

    fn toggle_pin_folder(&mut self, folder: &Path, cx: &mut Context<Self>) {
        let pinned = &mut self.settings.sidebar.pinned_folders;
        if let Some(pos) = pinned.iter().position(|p| p == folder) {
            pinned.remove(pos);
        } else {
            pinned.push(folder.to_path_buf());
        }
        self.persist_settings(cx);
        cx.notify();
    }

    fn remove_folder_from_list(&mut self, folder: &Path, cx: &mut Context<Self>) {
        self.settings.sidebar.pinned_folders.retain(|p| p != folder);
        self.settings.sidebar.recent_folders.retain(|p| p != folder);
        self.persist_settings(cx);
        cx.notify();
    }

    pub(crate) fn open_sidebar_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_settings {
            return;
        }
        if !self.show_sidebar {
            self.sidebar_gen += 1;
            self.show_sidebar = true;
        }
        self.show_outline = false;
        self.sidebar.search_open = true;
        self.sidebar.footer_menu_open = false;
        self.sidebar.context_menu = None;
        self.sidebar.clear_hover();
        let field = self.sidebar.search_field.clone();
        field.update(cx, |f, cx| f.select_all(cx));
        field.read(cx).focus().focus(window);
        self.schedule_cross_search(cx);
        cx.notify();
    }

    pub(crate) fn close_sidebar_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sidebar.search_open {
            return;
        }
        self.sidebar.search_cancel.store(true, AtomicOrdering::Relaxed);
        self.sidebar.search_task = None;
        self.sidebar.search_open = false;
        self.sidebar.search_searching = false;
        self.editor.focus.focus(window);
        cx.notify();
    }

    fn schedule_cross_search(&mut self, cx: &mut Context<Self>) {
        if !self.sidebar.search_open {
            return;
        }
        self.sidebar.search_cancel.store(true, AtomicOrdering::Relaxed);
        self.sidebar.search_gen += 1;
        let generation = self.sidebar.search_gen;
        let query = self.sidebar.search_field.read(cx).text();
        if query.is_empty() {
            self.sidebar.search_results.clear();
            self.sidebar.search_error = None;
            self.sidebar.search_searching = false;
            self.sidebar.search_task = None;
            cx.notify();
            return;
        }
        let Some(root) = self.sidebar.root.clone() else {
            self.sidebar.search_results.clear();
            self.sidebar.search_error = Some("请先打开一个文件夹".into());
            self.sidebar.search_searching = false;
            cx.notify();
            return;
        };

        let cancel = Arc::new(AtomicBool::new(false));
        self.sidebar.search_cancel = cancel.clone();
        self.sidebar.search_searching = true;
        self.sidebar.search_error = None;
        let options = self.sidebar.search_options;
        let filter = FileFilter::compile_tree(&self.settings.sidebar).unwrap_or_else(|_| {
            let mut fallback = self.settings.sidebar.clone();
            fallback.tree_filter_mode = pumice_storage::TreeFilterMode::Supported;
            FileFilter::compile_tree(&fallback).unwrap()
        });

        self.sidebar.search_task = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(180))
                .await;
            if cancel.load(AtomicOrdering::Relaxed) {
                return;
            }
            let bg_cancel = cancel.clone();
            let result = cx
                .background_executor()
                .spawn(async move { search_folder(&root, &query, &options, &filter, &bg_cancel) })
                .await;
            if cancel.load(AtomicOrdering::Relaxed) {
                return;
            }
            _ = weak.update(cx, |this, cx| {
                if this.sidebar.search_gen != generation {
                    return;
                }
                this.sidebar.search_searching = false;
                match result {
                    Ok(groups) => {
                        this.sidebar.search_results = groups;
                        this.sidebar.search_error = None;
                    }
                    Err(err) => {
                        this.sidebar.search_results.clear();
                        this.sidebar.search_error = Some(format!("{err:#}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn start_inline_create(
        &mut self,
        dir: PathBuf,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.sidebar.root.clone() else {
            self.choose_folder_dialog(cx);
            return;
        };
        if self.settings.sidebar.view_mode == SidebarViewMode::Library {
            self.set_sidebar_view_mode(SidebarViewMode::Tree, cx);
        }
        self.show_outline = false;
        self.sidebar.search_open = false;
        self.sidebar.context_menu = None;
        self.sidebar.footer_menu_open = false;
        self.sidebar.overlay_hover.clear(true, Instant::now());
        if dir != root {
            self.expand_tree_folder(dir.clone(), root, cx);
        }
        let theme = self.theme;
        let placeholder = if is_dir { "新建文件夹名称…" } else { "新建文件名（默认 .md）…" };
        let field = cx.new(|cx| Field::new("", theme, cx).placeholder(placeholder).compact());
        let focus = field.read(cx).focus().clone();
        self.sidebar.inline_sub = Some(cx.on_blur(&focus, window, |this, _, cx| {
            if this.sidebar.inline_edit.is_some() {
                this.cancel_inline_edit(cx);
            }
        }));
        self.sidebar.inline_edit = Some(InlineEdit::Create {
            dir,
            is_dir,
            field,
        });
        focus.focus(window);
        cx.notify();
    }

    fn start_inline_rename(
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
        let theme = self.theme;
        let field = cx.new(|cx| Field::new(&name, theme, cx).compact());
        let focus = field.read(cx).focus().clone();
        field.update(cx, |f, cx| {
            f.select_range(0..stem.len(), cx);
        });
        self.sidebar.inline_sub = Some(cx.on_blur(&focus, window, |this, _, cx| {
            if this.sidebar.inline_edit.is_some() {
                this.cancel_inline_edit(cx);
            }
        }));
        self.sidebar.inline_edit = Some(InlineEdit::Rename {
            path,
            is_dir,
            field,
        });
        self.sidebar.context_menu = None;
        self.sidebar.overlay_hover.clear(true, Instant::now());
        focus.focus(window);
        cx.notify();
    }

    pub(crate) fn cancel_inline_edit(&mut self, cx: &mut Context<Self>) {
        self.sidebar.inline_edit = None;
        self.sidebar.inline_sub = None;
        cx.notify();
    }

    fn commit_inline_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.sidebar.inline_edit.take() else {
            return;
        };
        self.sidebar.inline_sub = None;
        let text = edit.field().read(cx).text();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            self.editor.focus.focus(window);
            cx.notify();
            return;
        }
        match edit {
            InlineEdit::Create { dir, is_dir, .. } => {
                let res = if is_dir {
                    create_folder(&dir, trimmed)
                } else {
                    create_file(&dir, trimmed)
                };
                match res {
                    Ok(created) => {
                        self.refresh_sidebar(cx);
                        if !is_dir {
                            self.visit(Destination::Open(created), window, cx);
                        } else {
                            self.sidebar.selected_path = Some(created);
                            self.sidebar.focus.focus(window);
                        }
                    }
                    Err(err) => self.note(format!("{err:#}"), cx),
                }
            }
            InlineEdit::Rename { path, is_dir, .. } => match rename_entry(&path, trimmed) {
                Ok(new_path) => {
                    self.update_open_path_after_move(&path, &new_path, is_dir, window);
                    if self.sidebar.selected_path.as_ref() == Some(&path) {
                        self.sidebar.selected_path = Some(new_path);
                    }
                    self.refresh_sidebar(cx);
                    self.sidebar.focus.focus(window);
                }
                Err(err) => self.note(format!("{err:#}"), cx),
            },
        }
        cx.notify();
    }

    fn update_open_path_after_move(
        &mut self,
        old_path: &Path,
        new_path: &Path,
        is_dir: bool,
        window: &mut Window,
    ) {
        let Some(current) = self.path.clone() else {
            return;
        };
        if current == old_path {
            self.path = Some(new_path.to_path_buf());
            self.update_title(window);
        } else if is_dir && let Ok(rel) = current.strip_prefix(old_path) {
            self.path = Some(new_path.join(rel));
            self.update_title(window);
        }
    }

    fn duplicate_sidebar_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        match duplicate_file(&path) {
            Ok(copy) => {
                self.refresh_sidebar(cx);
                self.visit(Destination::Open(copy), window, cx);
            }
            Err(err) => self.note(format!("{err:#}"), cx),
        }
    }

    fn confirm_trash_entry(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal {
            return;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("此项目")
            .to_owned();
        self.modal = true;
        self.sidebar.context_menu = None;
        self.sidebar.overlay_hover.clear(true, Instant::now());
        let reply = window.prompt(
            PromptLevel::Warning,
            &format!("将“{name}”移至回收站？"),
            Some("您可以从系统回收站恢复该文件或文件夹。"),
            &["移至回收站", "取消"],
            cx,
        );
        cx.spawn_in(window, async move |weak, cx| {
            let answer = reply.await.ok();
            _ = weak.update_in(cx, |this, window, cx| {
                this.modal = false;
                if answer == Some(0) {
                    match trash_entry(&path) {
                        Ok(()) => {
                            let affected = this.path.as_ref().is_some_and(|open| {
                                open == &path || open.starts_with(&path)
                            });
                            if affected {
                                this.load(None, false, None, "", false, 0, window, cx);
                            }
                            if this.sidebar.selected_path.as_ref().is_some_and(|sel| {
                                sel == &path || sel.starts_with(&path)
                            }) {
                                this.sidebar.selected_path = None;
                            }
                            this.refresh_sidebar(cx);
                            this.show_toast("已移至回收站", cx);
                        }
                        Err(err) => this.note(format!("{err:#}"), cx),
                    }
                }
            });
        })
        .detach();
    }

    fn handle_drop(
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
            self.note("不能将文件夹移动到自身或其子目录中", cx);
            return;
        }
        let dest = target_dir.join(&drag.name);
        if !dest.exists() {
            self.execute_move(drag.path.clone(), target_dir, drag.is_dir, MoveConflict::Abort, window, cx);
            return;
        }
        if self.modal {
            return;
        }
        self.modal = true;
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
            _ = weak.update_in(cx, |this, window, cx| {
                this.modal = false;
                let conflict = match answer {
                    Some(0) => MoveConflict::KeepBoth,
                    Some(1) => MoveConflict::Replace,
                    _ => return,
                };
                this.execute_move(from, target_dir, is_dir, conflict, window, cx);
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match move_entry(&from, &target_dir, conflict) {
            Ok(Some(dest)) => {
                self.update_open_path_after_move(&from, &dest, is_dir, window);
                if self.sidebar.selected_path.as_ref() == Some(&from) {
                    self.sidebar.selected_path = Some(dest);
                }
                self.refresh_sidebar(cx);
            }
            Ok(None) => {}
            Err(err) => self.note(format!("{err:#}"), cx),
        }
    }

    fn open_entry(&mut self, entry: &FileEntry, window: &mut Window, cx: &mut Context<Self>) {
        if entry.is_dir {
            self.toggle_tree_folder(entry.path.clone(), cx);
        } else if entry.editable {
            self.visit(Destination::Open(entry.path.clone()), window, cx);
        } else if let Err(err) = open_with_default_app(&entry.path) {
            self.note(format!("{err:#}"), cx);
        }
    }

    fn open_path_smart(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if path.is_dir() {
            self.toggle_tree_folder(path, cx);
        } else if pumice_storage::is_editable_text(&path) {
            self.visit(Destination::Open(path), window, cx);
        } else if let Err(err) = open_with_default_app(&path) {
            self.note(format!("{err:#}"), cx);
        }
    }

    fn handle_sidebar_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sidebar.inline_edit.is_some() || self.sidebar.search_open || self.show_outline {
            return;
        }
        let key = event.keystroke.key.as_str();
        let mode = self.settings.sidebar.view_mode;
        match key {
            "up" | "down" => {
                let paths = self.sidebar.visible_nav_paths(mode);
                let delta = if key == "up" { -1 } else { 1 };
                if let Some(next) =
                    step_selection(&paths, self.sidebar.selected_path.as_deref(), delta)
                {
                    self.sidebar.selected_path = Some(next);
                    cx.notify();
                }
                cx.stop_propagation();
            }
            "right" if mode == SidebarViewMode::Tree => {
                if let Some(sel) = self.sidebar.selected_path.clone() {
                    let items = self.sidebar.visible_tree_items();
                    if let Some(pos) = items.iter().position(|it| it.entry.path == sel) {
                        let item = &items[pos];
                        if item.entry.is_dir {
                            if !item.expanded {
                                if let Some(root) = self.sidebar.root.clone() {
                                    self.expand_tree_folder(sel, root, cx);
                                }
                            } else if let Some(child) = items.get(pos + 1)
                                && child.depth > item.depth
                            {
                                self.sidebar.selected_path = Some(child.entry.path.clone());
                                cx.notify();
                            }
                        }
                    }
                }
                cx.stop_propagation();
            }
            "left" if mode == SidebarViewMode::Tree => {
                if let Some(sel) = self.sidebar.selected_path.clone() {
                    let items = self.sidebar.visible_tree_items();
                    if let Some(item) = items.iter().find(|it| it.entry.path == sel) {
                        if item.entry.is_dir && item.expanded {
                            self.toggle_tree_folder(sel, cx);
                        } else if item.depth > 0 {
                            self.sidebar.selected_path = Some(item.parent.clone());
                            cx.notify();
                        }
                    }
                }
                cx.stop_propagation();
            }
            "enter" => {
                if let Some(sel) = self.sidebar.selected_path.clone() {
                    self.open_path_smart(sel, window, cx);
                }
                cx.stop_propagation();
            }
            "f2" => {
                if let Some(sel) = self.sidebar.selected_path.clone() {
                    self.start_inline_rename(sel, window, cx);
                }
                cx.stop_propagation();
            }
            "delete" => {
                if let Some(sel) = self.sidebar.selected_path.clone() {
                    self.confirm_trash_entry(sel, window, cx);
                }
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    pub(crate) fn handle_sidebar_resize_move(
        &mut self,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((start_x, start_w)) = self.sidebar.resizing else {
            return false;
        };
        let delta = f32::from(event.position.x - start_x);
        let next = (start_w + delta).clamp(metrics::SIDEBAR_MIN_W, metrics::SIDEBAR_MAX_W);
        if (next - self.sidebar.width).abs() > 0.25 {
            self.sidebar.width = next;
            cx.notify();
        }
        true
    }

    pub(crate) fn handle_sidebar_resize_up(&mut self, cx: &mut Context<Self>) -> bool {
        if self.sidebar.resizing.take().is_none() {
            return false;
        }
        self.settings.sidebar.width = self.sidebar.width;
        self.persist_settings(cx);
        cx.notify();
        true
    }

    // ---------- 渲染入口 ----------

    pub(crate) fn render_sidebar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.theme;
        let show = self.show_sidebar;
        let generation = self.sidebar_gen;
        let width_val = self.sidebar.width;
        self.sidebar.sync_footer_anim();
        let now = Instant::now();
        if self
            .sidebar
            .advance_animations(self.path.as_deref(), now)
        {
            window.request_animation_frame();
        }

        let body = if !show {
            div().into_any_element()
        } else if self.sidebar.search_open {
            self.render_search_panel(cx)
        } else if self.show_outline {
            outline::view(self, window, cx)
        } else {
            self.render_files_panel(cx)
        };

        let show_footer = show && !self.show_outline && !self.sidebar.search_open;
        let footer_visible = self.sidebar.footer_visible();
        let footer_gen = self.sidebar.footer_anim_gen;

        let inner = div()
            .id("sidebar-inner")
            .relative()
            .w(px(width_val))
            .h_full()
            .flex()
            .flex_col()
            .when(!self.sidebar.search_open, |el| {
                el.child(self.render_top_bar(cx))
            })
            .child(
                div()
                    .id("sidebar-scroll")
                    .track_focus(&self.sidebar.focus)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(8.))
                    .pb(px(if show_footer {
                        metrics::SIDEBAR_FOOTER_H + 8.
                    } else {
                        16.
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            if !this.show_outline && !this.sidebar.search_open {
                                this.open_context_menu(event.position, ContextTarget::Empty, cx);
                            }
                        }),
                    )
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        this.handle_sidebar_key_down(event, window, cx);
                    }))
                    .child(body),
            )
            .when(show_footer, |el| {
                let footer = self.render_footer(cx);
                let footer_anim = if footer_visible {
                    anim::eased(anim::HOVER)
                } else {
                    anim::footer_hide()
                };
                el.child(footer.with_animation(
                    ("sidebar-footer", footer_gen),
                    footer_anim,
                    move |el, delta| {
                        let t = if footer_visible { delta } else { 1. - delta };
                        el.bottom(px(-metrics::SIDEBAR_FOOTER_H * (1. - t)))
                            .opacity(t)
                    },
                ))
            })
            .with_animation(
                ("sidebar-inner", generation),
                anim::eased(anim::SIDEBAR),
                move |el, delta| {
                    let alpha = if generation == 0 {
                        1.
                    } else if show {
                        delta
                    } else {
                        1.
                    };
                    let shift = if generation == 0 || !show {
                        0.
                    } else {
                        -10. * (1. - delta)
                    };
                    el.opacity(alpha).ml(px(shift))
                },
            );

        let content = if show {
            inner.into_any_element()
        } else {
            div().into_any_element()
        };

        let is_resizing = self.sidebar.resizing.is_some();
        let resize_lit = is_resizing || self.sidebar.resize_hovered;

        div()
            .id("sidebar")
            .relative()
            .h_full()
            .flex_shrink_0()
            .overflow_hidden()
            .bg(theme.panel_bg)
            .border_r_1()
            .border_color(if show {
                theme.border.into()
            } else {
                transparent_black()
            })
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if *hovered && this.sidebar.overlay_open() {
                    return;
                }
                if this.sidebar.hovered != *hovered {
                    this.sidebar.hovered = *hovered;
                    cx.notify();
                }
            }))
            .child(content)
            .when(show, |el| {
                el.child(
                    div()
                        .id("sidebar-resize-handle")
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .w(px(5.))
                        .cursor(CursorStyle::ResizeLeftRight)
                        .flex()
                        .justify_end()
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            if *hovered && this.sidebar.overlay_open() {
                                return;
                            }
                            if this.sidebar.resize_hovered != *hovered {
                                this.sidebar.resize_hovered = *hovered;
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                this.sidebar.resizing =
                                    Some((event.position.x, this.sidebar.width));
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                        .when(resize_lit, |el| {
                            el.child(div().w(px(2.)).h_full().bg(theme.accent))
                        }),
                )
            })
            .with_animation(
                ("sidebar", generation),
                anim::eased(anim::SIDEBAR),
                move |el, delta| {
                    let width = if generation == 0 {
                        if show { width_val } else { 0. }
                    } else if show {
                        anim::lerp(0., width_val, delta)
                    } else {
                        anim::lerp(width_val, 0., delta)
                    };
                    el.w(px(width))
                },
            )
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let files = !self.show_outline;
        let to = usize::from(!files);
        let from = self.tab_from.min(1);
        let (pad, thumb_w) = segmented_metrics(self.sidebar.width);

        let thumb = div()
            .absolute()
            .top(px(pad))
            .w(px(thumb_w))
            .h(px(26.))
            .rounded(px(6.))
            .bg(theme.seg_thumb)
            .shadow(vec![BoxShadow {
                color: if theme.dark {
                    rgba(0x00000073)
                } else {
                    rgba(0x10182821)
                }
                .into(),
                offset: point(px(0.), px(1.)),
                blur_radius: px(2.),
                spread_radius: px(0.),
            }])
            .with_animation(("thumb", to), anim::eased(anim::THUMB), move |el, delta| {
                let x = anim::lerp(
                    pad + from as f32 * thumb_w,
                    pad + to as f32 * thumb_w,
                    delta,
                );
                el.left(px(x))
            });

        let segmented = div()
            .relative()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .h(px(metrics::TABS_H))
            .p(px(pad))
            .bg(theme.seg_bg)
            .rounded(px(8.))
            .child(thumb)
            .child(self.tab_button(
                "tab-files",
                icons::FOLDER,
                "文件",
                files,
                cx,
                |this, _, cx| {
                    this.tab_from = if this.show_outline { 1 } else { 0 };
                    this.show_outline = false;
                    this.outline_state.clear_hover();
                    cx.notify();
                },
            ))
            .child(self.tab_button(
                "tab-outline",
                icons::OUTLINE,
                "大纲",
                !files,
                cx,
                |this, _, cx| {
                    this.tab_from = if this.show_outline { 1 } else { 0 };
                    this.show_outline = true;
                    this.sidebar.clear_hover();
                    cx.notify();
                },
            ));

        let search_key: SharedString = "sidebar-search-btn".into();
        let search_hover = self.sidebar.item_hover.progress(&search_key);
        let search_btn = div()
            .id("sidebar-search-btn")
            .w(px(28.))
            .h(px(28.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .text_color(theme::mix(theme.text_2, theme.text, search_hover))
            .bg(theme::fade(theme.hover, search_hover))
            .tooltip(move |_, cx| cx.new(|_| Tip::new("查找文件  Ctrl+Shift+F", theme)).into())
            .on_hover(cx.listener(sidebar_hover_handler(search_key)))
            .on_click(cx.listener(|this, _, window, cx| this.open_sidebar_search(window, cx)))
            .child(icons::inherit(icons::SEARCH, 13.5));

        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(6.))
            .mx(px(12.))
            .mt(px(10.))
            .mb(px(6.))
            .child(segmented)
            .child(search_btn)
    }

    fn render_files_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(root) = &self.sidebar.root else {
            return self.render_empty_workspace(cx);
        };

        let mut panel = div()
            .id("sidebar-drop-root")
            .flex()
            .flex_col()
            .min_h_full()
            .drag_over::<DraggedEntry>(move |style, _, _, _| {
                style.bg(theme.accent_soft).rounded(px(6.))
            })
            .on_drop({
                let root = root.clone();
                cx.listener(move |this, drag: &DraggedEntry, window, cx| {
                    this.handle_drop(drag, root.clone(), window, cx);
                })
            });

        match self.settings.sidebar.view_mode {
            SidebarViewMode::Tree => {
                if let Some(InlineEdit::Create { dir, is_dir, field }) = &self.sidebar.inline_edit
                    && dir == root
                {
                    panel = panel.child(self.render_inline_create_row(0, *is_dir, field, cx));
                }
                let items = self.sidebar.visible_tree_items();
                if items.is_empty() && self.sidebar.inline_edit.is_none() {
                    panel = panel.child(
                        div()
                            .px(px(10.))
                            .py(px(16.))
                            .text_size(px(12.5))
                            .text_color(theme.text_3)
                            .child("文件夹为空或无匹配文件"),
                    );
                } else {
                    for item in items {
                        panel = panel.child(self.render_tree_row(&item, cx));
                        if item.entry.is_dir
                            && let Some(InlineEdit::Create { dir, is_dir, field }) =
                                &self.sidebar.inline_edit
                            && dir == &item.entry.path
                        {
                            panel = panel.child(self.render_inline_create_row(
                                item.depth + 1,
                                *is_dir,
                                field,
                                cx,
                            ));
                        }
                    }
                }
            }
            SidebarViewMode::Library => {
                if self.sidebar.library_loading && self.sidebar.library.is_none() {
                    panel = panel.child(
                        div()
                            .px(px(10.))
                            .py(px(24.))
                            .text_size(px(12.5))
                            .text_color(theme.text_3)
                            .child("正在加载文件列表…"),
                    );
                } else if let Some(result) = &self.sidebar.library {
                    match result {
                        LibraryScanResult::Oversize { limit } => {
                            panel = panel.child(self.render_oversize_notice(*limit, cx));
                        }
                        LibraryScanResult::Items(items) => {
                            if items.is_empty() {
                                panel = panel.child(
                                    div()
                                        .px(px(10.))
                                        .py(px(24.))
                                        .text_size(px(12.5))
                                        .text_color(theme.text_3)
                                        .child("文件列表为空"),
                                );
                            } else {
                                let now = SystemTime::now();
                                let show_dir = self.settings.sidebar.group_by_folder
                                    || items.iter().any(|it| !it.entry.rel_dir.is_empty());
                                for (idx, item) in items.iter().enumerate() {
                                    panel = panel
                                        .child(self.render_library_card(idx, item, show_dir, now, cx));
                                }
                            }
                        }
                    }
                }
            }
        }
        panel.into_any_element()
    }

    fn render_empty_workspace(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let mut panel = div().flex().flex_col().gap(px(8.)).pt(px(4.));

        let open_key: SharedString = "empty-open-folder".into();
        let open_hover = self.sidebar.item_hover.progress(&open_key);
        let open_btn = div()
            .id("empty-open-folder")
            .mx(px(4.))
            .px(px(12.))
            .py(px(10.))
            .rounded(px(8.))
            .bg(theme::mix(
                theme.accent_soft,
                theme::fade(theme.accent, 0.18).into(),
                open_hover,
            ))
            .border_1()
            .border_color(theme::fade(theme.accent, 0.35))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(px(12.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.accent)
            .on_hover(cx.listener(sidebar_hover_handler(open_key)))
            .on_click(cx.listener(|this, _, _, cx| this.choose_folder_dialog(cx)))
            .child(icons::icon(icons::FOLDER_OPEN, 14., theme.accent))
            .child("打开文件夹…");
        panel = panel.child(open_btn);

        if !self.settings.recent.is_empty() {
            panel = panel.child(
                div()
                    .px(px(8.))
                    .pt(px(6.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text_3)
                    .child("最近打开的文件"),
            );
            for (index, path) in self.settings.recent.iter().cloned().enumerate() {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let (stem, ext) = split_name_parts(&name, false);
                let active_t = self.sidebar.active_progress(&path);
                let key: SharedString = format!("recent:{index}").into();
                let hover_t = self.sidebar.item_hover.progress(&key);
                let lit = active_t.max(hover_t);
                panel = panel.child(
                    div()
                        .rounded(px(5.))
                        .bg(theme::fade(theme.selected, active_t))
                        .child(
                            div()
                                .id(("recent-doc", index))
                                .relative()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .h(px(metrics::TREE_ROW_H))
                                .px(px(10.))
                                .rounded(px(5.))
                                .cursor_pointer()
                                .text_size(px(12.5))
                                .bg(theme::fade(theme.hover, hover_t * (1.0 - active_t)))
                                .on_hover(cx.listener(sidebar_hover_handler(key)))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.visit(Destination::Open(path.clone()), window, cx);
                                }))
                                .child(icons::icon(
                                    icons::FILE,
                                    12.,
                                    theme::mix(theme.text_3, theme.accent, active_t),
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .flex()
                                        .items_baseline()
                                        .truncate()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_color(theme::mix(
                                                    theme.text_2,
                                                    theme.text,
                                                    lit,
                                                ))
                                                .child(stem),
                                        )
                                        .when(!ext.is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_size(px(11.5))
                                                    .text_color(theme::fade(theme.text_3, 0.72))
                                                    .child(ext),
                                            )
                                        }),
                                ),
                        ),
                );
            }
        } else {
            panel = panel.child(
                div()
                    .px(px(10.))
                    .py(px(10.))
                    .text_size(px(12.))
                    .text_color(theme.text_3)
                    .child("打开文件夹浏览与搜索本地笔记"),
            );
        }

        panel.into_any_element()
    }

    fn render_inline_create_row(
        &self,
        depth: usize,
        is_dir: bool,
        field: &Entity<Field>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let indent = 8. + depth as f32 * 14.;
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(metrics::TREE_ROW_H))
            .pl(px(indent + 16.))
            .pr(px(6.))
            .child(icons::icon(
                if is_dir { icons::FOLDER } else { icons::FILE },
                12.,
                theme.accent,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        match event.keystroke.key.as_str() {
                            "enter" => {
                                this.commit_inline_edit(window, cx);
                                cx.stop_propagation();
                            }
                            "escape" => {
                                this.cancel_inline_edit(cx);
                                cx.stop_propagation();
                            }
                            _ => {}
                        }
                    }))
                    .child(field.clone()),
            )
            .into_any_element()
    }

    fn render_tree_row(&self, item: &VisibleTreeItem, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let entry = &item.entry;
        let path = entry.path.clone();
        let active = !entry.is_dir && self.path.as_ref() == Some(&path);
        let active_t = if entry.is_dir {
            0.0
        } else {
            self.sidebar.active_progress(&path)
        };
        let kb_selected = self.sidebar.selected_path.as_ref() == Some(&path);
        let indent = 8. + item.depth as f32 * 14.;
        let key: SharedString = format!("tree:{}", path.display()).into();
        let hover_t = self.sidebar.item_hover.progress(&key);
        let lit = active_t.max(hover_t);

        let is_renaming = matches!(
            &self.sidebar.inline_edit,
            Some(InlineEdit::Rename { path: p, .. }) if p == &path
        );

        let chevron = if entry.is_dir {
            div()
                .w(px(12.))
                .h(px(12.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(icons::icon(
                    if item.expanded {
                        icons::CHEVRON_DOWN
                    } else {
                        icons::CHEVRON_RIGHT
                    },
                    8.,
                    theme::mix(theme.text_3, theme.text_2, hover_t),
                ))
                .into_any_element()
        } else {
            div().w(px(12.)).h(px(12.)).flex_shrink_0().into_any_element()
        };

        let icon_color = if entry.is_dir {
            theme::mix(theme.text_3, theme.text_2, hover_t)
        } else {
            theme::mix(
                theme::mix(theme.text_3, theme.text_2, hover_t * 0.5),
                theme.accent,
                active_t,
            )
        };
        let icon = icons::icon(
            if entry.is_dir {
                if item.expanded {
                    icons::FOLDER_OPEN
                } else {
                    icons::FOLDER
                }
            } else {
                icons::FILE
            },
            12.5,
            icon_color,
        );

        let name_cell = if let Some(InlineEdit::Rename { path: p, field, .. }) =
            &self.sidebar.inline_edit
            && p == &path
        {
            div()
                .flex_1()
                .min_w(px(0.))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    match event.keystroke.key.as_str() {
                        "enter" => {
                            this.commit_inline_edit(window, cx);
                            cx.stop_propagation();
                        }
                        "escape" => {
                            this.cancel_inline_edit(cx);
                            cx.stop_propagation();
                        }
                        _ => {}
                    }
                }))
                .child(field.clone())
                .into_any_element()
        } else {
            let text_color = theme::mix(theme.text_2, theme.text, lit);
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .items_baseline()
                .overflow_hidden()
                .child(
                    div()
                        .truncate()
                        .text_color(text_color)
                        .when(active_t > 0.5, |el| el.font_weight(FontWeight(550.)))
                        .child(entry.stem.clone()),
                )
                .when(!entry.ext.is_empty(), |el| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.5))
                            .text_color(theme::fade(theme.text_3, 0.72))
                            .child(entry.ext.clone()),
                    )
                })
                .into_any_element()
        };

        let drag_payload = DraggedEntry {
            path: path.clone(),
            name: entry.name.clone(),
            is_dir: entry.is_dir,
        };
        let target_ctx = if entry.is_dir {
            ContextTarget::Folder(path.clone())
        } else {
            ContextTarget::File(path.clone())
        };
        let click_entry = entry.clone();
        let row_path = path.clone();

        let mut row = div()
            .id(key.clone())
            .relative()
            .flex()
            .items_center()
            .gap(px(5.))
            .h(px(metrics::TREE_ROW_H))
            .pl(px(indent))
            .pr(px(8.))
            .rounded(px(5.))
            .cursor_pointer()
            .text_size(px(12.5))
            .when(!entry.is_dir && !entry.editable, |el| el.opacity(0.65))
            // 悬停底色在激活时让位给下层选中色，避免两层叠色偏暗。
            .bg(theme::fade(theme.hover, hover_t * (1.0 - active_t)))
            .when(kb_selected && !active, |el| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(theme.accent),
                )
            })
            .when(active_t > SETTLED_EPSILON, |el| {
                el.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(4.))
                        .bottom(px(4.))
                        .w(px(3.))
                        .rounded_r(px(2.))
                        .bg(theme::fade(theme.accent, active_t)),
                )
            })
            .on_hover(cx.listener(sidebar_hover_handler(key)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.sidebar.selected_path = Some(row_path.clone());
                    this.open_context_menu(event.position, target_ctx.clone(), cx);
                }),
            )
            .when(!is_renaming, |el| {
                el.on_click(cx.listener(move |this, _, window, cx| {
                    this.sidebar.selected_path = Some(click_entry.path.clone());
                    this.sidebar.focus.focus(window);
                    this.open_entry(&click_entry, window, cx);
                }))
                .on_drag(drag_payload, move |drag, _, _, cx| {
                    cx.new(|_| DragBadge {
                        label: drag.name.clone().into(),
                        theme,
                    })
                })
            })
            .child(chevron)
            .child(icon)
            .child(name_cell);

        if entry.is_dir {
            let drop_dir = path;
            row = row
                .drag_over::<DraggedEntry>(move |style, _, _, _| {
                    style
                        .bg(theme.accent_soft)
                        .border_1()
                        .border_color(theme.accent)
                })
                .on_drop(cx.listener(move |this, drag: &DraggedEntry, window, cx| {
                    cx.stop_propagation();
                    this.handle_drop(drag, drop_dir.clone(), window, cx);
                }));
        }

        div()
            .rounded(px(5.))
            .bg(theme::fade(theme.selected, active_t))
            .child(row)
            .into_any_element()
    }

    fn render_library_card(
        &self,
        _index: usize,
        item: &pumice_storage::LibraryItem,
        show_dir: bool,
        now: SystemTime,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let entry = &item.entry;
        let path = entry.path.clone();
        let active = self.path.as_ref() == Some(&path);
        let active_t = self.sidebar.active_progress(&path);
        let kb_selected = self.sidebar.selected_path.as_ref() == Some(&path);
        let key: SharedString = format!("lib:{}", path.display()).into();
        let hover_t = self.sidebar.item_hover.progress(&key);
        let lit = active_t.max(hover_t);

        let time_label = entry
            .modified
            .map(|t| pumice_storage::format_relative_time(t, now))
            .unwrap_or_default();
        let folder_label = if entry.rel_dir.is_empty() {
            self.sidebar
                .root
                .as_ref()
                .and_then(|r| r.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            entry.rel_dir.clone()
        };

        let is_renaming = matches!(
            &self.sidebar.inline_edit,
            Some(InlineEdit::Rename { path: p, .. }) if p == &path
        );

        let title_row = if let Some(InlineEdit::Rename { path: p, field, .. }) =
            &self.sidebar.inline_edit
            && p == &path
        {
            div()
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    match event.keystroke.key.as_str() {
                        "enter" => {
                            this.commit_inline_edit(window, cx);
                            cx.stop_propagation();
                        }
                        "escape" => {
                            this.cancel_inline_edit(cx);
                            cx.stop_propagation();
                        }
                        _ => {}
                    }
                }))
                .child(field.clone())
                .into_any_element()
        } else {
            div()
                .flex()
                .items_baseline()
                .overflow_hidden()
                .child(
                    div()
                        .truncate()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child(entry.stem.clone()),
                )
                .when(!entry.ext.is_empty(), |el| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(12.))
                            .text_color(theme::fade(theme.text_3, 0.72))
                            .child(entry.ext.clone()),
                    )
                })
                .into_any_element()
        };

        let click_entry = entry.clone();
        let ctx_path = path.clone();

        let card = div()
            .id(key.clone())
            .relative()
            .flex()
            .flex_col()
            .gap(px(3.))
            .p(px(metrics::LIBRARY_CARD_PAD))
            .rounded(px(6.))
            .border_b_1()
            .border_color(theme.border)
            .cursor_pointer()
            .when(!entry.editable, |el| el.opacity(0.65))
            // 悬停底色在激活时让位给下层选中色，避免两层叠色偏暗。
            .bg(theme::fade(theme.hover, hover_t * (1.0 - active_t)))
            .when(kb_selected && !active, |el| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(theme.accent),
                )
            })
            .when(active_t > SETTLED_EPSILON, |el| {
                el.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(6.))
                        .bottom(px(6.))
                        .w(px(3.))
                        .rounded_r(px(2.))
                        .bg(theme::fade(theme.accent, active_t)),
                )
            })
            .on_hover(cx.listener(sidebar_hover_handler(key)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.sidebar.selected_path = Some(ctx_path.clone());
                    this.open_context_menu(
                        event.position,
                        ContextTarget::File(ctx_path.clone()),
                        cx,
                    );
                }),
            )
            .when(!is_renaming, |el| {
                el.on_click(cx.listener(move |this, _, window, cx| {
                    this.sidebar.selected_path = Some(click_entry.path.clone());
                    this.sidebar.focus.focus(window);
                    this.open_entry(&click_entry, window, cx);
                }))
            })
            .when(show_dir || !time_label.is_empty(), |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_size(px(11.))
                        .text_color(theme::mix(theme.text_3, theme.text_2, lit * 0.45))
                        .child(div().flex_1().min_w(px(0.)).truncate().child(folder_label))
                        .child(div().flex_shrink_0().child(time_label)),
                )
            })
            .child(title_row)
            .when(!item.summary.is_empty(), |el| {
                el.child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(theme::mix(theme.text_2, theme.text, lit * 0.35))
                        .line_clamp(2)
                        .child(item.summary.clone()),
                )
            });

        div()
            .rounded(px(6.))
            .bg(theme::fade(theme.selected, active_t))
            .child(card)
            .into_any_element()
    }

    fn render_oversize_notice(&self, limit: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        div()
            .m(px(8.))
            .p(px(14.))
            .rounded(px(8.))
            .bg(theme.window_bg)
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .text_size(px(12.5))
                    .line_height(px(19.))
                    .text_color(theme.text_2)
                    .child(format!(
                        "当前文件夹内文件超过 {limit} 个，请切换至文件树视图以获得更佳的使用体验。"
                    )),
            )
            .child(
                div()
                    .id("switch-to-tree-btn")
                    .px(px(12.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(theme.accent)
                    .text_color(rgb(0xffffff))
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_sidebar_view_mode(SidebarViewMode::Tree, cx);
                    }))
                    .child("切换到文件树视图"),
            )
            .into_any_element()
    }

    // ---------- 悬停底栏 ----------

    fn render_footer(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = self.theme;
        let has_root = self.sidebar.root.is_some();
        let root_name = self
            .sidebar
            .root
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "打开文件夹…".into());
        let is_library = self.settings.sidebar.view_mode == SidebarViewMode::Library;

        let plus_btn = has_root.then(|| {
            let key: SharedString = "footer-plus".into();
            let hover_t = self.sidebar.item_hover.progress(&key);
            div()
                .id("footer-plus")
                .w(px(26.))
                .h(px(26.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .cursor_pointer()
                .text_color(theme::mix(theme.text_2, theme.text, hover_t))
                .bg(theme::fade(theme.hover, hover_t))
                .tooltip(move |_, cx| cx.new(|_| Tip::new("新建文件", theme)).into())
                .on_hover(cx.listener(sidebar_hover_handler(key)))
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(root) = this.sidebar.root.clone() {
                        this.start_inline_create(root, false, window, cx);
                    }
                }))
                .child(icons::inherit(icons::PLUS, 13.5))
        });

        let center_key: SharedString = "footer-menu-trigger".into();
        let center_t = if self.sidebar.footer_menu_open {
            1.0
        } else {
            self.sidebar.item_hover.progress(&center_key)
        };
        let center_btn = div()
            .id("footer-menu-trigger")
            .flex_1()
            .min_w(px(0.))
            .h(px(26.))
            .px(px(6.))
            .rounded(px(5.))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(4.))
            .text_size(px(12.))
            .text_color(theme::mix(theme.text_2, theme.text, center_t))
            .bg(theme::fade(theme.hover, center_t))
            .on_hover(cx.listener(sidebar_hover_handler(center_key)))
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.set_footer_menu_open(!this.sidebar.footer_menu_open, cx);
            }))
            .child(div().truncate().child(root_name))
            .child(icons::inherit(icons::MORE_VERTICAL, 12.));

        let view_key: SharedString = "footer-view-toggle".into();
        let view_t = self.sidebar.item_hover.progress(&view_key);
        let view_tip = if is_library {
            "切换到文件树视图"
        } else {
            "切换到文件库视图"
        };
        let view_btn = div()
            .id("footer-view-toggle")
            .w(px(26.))
            .h(px(26.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .cursor_pointer()
            .text_color(theme::mix(theme.text_2, theme.text, view_t))
            .bg(theme::fade(theme.hover, view_t))
            .tooltip(move |_, cx| cx.new(|_| Tip::new(view_tip, theme)).into())
            .on_hover(cx.listener(sidebar_hover_handler(view_key)))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar_view_mode(cx)))
            .child(icons::inherit(
                if is_library {
                    icons::FILE_TREE
                } else {
                    icons::FILE_LIST
                },
                13.5,
            ));

        div()
            .id("sidebar-footer")
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .h(px(metrics::SIDEBAR_FOOTER_H))
            .px(px(6.))
            .bg(theme.panel_bg)
            .border_t_1()
            .border_color(theme.border)
            .shadow(vec![BoxShadow {
                color: rgba(0x00000014).into(),
                offset: point(px(0.), px(-2.)),
                blur_radius: px(8.),
                spread_radius: px(-2.),
            }])
            .flex()
            .items_center()
            .gap(px(4.))
            .children(plus_btn)
            .child(center_btn)
            .child(view_btn)
    }

    // ---------- 跨文件搜索面板 ----------

    fn render_search_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let opts = self.sidebar.search_options;

        let back_key: SharedString = "search-back".into();
        let back_t = self.sidebar.item_hover.progress(&back_key);
        let back_btn = div()
            .id("search-back")
            .w(px(24.))
            .h(px(24.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .cursor_pointer()
            .text_color(theme::mix(theme.text_2, theme.text, back_t))
            .bg(theme::fade(theme.hover, back_t))
            .tooltip(move |_, cx| cx.new(|_| Tip::new("返回文件列表  Esc", theme)).into())
            .on_hover(cx.listener(sidebar_hover_handler(back_key)))
            .on_click(cx.listener(|this, _, window, cx| this.close_sidebar_search(window, cx)))
            .child(icons::inherit(icons::BACK, 13.));

        let toggle_btn = |id: &'static str,
                          icon: &'static str,
                          active: bool,
                          tip: &'static str,
                          cb: fn(&mut Workspace, &mut Context<Workspace>)| {
            let key: SharedString = format!("search-opt:{id}").into();
            let hover_t = self.sidebar.item_hover.progress(&key);
            div()
                .id(id)
                .w(px(22.))
                .h(px(22.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .cursor_pointer()
                .text_color(if active {
                    theme.accent
                } else {
                    theme::mix(theme.text_3, theme.text, hover_t)
                })
                .when(active, |el| el.bg(theme.accent_soft))
                .when(!active, |el| el.bg(theme::fade(theme.hover, hover_t)))
                .tooltip(move |_, cx| cx.new(|_| Tip::new(tip, theme)).into())
                .on_hover(cx.listener(sidebar_hover_handler(key)))
                .on_click(cx.listener(move |this, _, _, cx| cb(this, cx)))
                .child(icons::inherit(icon, 12.5))
        };

        let header = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .pt(px(10.))
            .pb(px(6.))
            .px(px(2.))
            .child(back_btn)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            this.close_sidebar_search(window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(self.sidebar.search_field.clone()),
            )
            .child(toggle_btn(
                "opt-case",
                icons::CASE_SENSITIVE,
                opts.case_sensitive,
                "区分大小写",
                |this, cx| {
                    this.sidebar.search_options.case_sensitive =
                        !this.sidebar.search_options.case_sensitive;
                    this.schedule_cross_search(cx);
                },
            ))
            .child(toggle_btn(
                "opt-word",
                icons::WHOLE_WORD,
                opts.whole_word,
                "全字匹配",
                |this, cx| {
                    this.sidebar.search_options.whole_word =
                        !this.sidebar.search_options.whole_word;
                    this.schedule_cross_search(cx);
                },
            ))
            .child(toggle_btn(
                "opt-regex",
                icons::REGEX,
                opts.use_regex,
                "正则表达式",
                |this, cx| {
                    this.sidebar.search_options.use_regex = !this.sidebar.search_options.use_regex;
                    this.schedule_cross_search(cx);
                },
            ));

        let mut body = div().flex().flex_col().gap(px(4.)).child(header);

        if let Some(err) = &self.sidebar.search_error {
            body = body.child(
                div()
                    .px(px(8.))
                    .py(px(6.))
                    .text_size(px(11.5))
                    .text_color(theme.danger)
                    .child(err.clone()),
            );
            return body.into_any_element();
        }

        let query = self.sidebar.search_field.read(cx).text();
        if self.sidebar.search_searching && self.sidebar.search_results.is_empty() {
            body = body.child(
                div()
                    .px(px(8.))
                    .py(px(12.))
                    .text_size(px(12.))
                    .text_color(theme.text_3)
                    .child("正在搜索…"),
            );
            return body.into_any_element();
        }

        if query.is_empty() {
            body = body.child(
                div()
                    .px(px(8.))
                    .py(px(12.))
                    .text_size(px(12.))
                    .text_color(theme.text_3)
                    .child("输入关键词在当前文件夹内全文检索"),
            );
            return body.into_any_element();
        }

        let groups = &self.sidebar.search_results;
        if groups.is_empty() {
            body = body.child(
                div()
                    .px(px(8.))
                    .py(px(12.))
                    .text_size(px(12.))
                    .text_color(theme.text_3)
                    .child("没有找到匹配结果"),
            );
            return body.into_any_element();
        }

        let total_hits: usize = groups.iter().map(|g| g.hits.len()).sum();
        body = body.child(
            div()
                .flex()
                .items_center()
                .px(px(6.))
                .py(px(2.))
                .text_size(px(11.))
                .text_color(theme.text_3)
                .child(
                    div()
                        .flex_1()
                        .child(format!("{} 个文件 · {} 处匹配", groups.len(), total_hits)),
                )
                .child(
                    div()
                        .id("search-expand-all")
                        .px(px(4.))
                        .cursor_pointer()
                        .hover(move |el| el.text_color(theme.text))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sidebar.search_collapsed.clear();
                            cx.notify();
                        }))
                        .child("展开"),
                )
                .child(
                    div()
                        .id("search-collapse-all")
                        .px(px(4.))
                        .cursor_pointer()
                        .hover(move |el| el.text_color(theme.text))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sidebar.search_collapsed = this
                                .sidebar
                                .search_results
                                .iter()
                                .map(|g| g.path.clone())
                                .collect();
                            cx.notify();
                        }))
                        .child("折叠"),
                ),
        );

        for (g_idx, group) in groups.iter().enumerate() {
            let collapsed = self.sidebar.search_collapsed.contains(&group.path);
            let group_path = group.path.clone();
            let head_key: SharedString = format!("search-group:{g_idx}").into();
            let head_t = self.sidebar.item_hover.progress(&head_key);

            let group_header = div()
                .id(head_key.clone())
                .flex()
                .items_center()
                .gap(px(5.))
                .h(px(24.))
                .px(px(6.))
                .rounded(px(5.))
                .cursor_pointer()
                .bg(theme::fade(theme.hover, head_t))
                .on_hover(cx.listener(sidebar_hover_handler(head_key)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.sidebar.search_collapsed.remove(&group_path) {
                        this.sidebar.search_collapsed.insert(group_path.clone());
                    }
                    cx.notify();
                }))
                .child(icons::icon(
                    if collapsed {
                        icons::CHEVRON_RIGHT
                    } else {
                        icons::CHEVRON_DOWN
                    },
                    8.,
                    theme.text_3,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .items_baseline()
                        .truncate()
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .child(group.stem.clone()),
                        )
                        .when(!group.ext.is_empty(), |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.5))
                                    .text_color(theme::fade(theme.text_3, 0.72))
                                    .child(group.ext.clone()),
                            )
                        }),
                )
                .child(
                    div()
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(px(8.))
                        .bg(theme.seg_bg)
                        .text_size(px(10.5))
                        .text_color(theme.text_2)
                        .child(group.hits.len().to_string()),
                );

            body = body.child(group_header);

            if !collapsed {
                for (h_idx, hit) in group.hits.iter().enumerate() {
                    let hit_key: SharedString = format!("search-hit:{g_idx}:{h_idx}").into();
                    let hit_t = self.sidebar.item_hover.progress(&hit_key);
                    let target_path = group.path.clone();
                    let byte_offset = hit.byte_offset;
                    let styled = styled_search_line(&hit.line_text, &hit.highlight, theme);

                    body = body.child(
                        div()
                            .id(hit_key.clone())
                            .flex()
                            .items_baseline()
                            .gap(px(6.))
                            .pl(px(18.))
                            .pr(px(6.))
                            .py(px(3.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .bg(theme::fade(theme.hover, hit_t))
                            .on_hover(cx.listener(sidebar_hover_handler(hit_key)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this.path.as_ref() == Some(&target_path) {
                                    this.jump(byte_offset, window, cx);
                                } else {
                                    this.visit(
                                        Destination::OpenAt(target_path.clone(), byte_offset),
                                        window,
                                        cx,
                                    );
                                }
                            }))
                            .child(
                                div()
                                    .w(px(26.))
                                    .flex_shrink_0()
                                    .text_size(px(10.5))
                                    .font_family(theme.mono())
                                    .text_color(theme.text_3)
                                    .child(hit.line_number.to_string()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .text_size(px(12.))
                                    .text_color(theme.text_2)
                                    .child(styled),
                            ),
                    );
                }
            }
        }

        body.into_any_element()
    }

    // ---------- 顶层浮层：底栏上拉菜单 & 右键上下文菜单 ----------

    pub(crate) fn render_sidebar_overlays(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.sidebar.footer_menu_open {
            return Some(self.render_footer_menu(cx));
        }
        if let Some(menu) = &self.sidebar.context_menu {
            return Some(self.render_context_menu(menu, window, cx));
        }
        None
    }

    fn render_footer_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let has_root = self.sidebar.root.is_some();
        let sort_by = self.settings.sidebar.sort_by;
        let sort_order = self.settings.sidebar.sort_order;
        let group = self.settings.sidebar.group_by_folder;
        let menu_w = (self.sidebar.width - 16.).clamp(230., 300.);

        let action_row = |id: &'static str,
                          icon: &'static str,
                          label: &'static str,
                          enabled: bool,
                          cb: fn(&mut Workspace, &mut Window, &mut Context<Workspace>)| {
            let key: SharedString = format!("fmenu:{id}").into();
            let hover_t = self.sidebar.overlay_hover.progress(&key);
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(8.))
                .h(px(28.))
                .px(px(8.))
                .rounded(px(5.))
                .text_size(px(12.5))
                .text_color(if !enabled {
                    theme.text_3
                } else {
                    theme::mix(theme.text_2, theme.text, hover_t)
                })
                .when(!enabled, |el| el.opacity(0.5))
                .when(enabled, |el| {
                    el.cursor_pointer()
                        .bg(theme::fade(theme.hover, hover_t))
                        .on_hover(cx.listener(overlay_hover_handler(key)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.set_footer_menu_open(false, cx);
                            cb(this, window, cx);
                        }))
                })
                .child(icons::inherit(icon, 13.))
                .child(label)
        };

        let order_suffix = match sort_order {
            SortOrder::Asc => "（升序）",
            SortOrder::Desc => "（降序）",
        };
        let sort_btn = |id: &'static str, icon: &'static str, by: SortBy, base_tip: &'static str| {
            let active = sort_by == by;
            let key: SharedString = format!("fsort:{id}").into();
            let hover_t = self.sidebar.overlay_hover.progress(&key);
            let tip: SharedString = if active {
                format!("{base_tip}{order_suffix}").into()
            } else {
                base_tip.into()
            };
            div()
                .id(id)
                .w(px(26.))
                .h(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .cursor_pointer()
                .text_color(if active {
                    theme.accent
                } else {
                    theme::mix(theme.text_2, theme.text, hover_t)
                })
                .when(active, |el| el.bg(theme.accent_soft))
                .when(!active, |el| el.bg(theme::fade(theme.hover, hover_t)))
                .tooltip(move |_, cx| cx.new(|_| Tip::new(tip.clone(), theme)).into())
                .on_hover(cx.listener(overlay_hover_handler(key)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.set_sort(by, cx);
                }))
                .child(icons::inherit(icon, 13.))
        };

        let group_key: SharedString = "fsort:group".into();
        let group_t = self.sidebar.overlay_hover.progress(&group_key);
        let group_btn = div()
            .id("fsort-group")
            .w(px(26.))
            .h(px(26.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .cursor_pointer()
            .text_color(if group {
                theme.accent
            } else {
                theme::mix(theme.text_2, theme.text, group_t)
            })
            .when(group, |el| el.bg(theme.accent_soft))
            .when(!group, |el| el.bg(theme::fade(theme.hover, group_t)))
            .tooltip(move |_, cx| cx.new(|_| Tip::new("按文件夹分组", theme)).into())
            .on_hover(cx.listener(overlay_hover_handler(group_key)))
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_group_by_folder(cx);
            }))
            .child(icons::inherit(icons::FOLDER_GROUP, 13.));

        // 组装位置列表：当前目录 + 固定目录 + 最近目录（去重）
        let mut locations: Vec<(PathBuf, bool, bool)> = Vec::new();
        if let Some(root) = &self.sidebar.root {
            let is_pinned = self.settings.sidebar.pinned_folders.contains(root);
            locations.push((root.clone(), true, is_pinned));
        }
        for pinned in &self.settings.sidebar.pinned_folders {
            if !locations.iter().any(|(p, _, _)| p == pinned) {
                locations.push((pinned.clone(), false, true));
            }
        }
        for recent in &self.settings.sidebar.recent_folders {
            if !locations.iter().any(|(p, _, _)| p == recent) {
                locations.push((recent.clone(), false, false));
            }
        }

        let has_locations = !locations.is_empty();
        let mut loc_list = div()
            .id("footer-loc-list")
            .flex()
            .flex_col()
            .gap(px(1.))
            .max_h(px(180.))
            .overflow_y_scroll();
        for (idx, (folder, is_current, is_pinned)) in locations.into_iter().enumerate() {
            let name = folder
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| folder.display().to_string());
            let row_key: SharedString = format!("floc:{idx}").into();
            let pin_key: SharedString = format!("floc-pin:{idx}").into();
            let del_key: SharedString = format!("floc-del:{idx}").into();
            let row_t = self
                .sidebar
                .overlay_hover
                .progress(&row_key)
                .max(self.sidebar.overlay_hover.progress(&pin_key))
                .max(self.sidebar.overlay_hover.progress(&del_key));
            let pin_t = self.sidebar.overlay_hover.progress(&pin_key);
            let del_t = self.sidebar.overlay_hover.progress(&del_key);
            let show_actions = self.sidebar.overlay_hover.is_hovered(&row_key)
                || self.sidebar.overlay_hover.is_hovered(&pin_key)
                || self.sidebar.overlay_hover.is_hovered(&del_key)
                || is_pinned;

            let folder_click = folder.clone();
            let folder_pin = folder.clone();
            let folder_del = folder.clone();
            let path_tip: SharedString = folder.display().to_string().into();

            loc_list = loc_list.child(
                div()
                    .id(row_key.clone())
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(is_current, |el| el.bg(theme.selected))
                    .when(!is_current, |el| el.bg(theme::fade(theme.hover, row_t)))
                    .tooltip(move |_, cx| cx.new(|_| Tip::new(path_tip.clone(), theme)).into())
                    .on_hover(cx.listener(overlay_hover_handler(row_key)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.mount_folder(folder_click.clone(), true, cx);
                    }))
                    .child(icons::icon(
                        icons::FOLDER,
                        12.5,
                        if is_current {
                            theme.accent
                        } else {
                            theme.text_3
                        },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(if is_current {
                                theme.text
                            } else {
                                theme::mix(theme.text_2, theme.text, row_t)
                            })
                            .when(is_current, |el| el.font_weight(FontWeight::SEMIBOLD))
                            .child(name),
                    )
                    .when(show_actions, |el| {
                        el.child(
                            div()
                                .id(pin_key.clone())
                                .w(px(20.))
                                .h(px(20.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.))
                                .text_color(if is_pinned {
                                    theme.accent
                                } else {
                                    theme::mix(theme.text_3, theme.text, pin_t)
                                })
                                .bg(theme::fade(theme.hover, pin_t))
                                .tooltip(move |_, cx| {
                                    cx.new(|_| {
                                        Tip::new(
                                            if is_pinned { "取消固定" } else { "固定" },
                                            theme,
                                        )
                                    })
                                    .into()
                                })
                                .on_hover(cx.listener(overlay_hover_handler(pin_key)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_pin_folder(&folder_pin, cx);
                                }))
                                .child(icons::inherit(icons::PIN, 11.)),
                        )
                        .when(!is_current, |el| {
                            el.child(
                                div()
                                    .id(del_key.clone())
                                    .w(px(20.))
                                    .h(px(20.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.))
                                    .text_color(theme::mix(theme.text_3, theme.danger, del_t))
                                    .bg(theme::fade(theme.hover, del_t))
                                    .tooltip(move |_, cx| {
                                        cx.new(|_| Tip::new("从列表中移除", theme)).into()
                                    })
                                    .on_hover(cx.listener(overlay_hover_handler(del_key)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.remove_folder_from_list(&folder_del, cx);
                                    }))
                                    .child(icons::inherit(icons::CLOSE, 10.)),
                            )
                        })
                    }),
            );
        }

        let card = div()
            .id("footer-pullup-menu")
            .absolute()
            .left(px(8.))
            .bottom(px(metrics::STATUSBAR_H + metrics::SIDEBAR_FOOTER_H + 6.))
            .w(px(menu_w))
            .p(px(6.))
            .rounded(px(8.))
            .bg(theme.window_bg)
            .border_1()
            .border_color(theme.border)
            .shadow(vec![BoxShadow {
                color: theme.shadow.into(),
                offset: point(px(0.), px(10.)),
                blur_radius: px(28.),
                spread_radius: px(-8.),
            }])
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .occlude()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .px(px(8.))
                    .pt(px(2.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text_3)
                    .child("操作"),
            )
            .child(action_row("new-file", icons::PLUS, "新建文件", has_root, |this, window, cx| {
                if let Some(root) = this.sidebar.root.clone() {
                    this.start_inline_create(root, false, window, cx);
                }
            }))
            .child(action_row("search", icons::SEARCH, "查找…", has_root, |this, window, cx| {
                this.open_sidebar_search(window, cx);
            }))
            .child(action_row(
                "reveal",
                icons::FOLDER_OPEN,
                "在资源管理器中显示",
                has_root,
                |this, _, cx| {
                    if let Some(root) = &this.sidebar.root
                        && let Err(err) = reveal_in_explorer(root)
                    {
                        this.note(format!("{err:#}"), cx);
                    }
                },
            ))
            .child(action_row(
                "open-folder",
                icons::FOLDER,
                "打开文件夹…",
                true,
                |this, _, cx| this.choose_folder_dialog(cx),
            ))
            .child(action_row("refresh", icons::REFRESH, "刷新", has_root, |this, _, cx| {
                this.refresh_sidebar(cx);
            }))
            .child(div().h(px(1.)).my(px(2.)).bg(theme.border))
            .child(
                div()
                    .px(px(8.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text_3)
                    .child("排序"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .child(group_btn)
                    .child(div().w(px(1.)).h(px(16.)).mx(px(2.)).bg(theme.border))
                    .child(sort_btn("nat", icons::SORT_NATURAL, SortBy::Natural, "自然排序"))
                    .child(sort_btn("name", icons::SORT_ALPHA, SortBy::Name, "按文件名排序"))
                    .child(sort_btn("mod", icons::SORT_MODIFIED, SortBy::Modified, "按修改时间排序"))
                    .child(sort_btn("cre", icons::SORT_CREATED, SortBy::Created, "按创建时间排序")),
            )
            .when(has_locations, |el| {
                el.child(div().h(px(1.)).my(px(2.)).bg(theme.border))
                    .child(
                        div()
                            .px(px(8.))
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text_3)
                            .child("目录"),
                    )
                    .child(loc_list)
            });

        div()
            .id("footer-menu-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.set_footer_menu_open(false, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.set_footer_menu_open(false, cx);
                }),
            )
            .child(card)
            .into_any_element()
    }

    fn render_context_menu(
        &self,
        menu: &ContextMenuState,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let is_library = self.settings.sidebar.view_mode == SidebarViewMode::Library;
        let switch_label = if is_library {
            "切换到文件树视图"
        } else {
            "切换到文件库视图"
        };

        let mut items: Vec<AnyElement> = Vec::new();
        let make_item = |id: &'static str,
                         label: &'static str,
                         shortcut: &'static str,
                         danger: bool,
                         cx: &mut Context<Self>,
                         cb: Box<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>| {
            let key: SharedString = format!("ctx:{id}").into();
            let hover_t = self.sidebar.overlay_hover.progress(&key);
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(12.))
                .h(px(28.))
                .px(px(10.))
                .rounded(px(5.))
                .cursor_pointer()
                .text_size(px(12.5))
                .text_color(if danger {
                    theme.danger
                } else {
                    theme::mix(theme.text_2, theme.text, hover_t)
                })
                .bg(theme::fade(theme.hover, hover_t))
                .on_hover(cx.listener(overlay_hover_handler(key)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.close_context_menu(cx);
                    cb(this, window, cx);
                }))
                .child(div().flex_1().child(label))
                .when(!shortcut.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(11.))
                            .font_family(theme.mono())
                            .text_color(theme.text_3)
                            .child(shortcut),
                    )
                })
                .into_any_element()
        };
        let sep = || div().h(px(1.)).my(px(3.)).bg(theme.border).into_any_element();

        match &menu.target {
            ContextTarget::File(path) => {
                let p1 = path.clone();
                items.push(make_item("open", "打开", "", false, cx, Box::new(move |this, window, cx| {
                    this.open_path_smart(p1.clone(), window, cx);
                })));
                let parent = path
                    .parent()
                    .map(Path::to_path_buf)
                    .or_else(|| self.sidebar.root.clone());
                if let Some(dir) = parent {
                    let dir1 = dir.clone();
                    items.push(make_item("new-file", "新建文件", "", false, cx, Box::new(move |this, window, cx| {
                        this.start_inline_create(dir1.clone(), false, window, cx);
                    })));
                    items.push(make_item("new-dir", "新建文件夹", "", false, cx, Box::new(move |this, window, cx| {
                        this.start_inline_create(dir.clone(), true, window, cx);
                    })));
                }
                items.push(sep());
                items.push(make_item("search", "查找…", "Ctrl+Shift+F", false, cx, Box::new(|this, window, cx| {
                    this.open_sidebar_search(window, cx);
                })));
                items.push(make_item("switch", switch_label, "", false, cx, Box::new(|this, _, cx| {
                    this.toggle_sidebar_view_mode(cx);
                })));
                items.push(sep());
                let p_ren = path.clone();
                items.push(make_item("rename", "重命名", "F2", false, cx, Box::new(move |this, window, cx| {
                    this.start_inline_rename(p_ren.clone(), window, cx);
                })));
                let p_dup = path.clone();
                items.push(make_item("dup", "创建副本", "", false, cx, Box::new(move |this, window, cx| {
                    this.duplicate_sidebar_file(p_dup.clone(), window, cx);
                })));
                let p_del = path.clone();
                items.push(make_item("del", "删除", "Del", true, cx, Box::new(move |this, window, cx| {
                    this.confirm_trash_entry(p_del.clone(), window, cx);
                })));
                items.push(sep());
                let p_cp = path.clone();
                items.push(make_item("copy-path", "复制文件路径", "", false, cx, Box::new(move |this, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(p_cp.display().to_string()));
                    this.show_toast("已复制文件路径", cx);
                })));
                let p_rev = path.clone();
                items.push(make_item("reveal", "在资源管理器中显示", "", false, cx, Box::new(move |this, _, cx| {
                    if let Err(err) = reveal_in_explorer(&p_rev) {
                        this.note(format!("{err:#}"), cx);
                    }
                })));
            }
            ContextTarget::Folder(path) => {
                let d1 = path.clone();
                items.push(make_item("new-file", "新建文件", "", false, cx, Box::new(move |this, window, cx| {
                    this.start_inline_create(d1.clone(), false, window, cx);
                })));
                let d2 = path.clone();
                items.push(make_item("new-dir", "新建文件夹", "", false, cx, Box::new(move |this, window, cx| {
                    this.start_inline_create(d2.clone(), true, window, cx);
                })));
                items.push(sep());
                items.push(make_item("search", "查找…", "Ctrl+Shift+F", false, cx, Box::new(|this, window, cx| {
                    this.open_sidebar_search(window, cx);
                })));
                items.push(make_item("switch", switch_label, "", false, cx, Box::new(|this, _, cx| {
                    this.toggle_sidebar_view_mode(cx);
                })));
                items.push(sep());
                let d_ren = path.clone();
                items.push(make_item("rename", "重命名", "F2", false, cx, Box::new(move |this, window, cx| {
                    this.start_inline_rename(d_ren.clone(), window, cx);
                })));
                let d_del = path.clone();
                items.push(make_item("del", "删除", "Del", true, cx, Box::new(move |this, window, cx| {
                    this.confirm_trash_entry(d_del.clone(), window, cx);
                })));
                items.push(sep());
                let d_cp = path.clone();
                items.push(make_item("copy-path", "复制文件夹路径", "", false, cx, Box::new(move |this, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(d_cp.display().to_string()));
                    this.show_toast("已复制路径", cx);
                })));
                let d_rev = path.clone();
                items.push(make_item("reveal", "在资源管理器中显示", "", false, cx, Box::new(move |this, _, cx| {
                    if let Err(err) = reveal_in_explorer(&d_rev) {
                        this.note(format!("{err:#}"), cx);
                    }
                })));
            }
            ContextTarget::Empty => {
                if let Some(root) = self.sidebar.root.clone() {
                    let r1 = root.clone();
                    items.push(make_item("new-file", "新建文件", "", false, cx, Box::new(move |this, window, cx| {
                        this.start_inline_create(r1.clone(), false, window, cx);
                    })));
                    items.push(make_item("new-dir", "新建文件夹", "", false, cx, Box::new(move |this, window, cx| {
                        this.start_inline_create(root.clone(), true, window, cx);
                    })));
                    items.push(sep());
                    items.push(make_item("search", "查找…", "Ctrl+Shift+F", false, cx, Box::new(|this, window, cx| {
                        this.open_sidebar_search(window, cx);
                    })));
                    items.push(make_item("switch", switch_label, "", false, cx, Box::new(|this, _, cx| {
                        this.toggle_sidebar_view_mode(cx);
                    })));
                    items.push(sep());
                }
                items.push(make_item("open-folder", "打开文件夹…", "", false, cx, Box::new(|this, _, cx| {
                    this.choose_folder_dialog(cx);
                })));
                if self.sidebar.root.is_some() {
                    items.push(make_item("refresh", "刷新", "", false, cx, Box::new(|this, _, cx| {
                        this.refresh_sidebar(cx);
                    })));
                }
            }
        }

        let menu_w = 216.0_f32;
        let est_h = (items.len() as f32 * 26.0 + 16.0).min(380.0);
        let vp = window.viewport_size();
        let x = f32::from(menu.position.x)
            .min((f32::from(vp.width) - menu_w - 8.).max(8.));
        let y = f32::from(menu.position.y)
            .min((f32::from(vp.height) - est_h - 8.).max(8.));

        let panel = div()
            .id("sidebar-context-menu")
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(menu_w))
            .p(px(5.))
            .rounded(px(8.))
            .bg(theme.window_bg)
            .border_1()
            .border_color(theme.border)
            .shadow(vec![BoxShadow {
                color: theme.shadow.into(),
                offset: point(px(0.), px(10.)),
                blur_radius: px(28.),
                spread_radius: px(-8.),
            }])
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .occlude()
            .flex()
            .flex_col()
            .children(items);

        div()
            .id("context-menu-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_context_menu(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.close_context_menu(cx);
                }),
            )
            .child(panel)
            .into_any_element()
    }
}

fn styled_search_line(line: &str, highlight: &std::ops::Range<usize>, theme: Theme) -> StyledText {
    let mut runs = Vec::new();
    let start = highlight.start.min(line.len());
    let end = highlight.end.min(line.len()).max(start);
    let base_font = font(theme.font());

    if start > 0 {
        runs.push(TextRun {
            len: start,
            font: base_font.clone(),
            color: theme.text_2.into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    if end > start {
        runs.push(TextRun {
            len: end - start,
            font: base_font.clone(),
            color: theme.text.into(),
            background_color: Some(theme.find.into()),
            underline: None,
            strikethrough: None,
        });
    }
    if end < line.len() {
        runs.push(TextRun {
            len: line.len() - end,
            font: base_font,
            color: theme.text_2.into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    StyledText::new(line.to_owned()).with_runs(runs)
}

#[cfg(test)]
mod tests {
    use std::{
        path::{Path, PathBuf},
        time::{Duration, Instant},
    };

    use gpui::SharedString;

    use super::{ActiveAnimator, HoverAnimator, metrics, segmented_metrics, step_selection};

    #[test]
    fn segmented_metrics_scales_across_sidebar_widths() {
        let (pad_min, thumb_min) = segmented_metrics(metrics::SIDEBAR_MIN_W);
        let (pad_def, thumb_def) = segmented_metrics(metrics::SIDEBAR_DEFAULT_W);
        let (pad_max, thumb_max) = segmented_metrics(metrics::SIDEBAR_MAX_W);
        assert_eq!(pad_min, 3.0);
        assert_eq!(pad_def, 3.0);
        assert_eq!(pad_max, 3.0);
        assert!(thumb_min < thumb_def && thumb_def < thumb_max);
        assert_eq!(thumb_def, (268.0 - 64.0) * 0.5);
    }

    #[test]
    fn step_selection_clamps_and_starts_at_first() {
        let paths = vec![
            PathBuf::from("a.md"),
            PathBuf::from("b.md"),
            PathBuf::from("c.md"),
        ];
        assert_eq!(step_selection(&[], None, 1), None);
        assert_eq!(step_selection(&paths, None, 1), Some(PathBuf::from("a.md")));
        assert_eq!(
            step_selection(&paths, Some(Path::new("a.md")), -1),
            Some(PathBuf::from("a.md"))
        );
        assert_eq!(
            step_selection(&paths, Some(Path::new("a.md")), 1),
            Some(PathBuf::from("b.md"))
        );
        assert_eq!(
            step_selection(&paths, Some(Path::new("c.md")), 1),
            Some(PathBuf::from("c.md"))
        );
    }

    #[test]
    fn hover_animator_ignores_stale_leave_and_interpolates_smoothly() {
        let mut anim = HoverAnimator::default();
        let t0 = Instant::now();
        let k1: SharedString = "tree:a.md".into();
        let k2: SharedString = "tree:b.md".into();

        assert!(anim.set_hover(k1.clone(), true, t0));
        assert!(anim.advance(t0 + Duration::from_millis(80)));
        let mid = anim.progress(&k1);
        assert!(mid > 0.0 && mid < 1.0);

        // 新项先触发 enter，旧项滞后触发 leave 时不能误清新项。
        assert!(anim.set_hover(k2.clone(), true, t0 + Duration::from_millis(80)));
        assert!(!anim.set_hover(k1.clone(), false, t0 + Duration::from_millis(85)));
        assert!(anim.is_hovered(&k2));

        assert!(!anim.advance(t0 + Duration::from_millis(400)));
        assert!((anim.progress(&k2) - 1.0).abs() < 1e-4);
        assert_eq!(anim.progress(&k1), 0.0);

        // 浮层弹出时立即清理背景悬停态。
        assert!(anim.clear(true, t0 + Duration::from_millis(410)));
        assert!(!anim.is_hovered(&k2));
        assert_eq!(anim.progress(&k2), 0.0);
    }

    #[test]
    fn active_animator_settles_initial_and_tweens_switch() {
        let mut anim = ActiveAnimator::default();
        let t0 = Instant::now();
        let a = PathBuf::from("a.md");
        let b = PathBuf::from("b.md");

        // 首次激活静默落位，不回放动画。
        anim.sync(Some(&a), t0);
        assert!(!anim.advance(t0));
        assert_eq!(anim.progress(&a), 1.0);

        // 切换文档时平滑过渡。
        anim.sync(Some(&b), t0 + Duration::from_millis(10));
        assert!(anim.advance(t0 + Duration::from_millis(70)));
        assert!(anim.progress(&a) > 0.0 && anim.progress(&a) < 1.0);
        assert!(anim.progress(&b) > 0.0 && anim.progress(&b) < 1.0);

        assert!(!anim.advance(t0 + Duration::from_millis(400)));
        assert_eq!(anim.progress(&a), 0.0);
        assert_eq!(anim.progress(&b), 1.0);
    }
}
