//! 侧栏状态模型、拖拽载荷、可见树快照与动画状态管理。

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

use gpui::{prelude::*, *};
use pumice_storage::{
    FileEntry, FileSearchGroup, FolderWatcher, LibraryScanResult, SearchOptions, SidebarSettings,
    SidebarViewMode,
};

use crate::ui::{
    Field, SmoothScrollHandle,
    anim::{self, ActiveAnimator, HoverAnimator},
    icons,
    theme::{ActiveTheme, metrics},
};

/// 顶栏右侧独立搜索按钮宽度与左侧分段控件间距。
pub const SIDEBAR_SEARCH_BTN_W: f32 = 30.0;
pub const SIDEBAR_TOP_BAR_GAP: f32 = 6.0;

/// 顶部「文件 / 大纲」分段控件的滑块几何参数（左右外边距各 12px，右侧预留搜索按钮与间距，轨道内边距各 3px）。
pub fn segmented_metrics(sidebar_width: f32) -> (f32, f32) {
    let w = sidebar_width.clamp(metrics::SIDEBAR_MIN_W, metrics::SIDEBAR_MAX_W);
    let seg_w = (w - 24. - SIDEBAR_SEARCH_BTN_W - SIDEBAR_TOP_BAR_GAP).max(80.);
    let track_w = (seg_w - 6.).max(74.);
    let thumb_w = track_w * 0.5;
    (3.0, thumb_w)
}

#[derive(Clone, Debug)]
pub struct DraggedEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub editable: bool,
}

pub(super) struct DragBadge {
    pub(super) label: SharedString,
    pub(super) is_dir: bool,
}

impl Render for DragBadge {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .h(px(30.))
            .px(px(11.))
            .rounded_full()
            .bg(theme.surfaces.tab_active_bg)
            .border_1()
            .border_color(theme.accent.primary)
            .flex()
            .items_center()
            .gap(px(6.))
            .whitespace_nowrap()
            .text_size(px(metrics::SIDEBAR_FONT_BASE))
            .text_color(theme.text.primary)
            .shadow(theme.shadow_card())
            .opacity(0.95)
            .child(icons::icon(
                if self.is_dir {
                    icons::FOLDER
                } else {
                    icons::FILE
                },
                metrics::SIDEBAR_ICON_MD,
                theme.accent.primary,
            ))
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
    pub fn field(&self) -> &Entity<Field> {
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

/// 侧栏底栏显现/收起动画状态机（仅在可见页发生显隐切换时触发过渡）。
#[derive(Clone, Debug, Default)]
pub struct FooterAnimState {
    pub gen_id: usize,
    last_visible: bool,
    hide_until: Option<Instant>,
}

impl FooterAnimState {
    pub fn sync(&mut self, visible: bool, can_show: bool, now: Instant) {
        if !can_show {
            self.last_visible = visible;
            self.hide_until = None;
            return;
        }
        if visible != self.last_visible {
            self.last_visible = visible;
            self.gen_id += 1;
            self.hide_until = if visible {
                None
            } else {
                Some(now + anim::FOOTER_HIDE)
            };
        }
    }

    pub fn advance(&mut self, now: Instant) -> bool {
        let Some(until) = self.hide_until else {
            return false;
        };
        if now < until {
            true
        } else {
            self.hide_until = None;
            false
        }
    }

    pub fn is_hiding(&self, now: Instant) -> bool {
        self.hide_until.is_some_and(|until| now < until)
    }

    pub fn reset(&mut self, visible: bool) {
        self.last_visible = visible;
        self.hide_until = None;
    }
}

pub struct SidebarState {
    pub width: f32,
    pub root: Option<PathBuf>,
    pub folders: BTreeMap<PathBuf, Option<Vec<FileEntry>>>,
    pub(super) tree_cache: RefCell<Option<Rc<[VisibleTreeItem]>>>,
    pub library: Option<LibraryScanResult>,
    pub(super) library_heights: Rc<RefCell<Vec<f32>>>,
    pub(super) library_heights_width: Cell<f32>,
    pub library_loading: bool,
    pub hovered: bool,
    pub footer_hovered: bool,
    pub footer_menu_open: bool,
    pub context_menu: Option<ContextMenuState>,
    pub inline_edit: Option<InlineEdit>,
    pub search_open: bool,
    pub search_expand: anim::Tween,
    pub search_field: Entity<Field>,
    pub search_submitted_query: Option<String>,
    pub search_options: SearchOptions,
    pub search_results: Vec<FileSearchGroup>,
    pub search_error: Option<String>,
    pub search_searching: bool,
    pub search_collapsed: BTreeSet<PathBuf>,
    pub(super) search_cancel: Arc<AtomicBool>,
    pub(super) search_task: Option<Task<()>>,
    pub(super) search_gen: u64,
    pub selected_path: Option<PathBuf>,
    pub resizing: Option<(Pixels, f32)>,
    pub resize_hovered: bool,
    pub focus: FocusHandle,
    pub scroll: SmoothScrollHandle,
    pub footer_menu_scroll: SmoothScrollHandle,
    pub footer_anim: FooterAnimState,
    pub sidebar_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub footer_trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub item_hover: HoverAnimator,
    pub overlay_hover: HoverAnimator,
    pub(super) active_anim: ActiveAnimator,
    pub(super) watcher: Option<FolderWatcher>,
    pub(super) watcher_task: Option<Task<()>>,
    pub(super) refresh_gen: u64,
    pub(super) inline_sub: Option<Subscription>,
}

impl SidebarState {
    pub fn new(settings: &SidebarSettings, cx: &mut Context<super::SidebarView>) -> Self {
        let search_field = cx.new(|cx| {
            Field::new("", cx)
                .placeholder("搜索文件内容…")
                .plain()
                .with_font_size(px(metrics::SIDEBAR_FONT_BASE))
                .with_height(px(metrics::FIELD_H - 3.))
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
            tree_cache: RefCell::new(None),
            library: None,
            library_heights: Rc::new(RefCell::new(Vec::new())),
            library_heights_width: Cell::new(0.0),
            library_loading: false,
            hovered: false,
            footer_hovered: false,
            footer_menu_open: false,
            context_menu: None,
            inline_edit: None,
            search_open: false,
            search_expand: anim::Tween::settled(0.0, anim::OVERLAY),
            search_field,
            search_submitted_query: None,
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
            scroll: SmoothScrollHandle::new(),
            footer_menu_scroll: SmoothScrollHandle::new(),
            footer_anim: FooterAnimState::default(),
            sidebar_bounds: Rc::new(Cell::new(Bounds::default())),
            footer_trigger_bounds: Rc::new(Cell::new(Bounds::default())),
            item_hover: HoverAnimator::default(),
            overlay_hover: HoverAnimator::default(),
            active_anim: ActiveAnimator::default(),
            watcher: None,
            watcher_task: None,
            refresh_gen: 0,
            inline_sub: None,
        }
    }

    pub fn overlay_open(&self) -> bool {
        self.context_menu.is_some() || self.footer_menu_open
    }

    pub fn footer_visible(&self) -> bool {
        self.hovered
            || self.footer_hovered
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
        let footer_hiding = self.footer_anim.advance(now);
        let search_expanding = self.search_expand.advance(now);
        hover_running || overlay_running || active_running || footer_hiding || search_expanding
    }

    pub fn active_progress(&self, path: &Path) -> f32 {
        self.active_anim.progress(path)
    }

    pub(super) fn sync_footer_anim(&mut self, can_show_footer: bool, now: Instant) {
        let visible = self.footer_visible();
        self.footer_anim.sync(visible, can_show_footer, now);
    }

    pub(super) fn footer_hide_animating(&self, now: Instant) -> bool {
        self.footer_anim.is_hiding(now)
    }

    pub(super) fn reset_footer_hidden(&mut self) {
        let visible = self.footer_visible();
        self.footer_anim.reset(visible);
    }

    /// 目录展开状态或根目录变更后失效可见树展平缓存。
    pub fn invalidate_tree_cache(&self) {
        *self.tree_cache.borrow_mut() = None;
    }

    /// 文件库扫描结果变更后清空卡片高度缓存。
    pub fn reset_library_heights(&self) {
        self.library_heights.borrow_mut().clear();
    }

    /// 返回缓存的扁平可见树快照，避免滚动每帧重复遍历目录树并克隆 `FileEntry`。
    pub fn cached_tree_items(&self) -> Rc<[VisibleTreeItem]> {
        if let Some(cached) = self.tree_cache.borrow().as_ref() {
            return cached.clone();
        }
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            self.collect_tree_items(root, 0, &mut out);
        }
        let arc: Rc<[VisibleTreeItem]> = Rc::from(out);
        *self.tree_cache.borrow_mut() = Some(arc.clone());
        arc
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
                .cached_tree_items()
                .iter()
                .map(|item| item.entry.path.clone())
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

#[cfg(test)]
mod tests {
    use std::{
        path::{Path, PathBuf},
        time::{Duration, Instant},
    };

    use super::{
        FooterAnimState, SIDEBAR_SEARCH_BTN_W, SIDEBAR_TOP_BAR_GAP, anim, metrics,
        segmented_metrics, step_selection,
    };

    #[test]
    fn footer_stays_hidden_without_hide_animation_on_initial_and_reopen() {
        let mut anim_state = FooterAnimState::default();
        let t0 = Instant::now();
        // 初始有目录且未悬停：不触发收起动画
        anim_state.sync(false, true, t0);
        assert!(!anim_state.is_hiding(t0));
        assert_eq!(anim_state.gen_id, 0);

        // 悬停进入后再离开：触发一次收起动画并在 FOOTER_HIDE 后自动结束
        let t1 = t0 + Duration::from_millis(50);
        anim_state.sync(true, true, t1);
        assert!(!anim_state.is_hiding(t1));
        assert_eq!(anim_state.gen_id, 1);

        let t2 = t1 + Duration::from_millis(200);
        anim_state.sync(false, true, t2);
        assert!(anim_state.is_hiding(t2));
        assert_eq!(anim_state.gen_id, 2);
        assert!(anim_state.advance(t2 + Duration::from_millis(100)));
        assert!(!anim_state.advance(t2 + anim::FOOTER_HIDE));
        assert!(!anim_state.is_hiding(t2 + anim::FOOTER_HIDE));

        // 折叠再重新展开侧边栏（reset 后 visible 仍为 false）：不触发收起动画
        let t3 = t2 + anim::FOOTER_HIDE + Duration::from_millis(50);
        anim_state.sync(true, true, t3);
        anim_state.reset(false);
        anim_state.sync(false, false, t3);
        anim_state.sync(false, true, t3);
        assert!(!anim_state.is_hiding(t3));

        // 选完文件夹后鼠标仍在侧边栏内（reset 后 visible 保持 true）：不触发收起且保持展开
        anim_state.sync(true, true, t3);
        anim_state.reset(true);
        anim_state.sync(true, true, t3);
        assert!(!anim_state.is_hiding(t3));
    }

    #[test]
    fn segmented_metrics_scales_across_sidebar_widths() {
        let (pad_min, thumb_min) = segmented_metrics(metrics::SIDEBAR_MIN_W);
        let (pad_def, thumb_def) = segmented_metrics(metrics::SIDEBAR_DEFAULT_W);
        let (pad_max, thumb_max) = segmented_metrics(metrics::SIDEBAR_MAX_W);
        assert_eq!(pad_min, 3.0);
        assert_eq!(pad_def, 3.0);
        assert_eq!(pad_max, 3.0);
        assert!(thumb_min < thumb_def && thumb_def < thumb_max);
        assert_eq!(
            thumb_min,
            (metrics::SIDEBAR_MIN_W - 24.0 - SIDEBAR_SEARCH_BTN_W - SIDEBAR_TOP_BAR_GAP - 6.0)
                * 0.5
        );
        assert_eq!(
            thumb_def,
            (268.0 - 24.0 - SIDEBAR_SEARCH_BTN_W - SIDEBAR_TOP_BAR_GAP - 6.0) * 0.5
        );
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
}
