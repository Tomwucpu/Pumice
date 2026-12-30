//! 侧栏独立 GPUI 实体模块：组合文件树、文件库、大纲与跨文件检索。

mod actions;
mod footer;
mod library;
mod menus;
mod search;
mod state;
mod time;
mod tree;

use std::{
    path::PathBuf,
    sync::atomic::Ordering as AtomicOrdering,
    time::Instant,
};

use gpui::{prelude::*, *};
use pumice_storage::{ShortcutCommandId, SidebarSettings, SidebarTab, SidebarViewMode};

pub use state::{DraggedEntry, SidebarState, segmented_metrics};

use self::state::{ContextTarget, SIDEBAR_SEARCH_BTN_W, SIDEBAR_TOP_BAR_GAP};
use super::outline::OutlineView;
use crate::ui::{
    AppShortcuts, IconButton, IconButtonSize, ResizeHandle, SegmentedControl, SegmentedOption,
    anim, icons,
    actions::{PageDown, PageUp},
    theme::{ActiveTheme, metrics},
};

#[derive(Clone, Debug)]
pub enum SidebarEvent {
    OpenFile(PathBuf),
    OpenFileSilent(PathBuf),
    OpenFileInOtherPane(PathBuf),
    OpenFileInNewWindow(PathBuf),
    OpenFileAt { path: PathBuf, offset: usize },
    OpenFileAtSilent { path: PathBuf, offset: usize },
    NewDocument,
    SettingsChanged(Box<SidebarSettingsChange>),
    FileRenamed { from: PathBuf, to: PathBuf, is_dir: bool },
    FileTrashed(PathBuf),
    Toast(String),
    Notice(String),
    FocusEditor,
    /// 侧栏收起时释放残留焦点（仅当焦点仍在侧栏、搜索框或刚取消的行内输入框时交还编辑区）。
    BlurToEditor(Option<FocusHandle>),
}

/// 记录一次侧栏操作的前后值，避免把窗口内未修改的旧设置一并提交。
#[derive(Clone, Debug)]
pub struct SidebarSettingsChange {
    before: SidebarSettings,
    after: SidebarSettings,
}

impl SidebarSettingsChange {
    pub fn new(before: SidebarSettings, after: SidebarSettings) -> Self {
        Self { before, after }
    }

    pub fn apply_to(&self, settings: &mut SidebarSettings) {
        let after = self.after.clone();
        macro_rules! apply_changed_fields {
            ($($field:ident),+ $(,)?) => {
                $(if self.before.$field != after.$field {
                    settings.$field = after.$field;
                })+
            };
        }
        apply_changed_fields!(
            view_mode,
            active_tab,
            visible,
            width,
            root_folder,
            pinned_folders,
            recent_folders,
            sort_by,
            sort_order,
            group_by_folder,
            show_hidden_files,
            tree_filter_mode,
            tree_filter_patterns,
            library_filter_mode,
            library_filter_patterns,
            hover_reveal,
        );
    }
}

pub struct SidebarView {
    pub state: SidebarState,
    pub settings: SidebarSettings,
    pub outline: Entity<OutlineView>,
    pub active_path: Option<PathBuf>,
    pub recent_files: Vec<PathBuf>,
    pub default_extension: String,
    pub remember_recent: bool,
    pub visible: bool,
    /// 侧边栏处于收起态（`!visible`）时是否正以左边缘悬停浮层展开。
    pub floating: bool,
    pub show_outline: bool,
    pub tab_from: usize,
    pub generation: usize,
    pub modal_busy: bool,
    width_visibility: anim::Tween,
    floating_visibility: anim::Tween,
    _child_subs: [Subscription; 2],
}

impl EventEmitter<SidebarEvent> for SidebarView {}

impl SidebarView {
    pub fn new(
        settings: &SidebarSettings,
        recent_files: &[PathBuf],
        default_extension: String,
        remember_recent: bool,
        auto_mount_root: bool,
        outline: Entity<OutlineView>,
        visible: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = SidebarState::new(settings, cx);
        let outline_sub = cx.observe(&outline, |this, _, cx| {
            if this.is_outline_visible() {
                cx.notify();
            }
        });
        let search_sub = cx.observe(&state.search_field, |_, _, cx| cx.notify());

        let show_outline = settings.active_tab == SidebarTab::Outline;
        let mut view = Self {
            state,
            settings: settings.clone(),
            outline,
            active_path: None,
            recent_files: recent_files.to_vec(),
            default_extension,
            remember_recent,
            visible,
            floating: false,
            show_outline,
            tab_from: usize::from(show_outline),
            generation: 0,
            modal_busy: false,
            width_visibility: anim::Tween::settled(if visible { 1. } else { 0. }, anim::SIDEBAR),
            floating_visibility: anim::Tween::settled(0., anim::SIDEBAR),
            _child_subs: [outline_sub, search_sub],
        };

        if auto_mount_root
            && let Some(root) = settings.root_folder.clone()
            && root.is_dir()
        {
            view.mount_folder(root, false, cx);
        }
        view
    }

    pub fn sync_settings(&mut self, settings: &SidebarSettings, cx: &mut Context<Self>) {
        let needs_refresh = self.settings.view_mode != settings.view_mode
            || self.settings.root_folder != settings.root_folder
            || self.settings.pinned_folders != settings.pinned_folders
            || self.settings.recent_folders != settings.recent_folders
            || self.settings.sort_by != settings.sort_by
            || self.settings.sort_order != settings.sort_order
            || self.settings.group_by_folder != settings.group_by_folder
            || self.settings.show_hidden_files != settings.show_hidden_files
            || self.settings.tree_filter_mode != settings.tree_filter_mode
            || self.settings.tree_filter_patterns != settings.tree_filter_patterns
            || self.settings.library_filter_mode != settings.library_filter_mode
            || self.settings.library_filter_patterns != settings.library_filter_patterns;
        self.settings = settings.clone();
        if needs_refresh {
            self.refresh(cx);
        }
        cx.notify();
    }

    /// 同步文件管理设置（默认扩展名与是否记录最近历史）。
    pub fn sync_file_settings(
        &mut self,
        default_ext: String,
        remember_recent: bool,
        cx: &mut Context<Self>,
    ) {
        self.default_extension = default_ext;
        self.remember_recent = remember_recent;
        cx.notify();
    }

    /// 同步最近打开的文件列表（供删除单条或清空历史后刷新无文件夹视图）。
    pub fn sync_recent_files(&mut self, recent_files: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.recent_files = recent_files;
        cx.notify();
    }

    /// 返回当前已挂载的侧栏根目录（供快速打开扫描使用）。
    pub fn current_root(&self) -> Option<PathBuf> {
        self.state.root.clone()
    }

    pub fn set_active_file(
        &mut self,
        path: Option<PathBuf>,
        recent_files: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.active_path = path.clone();
        self.recent_files = recent_files;
        if let Some(ref p) = path {
            self.reveal_in_tree(p, cx);
        }
        cx.notify();
    }

    pub fn is_width_animating(&self) -> bool {
        self.width_visibility.is_running()
    }

    pub fn is_floating_animating(&self) -> bool {
        self.floating_visibility.is_running()
    }

    /// 是否需要以浮层形式挂载渲染（含滑出收起过渡帧）。
    pub fn is_floating_rendered(&self) -> bool {
        !self.visible && (self.floating || self.floating_visibility.value() > 0.001)
    }

    /// 窗口每帧先采样，标题栏、侧栏和分屏共用同一个固定占位宽度。
    pub fn sample_width(&mut self, now: Instant) -> f32 {
        self.width_visibility.advance(now);
        self.state.width * self.width_visibility.value()
    }

    /// 采样浮层展开/收起进度（`0.0..=1.0`）。
    pub fn sample_floating_progress(&mut self, now: Instant) -> f32 {
        self.floating_visibility.advance(now);
        if self.visible {
            0.0
        } else {
            self.floating_visibility.value().clamp(0.0, 1.0)
        }
    }

    /// 当前侧栏是否存在会阻止浮层自动收起的交互状态。
    /// 仅保留可能伸出侧栏矩形的菜单、拖拽调宽及系统原生弹窗；搜索与行内编辑均随鼠标移出自动收起。
    pub fn has_floating_interaction_lock(&self) -> bool {
        self.state.context_menu.is_some()
            || self.state.footer_menu_open
            || self.state.resizing.is_some()
            || self.modal_busy
    }

    /// 判断侧栏本身、搜索输入框或行内重命名/新建输入框是否正持有键盘焦点。
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.state.focus.contains_focused(window, cx)
            || self.state.search_field.read(cx).focus().is_focused(window)
            || self
                .state
                .inline_edit
                .as_ref()
                .is_some_and(|e| e.field().read(cx).focus().is_focused(window))
    }

    /// 控制收起态下的悬停浮层展开或收起。
    pub fn set_floating(&mut self, open: bool, instant: bool, cx: &mut Context<Self>) {
        if open && self.visible {
            return;
        }
        let target = if open { 1. } else { 0. };
        let changed = self.floating != open
            || (instant && (self.floating_visibility.value() - target).abs() > 0.001);
        self.floating = open;
        self.floating_visibility
            .set_target(target, Instant::now(), instant);
        if !changed {
            return;
        }
        if open {
            if self.show_outline && !self.state.search_open {
                self.outline.update(cx, |o, cx| o.wake_for_visible(cx));
            }
        } else {
            let cleared_inline_focus = self.reset_hidden_transient_state(cx);
            cx.emit(SidebarEvent::BlurToEditor(cleared_inline_focus));
        }
        cx.notify();
    }

    /// 当前侧栏是否可见（固定或浮层）且停留在「大纲」页（非跨文件检索态）。
    pub fn is_outline_visible(&self) -> bool {
        (self.visible || self.floating) && self.show_outline && !self.state.search_open
    }

    fn reset_hidden_transient_state(&mut self, cx: &mut Context<Self>) -> Option<FocusHandle> {
        self.state.hovered = false;
        self.state.footer_hovered = false;
        self.state.clear_hover();
        self.state.scroll.reset();
        self.state.footer_menu_scroll.reset();
        self.state.search_expand.set_target(
            if self.state.search_open { 1.0 } else { 0.0 },
            Instant::now(),
            true,
        );
        let cleared_inline_focus = self
            .state
            .inline_edit
            .take()
            .map(|edit| edit.field().read(cx).focus().clone());
        self.close_context_menu(cx);
        self.set_footer_menu_open(false, cx);
        self.state.reset_footer_hidden();
        self.outline.update(cx, |o, cx| o.clear_hover(cx));
        cleared_inline_focus
    }

    pub fn toggle_visible(&mut self, cx: &mut Context<Self>) {
        let before = self.settings.clone();
        self.generation += 1;
        self.visible = !self.visible;
        self.settings.visible = self.visible;
        if self.visible {
            self.floating = false;
            self.floating_visibility.set_target(0., Instant::now(), true);
        } else {
            self.floating = false;
            self.floating_visibility.set_target(0., Instant::now(), true);
        }
        self.width_visibility.set_target(if self.visible { 1. } else { 0. }, Instant::now(), false);
        if !self.visible {
            let cleared_inline_focus = self.reset_hidden_transient_state(cx);
            cx.emit(SidebarEvent::BlurToEditor(cleared_inline_focus));
        } else if self.show_outline && !self.state.search_open {
            self.outline.update(cx, |o, cx| o.wake_for_visible(cx));
        }
        self.emit_settings_change(before, cx);
        cx.notify();
    }

    fn emit_settings_change(&self, before: SidebarSettings, cx: &mut Context<Self>) {
        if before != self.settings {
            let change = SidebarSettingsChange::new(before, self.settings.clone());
            cx.emit(SidebarEvent::SettingsChanged(Box::new(change)));
        }
    }

    pub fn dismiss_menu(&mut self, cx: &mut Context<Self>) -> bool {
        if self.state.context_menu.is_some() {
            self.close_context_menu(cx);
            return true;
        }
        if self.state.footer_menu_open {
            self.set_footer_menu_open(false, cx);
            return true;
        }
        false
    }

    pub fn dismiss_inline_edit(&mut self, cx: &mut Context<Self>) -> bool {
        if self.state.inline_edit.is_some() {
            self.cancel_inline_edit(cx);
            return true;
        }
        false
    }

    pub fn dismiss_search(&mut self, cx: &mut Context<Self>) -> bool {
        if (self.visible || self.floating) && self.state.search_open {
            self.close_search(cx);
            return true;
        }
        false
    }

    pub fn switch_tab(&mut self, show_outline: bool, cx: &mut Context<Self>) {
        let next_tab = if show_outline {
            SidebarTab::Outline
        } else {
            SidebarTab::Files
        };
        let tab_pref_changed = self.settings.active_tab != next_tab;
        if self.show_outline == show_outline && !tab_pref_changed && !self.state.search_open {
            return;
        }
        if self.show_outline != show_outline {
            self.tab_from = usize::from(self.show_outline);
            self.show_outline = show_outline;
            self.state.scroll.reset();
            if show_outline {
                self.state.clear_hover();
                self.outline.update(cx, |o, cx| o.wake_for_visible(cx));
            } else {
                self.outline.update(cx, |o, cx| o.clear_hover(cx));
            }
        }
        if self.state.search_open {
            self.close_search(cx);
        }
        if tab_pref_changed {
            let before = self.settings.clone();
            self.settings.active_tab = next_tab;
            self.emit_settings_change(before, cx);
        }
        cx.notify();
    }

    fn ensure_visible(&mut self) {
        if !self.visible {
            self.generation += 1;
            self.visible = true;
            self.floating = false;
            self.floating_visibility.set_target(0., Instant::now(), true);
            self.width_visibility.set_target(1., Instant::now(), false);
        }
        self.settings.visible = true;
    }

    /// 静默退出跨文件搜索，避免像 `close_search` 那样误发 `FocusEditor` 事件。
    fn clear_search_silent(&mut self) {
        if self.state.search_open || self.state.search_expand.value() > 0.0 {
            self.state.search_cancel.store(true, AtomicOrdering::Relaxed);
            self.state.search_task = None;
            self.state.search_open = false;
            self.state
                .search_expand
                .set_target(0.0, Instant::now(), true);
            self.state.search_searching = false;
        }
    }

    /// 幂等展开侧栏并直达大纲面板。
    pub fn show_outline_panel(&mut self, cx: &mut Context<Self>) {
        let before = self.settings.clone();
        self.ensure_visible();
        self.clear_search_silent();
        self.close_context_menu(cx);
        self.set_footer_menu_open(false, cx);
        self.cancel_inline_edit(cx);
        if !self.show_outline {
            self.tab_from = 0;
            self.show_outline = true;
            self.state.scroll.reset();
            self.state.clear_hover();
        }
        self.outline.update(cx, |o, cx| o.wake_for_visible(cx));
        self.settings.active_tab = SidebarTab::Outline;
        self.emit_settings_change(before, cx);
        cx.notify();
    }

    /// 幂等展开侧栏并直达指定文件面板模式（文档列表 / 文件树）。
    pub fn show_files_panel(&mut self, mode: SidebarViewMode, cx: &mut Context<Self>) {
        let before = self.settings.clone();
        self.ensure_visible();
        self.clear_search_silent();
        self.close_context_menu(cx);
        self.set_footer_menu_open(false, cx);
        self.cancel_inline_edit(cx);
        if self.show_outline {
            self.tab_from = 1;
            self.show_outline = false;
            self.state.scroll.reset();
            self.outline.update(cx, |o, cx| o.clear_hover(cx));
        }
        self.settings.active_tab = SidebarTab::Files;
        self.switch_view_mode(mode, cx);
        self.emit_settings_change(before, cx);
        cx.notify();
    }

    fn render_top_bar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = *cx.theme();
        let active_idx = usize::from(self.show_outline);
        let (_, thumb_w) = segmented_metrics(self.state.width);
        let total_w = thumb_w * 2.0 + 6.0;
        let stage_w = (self.state.width - 24.0).max(80.0);
        let expand_t = self.state.search_expand.value().clamp(0.0, 1.0);
        let has_root = self.state.root.is_some();

        let mut stage = div()
            .relative()
            .flex_shrink_0()
            .h(px(metrics::SIDEBAR_TABS_H))
            .mx(px(12.))
            .mt(px(10.))
            .mb(px(6.))
            .overflow_hidden();

        if expand_t < 0.999 {
            let tabs = SegmentedControl::new("sidebar-tabs", active_idx, total_w)
                .from_index(self.tab_from)
                .height(metrics::SIDEBAR_TABS_H)
                .text_size(metrics::SIDEBAR_FONT_BASE)
                .icon_size(metrics::SIDEBAR_ICON_SM)
                .option(
                    SegmentedOption::new(
                        "tab-files",
                        "文件",
                        cx.listener(|this, _, _, cx| this.switch_tab(false, cx)),
                    )
                    .icon(icons::FOLDER),
                )
                .option(
                    SegmentedOption::new(
                        "tab-outline",
                        "大纲",
                        cx.listener(|this, _, _, cx| this.switch_tab(true, cx)),
                    )
                    .icon(icons::OUTLINE),
                );

            let search_tip = if has_root {
                cx.tooltip_with_shortcut("搜索文件内容", ShortcutCommandId::ViewSearchFiles)
            } else {
                "搜索文件内容（请先打开文件夹）".into()
            };
            let search_btn = IconButton::new("sidebar-search-open", icons::SEARCH)
                .size(IconButtonSize::Lg)
                .height(metrics::SIDEBAR_TABS_H)
                .icon_size(15.)
                .disabled(!has_root)
                .tooltip(search_tip)
                .on_click(cx.listener(|this, _, window, cx| this.open_search(window, cx)));

            let default_alpha = (1.0 - expand_t * 1.4).clamp(0.0, 1.0);
            stage = stage.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(-8.0 * expand_t))
                    .w(px(stage_w))
                    .opacity(default_alpha)
                    .flex()
                    .items_center()
                    .gap(px(SIDEBAR_TOP_BAR_GAP))
                    .child(tabs)
                    .child(search_btn),
            );
        }

        if self.state.search_open || expand_t > 0.001 {
            let cur_w = anim::lerp(SIDEBAR_SEARCH_BTN_W, stage_w, expand_t);
            let search_alpha = (expand_t * 1.6).clamp(0.0, 1.0);
            stage = stage.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(px(cur_w))
                    .bg(theme.surfaces.panel_bg)
                    .overflow_hidden()
                    .occlude()
                    .opacity(search_alpha)
                    .child(self.render_search_bar(window, cx)),
            );
        }

        stage.into_any_element()
    }

    fn render_files_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = *cx.theme();
        let Some(root) = self.state.root.clone() else {
            return self.render_no_folder(cx);
        };

        let mut panel = div()
            .id("sidebar-drop-root")
            .flex()
            .flex_col()
            .min_h_full()
            .drag_over::<DraggedEntry>(move |style, _, _, _| {
                style.bg(theme.accent.soft).rounded(px(6.))
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedEntry, window, cx| {
                this.handle_drop(dragged, root.clone(), window, cx);
            }));

        panel = match self.settings.view_mode {
            pumice_storage::SidebarViewMode::Tree => panel.child(self.render_tree(window, cx)),
            pumice_storage::SidebarViewMode::Library => {
                panel.child(self.render_library(window, cx))
            }
        };
        panel.into_any_element()
    }
}

impl Render for SidebarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.theme();
        let now = Instant::now();
        let floating_mode = self.is_floating_rendered();
        let show = self.visible || floating_mode;
        let show_footer = show && !self.show_outline && !self.state.search_open;
        if !show_footer {
            self.state.footer_hovered = false;
        }
        self.state.sync_footer_anim(show_footer, now);
        if self.state.advance_animations(self.active_path.as_deref(), now) {
            window.request_animation_frame();
        }
        self.state.scroll.advance(window);
        self.state.footer_menu_scroll.advance(window);

        let generation = self.generation;
        let width_val = self.state.width;
        let sidebar_bounds = self.state.sidebar_bounds.clone();
        let footer_visible = self.state.footer_visible();
        let mount_footer = show_footer && (footer_visible || self.state.footer_hide_animating(now));
        let footer_gen = self.state.footer_anim.gen_id;
        let resize_lit = self.state.resize_hovered || self.state.resizing.is_some();

        let scroll: AnyElement = if self.show_outline && !self.state.search_open {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(self.outline.clone())
                .into_any_element()
        } else {
            let body: AnyElement = if self.state.search_open {
                self.render_search_results(cx)
            } else {
                self.render_files_panel(window, cx)
            };

            let scroll_box = div()
                .id("sidebar-scroll")
                .track_focus(&self.state.focus)
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .track_scroll(self.state.scroll.handle())
                .px(px(8.))
                .pb(px(if show_footer {
                    metrics::SIDEBAR_FOOTER_H + 8.
                } else {
                    16.
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        if !this.show_outline && !this.state.search_open {
                            cx.stop_propagation();
                            this.open_context_menu(event.position, ContextTarget::Empty, cx);
                        }
                    }),
                )
                .on_action(cx.listener(|this, _: &PageUp, _, cx| {
                    if this.state.scroll.page_scroll(-1.0) {
                        cx.notify();
                    }
                }))
                .on_action(cx.listener(|this, _: &PageDown, _, cx| {
                    if this.state.scroll.page_scroll(1.0) {
                        cx.notify();
                    }
                }))
                .on_key_down(cx.listener(|this, event, window, cx| {
                    this.handle_key_down(event, window, cx);
                }))
                .child(body);

            div()
                .relative()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(scroll_box)
                .child(self.state.scroll.capture_wheel())
                .into_any_element()
        };

        let inner = div()
            .id("sidebar-inner")
            .relative()
            .w(px(width_val))
            .h_full()
            .flex()
            .flex_col()
            .child(self.render_top_bar(window, cx))
            .when_some(self.render_search_meta_bar(cx), |el, meta| el.child(meta))
            .child(scroll)
            .when(mount_footer, |el| {
                let footer = self.render_footer(footer_visible, cx);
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
                    let alpha = if floating_mode || generation == 0 || !show {
                        1.
                    } else {
                        delta
                    };
                    let shift = if floating_mode || generation == 0 || !show {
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

        let outer_w = if floating_mode {
            width_val
        } else {
            width_val * self.width_visibility.value()
        };

        div()
            .id("sidebar")
            .relative()
            .h_full()
            .flex_shrink_0()
            .overflow_hidden()
            .bg(theme.surfaces.panel_bg)
            .when(show, |el| {
                el.border_r_1().border_color(theme.borders.subtle)
            })
            .on_hover(cx.listener(|this, &hovered, window, cx| {
                if hovered && this.state.overlay_open() {
                    return;
                }
                // 浮层（如底部上拉目录菜单）挂在 Workspace 顶层，鼠标移入浮层时会触发侧栏离开事件；
                // 若指针仍在侧栏矩形内，保留悬停态以免切换目录后底栏闪烁收缩。
                if !hovered
                    && this.state.overlay_open()
                    && this.state.sidebar_bounds.get().contains(&window.mouse_position())
                {
                    return;
                }
                if this.state.hovered != hovered {
                    this.state.hovered = hovered;
                    cx.notify();
                }
            }))
            .child(
                canvas(
                    move |bounds, _, _| {
                        sidebar_bounds.set(bounds);
                    },
                    |_, _, _, _| (),
                )
                .absolute()
                .inset_0(),
            )
            .child(content)
            .when(show, |el| {
                el.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .child(
                            ResizeHandle::new("sidebar-resize")
                                .hit_width(5.)
                                .align_right()
                                .lit(resize_lit)
                                .on_hover(cx.listener(|this, &hovered, _, cx| {
                                    if hovered && this.state.overlay_open() {
                                        return;
                                    }
                                    if this.state.resize_hovered != hovered {
                                        this.state.resize_hovered = hovered;
                                        cx.notify();
                                    }
                                }))
                                .on_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                    this.state.resizing =
                                        Some((event.position.x, this.state.width));
                                    cx.stop_propagation();
                                    cx.notify();
                                })),
                        ),
                )
            })
            .w(px(outer_w))
    }
}
