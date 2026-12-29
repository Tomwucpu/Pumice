//! 分屏容器、标签切换与逐份关闭确认。

use std::{
    cell::Cell,
    collections::{HashMap, VecDeque},
    rc::Rc,
    time::Instant,
};

use pumice_storage::{
    DEFAULT_SPLIT_RATIO, MAX_SPLIT_RATIO, MIN_SPLIT_RATIO, WorkspaceSessionSettings,
};

use super::*;
use crate::ui::anim::{self, Tween};

pub(in crate::app) struct SplitState {
    pub enabled: bool,
    pub focused: PaneId,
    pub ratio: Tween,
    pub visibility: Tween,
    pub stage_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub divider_dragging: Option<(Pixels, f32)>,
    pub divider_hovered: bool,
    pub collapse_keep: PaneId,
}

impl Default for SplitState {
    fn default() -> Self {
        Self {
            enabled: false,
            focused: PaneId::Left,
            ratio: Tween::settled(DEFAULT_SPLIT_RATIO, anim::SPLIT_DROP),
            visibility: Tween::settled(0.0, anim::SPLIT_DROP),
            stage_bounds: Rc::default(),
            divider_dragging: None,
            divider_hovered: false,
            collapse_keep: PaneId::Left,
        }
    }
}

pub(super) struct ClosingTabs {
    target: CloseSequence,
    remaining: VecDeque<TabId>,
    discarded: HashMap<TabId, (u64, u64)>,
}

impl ClosingTabs {
    fn needs_confirmation(&self, id: TabId, dirty: bool, version: (u64, u64)) -> bool {
        dirty && self.discarded.get(&id) != Some(&version)
    }
}

pub(super) fn build_tab(
    session: &WindowSession,
    id: TabId,
    untitled_index: u32,
    sidebar_width: f32,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> DocumentTab {
    let editor = cx.new(|cx| {
        EditorView::new(
            session.markdown_options(),
            session.edit_options(),
            session.settings.editor,
            session.settings.markdown.clone(),
            window,
            cx,
        )
    });
    let display = session.settings.display;
    editor.update(cx, |ed, cx| {
        ed.set_sidebar_reserved_width(sidebar_width);
        ed.set_scale(EditorScale::from_settings(&display), cx);
        ed.set_zoom_by_mouse(display.zoom_by_mouse);
        ed.set_bottom_inset(
            if display.show_status_bar {
                metrics::CONTENT_FOOTER_H + 8.
            } else {
                8.
            },
            cx,
        );
    });

    let events = cx.subscribe_in(&editor, window, move |this, _, event, window, cx| {
        let active = this.active_tab().id == id;
        match event {
            EditorEvent::OutlineChanged(entries) if active => {
                this.outline.update(cx, |o, cx| o.sync(entries.clone(), cx));
            }
            EditorEvent::TopOffsetChanged(offset) if active => {
                if this.editor_context_menu.open {
                    this.close_editor_context_menu(false, window, cx);
                }
                let outline_visible = this.sidebar.read(cx).is_outline_visible();
                this.outline.update(cx, |o, cx| {
                    if outline_visible {
                        o.set_active_offset(*offset, cx);
                    } else {
                        o.set_active_offset_silent(*offset);
                    }
                });
            }
            EditorEvent::DocEdited => {
                let auto_save = this.session.settings.file.auto_save;
                if let Some(tab) = this.tab_by_id_mut(id) {
                    tab.doc.schedule_draft(cx);
                    tab.doc.schedule_auto_save(auto_save, cx);
                }
                if active {
                    this.refresh_find(false, false, cx);
                }
                cx.notify();
            }
            EditorEvent::Interacted => {
                // 后台改图和保存也会发出 Interacted，只有实际持有焦点的编辑器能切换分屏。
                if this.tab_by_id(id).is_some_and(|tab| {
                    tab.editor
                        .read(cx)
                        .editor
                        .focus
                        .contains_focused(window, cx)
                }) {
                    this.focus_editor_tab(id, window, cx);
                    this.outline.update(cx, |o, cx| o.clear_selection(cx));
                }
            }
            EditorEvent::PasteImage(bytes) => this.paste_image(id, bytes.clone(), cx),
            EditorEvent::WebImagesPasted(urls) => this.download_web_images(id, urls.clone(), cx),
            EditorEvent::SourceToggled => {
                if active {
                    this.refresh_find(true, false, cx);
                }
                cx.notify();
            }
            EditorEvent::ZoomWheelStep(dir) => this.step_zoom(*dir, cx),
            EditorEvent::Notice(msg) if active => this.note(msg.clone(), cx),
            EditorEvent::OpenContextMenu(req) => {
                this.focus_editor_tab(id, window, cx);
                if this.active_tab().id == id {
                    this.open_editor_context_menu(req.clone(), window, cx);
                }
            }
            _ => {}
        }
    });
    let observer = cx.observe(&editor, move |this, ed, cx| {
        if this.active_tab().id == id
            && this.session.settings.display.show_toolbar
            && !this.editor_toolbar.hint_mode
        {
            let snapshot = ed.read(cx).toolbar_snapshot(cx);
            if this.editor_toolbar.last_snapshot != Some(snapshot) {
                this.editor_toolbar.last_snapshot = Some(snapshot);
                cx.notify();
            }
        }
    });
    // 表格等内部控件可能阻断鼠标冒泡，直接监听编辑器焦点进入。
    let editor_focus = editor.read(cx).editor.focus.clone();
    let focus = cx.on_focus_in(&editor_focus, window, move |this, window, cx| {
        this.focus_editor_tab(id, window, cx);
    });
    DocumentTab {
        id,
        editor_view: AnyView::from(editor.clone()),
        editor,
        doc: TabDocState::new(session.window_id, id, session.store.clone(), untitled_index),
        _subscriptions: vec![events, observer, focus],
    }
}

impl Workspace {
    pub(in crate::app) fn pane(&self, pane: PaneId) -> &PaneState {
        match pane {
            PaneId::Left => &self.left,
            PaneId::Right => &self.right,
        }
    }

    pub(in crate::app) fn pane_mut(&mut self, pane: PaneId) -> &mut PaneState {
        match pane {
            PaneId::Left => &mut self.left,
            PaneId::Right => &mut self.right,
        }
    }

    pub(in crate::app) fn active_tab(&self) -> &DocumentTab {
        self.pane(self.split.focused)
            .active()
            .expect("焦点分屏至少有一个标签")
    }

    pub(super) fn active_tab_mut(&mut self) -> &mut DocumentTab {
        let id = self.active_tab().id;
        self.tab_by_id_mut(id).expect("激活标签有效")
    }

    pub(in crate::app) fn active_editor(&self) -> &Entity<EditorView> {
        &self.active_tab().editor
    }

    pub(in crate::app) fn all_tabs(&self) -> impl Iterator<Item = &DocumentTab> {
        self.left.tabs.iter().chain(&self.right.tabs)
    }

    pub(super) fn all_tabs_mut(&mut self) -> impl Iterator<Item = &mut DocumentTab> {
        self.left.tabs.iter_mut().chain(&mut self.right.tabs)
    }

    pub(in crate::app) fn tab_by_id(&self, id: TabId) -> Option<&DocumentTab> {
        self.all_tabs().find(|tab| tab.id == id)
    }

    pub(in crate::app) fn tab_by_id_mut(&mut self, id: TabId) -> Option<&mut DocumentTab> {
        self.all_tabs_mut().find(|tab| tab.id == id)
    }

    pub(in crate::app) fn pane_of(&self, id: TabId) -> Option<(PaneId, usize)> {
        [PaneId::Left, PaneId::Right].into_iter().find_map(|pane| {
            self.pane(pane)
                .tabs
                .iter()
                .position(|tab| tab.id == id)
                .map(|index| (pane, index))
        })
    }

    pub(super) fn alloc_untitled_index(&self) -> u32 {
        crate::app::files::first_free_untitled(
            self.all_tabs()
                .filter(|tab| tab.doc.path.is_none())
                .map(|tab| tab.doc.untitled_index),
        )
    }

    pub(in crate::app) fn create_tab(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> TabId {
        let id = TabId(self.next_tab_id);
        self.next_tab_id += 1;
        let sidebar = self.sidebar.read(cx);
        let sidebar_w = if sidebar.visible {
            sidebar.state.width
        } else {
            0.
        };
        let tab = build_tab(
            &self.session,
            id,
            self.alloc_untitled_index(),
            sidebar_w,
            window,
            cx,
        );
        let target = self.pane_mut(pane);
        if target.tabs.is_empty() {
            target.active_id = id;
        }
        target.tabs.push(tab);
        id
    }

    pub(in crate::app) fn new_tab(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.modal || self.close_sequence.is_some() {
            return;
        }
        if pane == PaneId::Right && !self.split.enabled {
            self.enable_split();
        }
        let id = self.create_tab(pane, window, cx);
        self.switch_tab(pane, id, false, window, cx);
        self.active_editor().read(cx).focus_view(window);
    }

    pub(super) fn check_tab_disk(&mut self, id: TabId, cx: &mut Context<Self>) {
        let Some(tab) = self.tab_by_id_mut(id) else {
            return;
        };
        let ed = &tab.editor.read(cx).editor;
        tab.doc.check_disk(ed.generation, ed.doc.revision(), cx);
    }

    pub(super) fn focus_editor_tab(
        &mut self,
        id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_tab().id == id || self.session.modal || self.close_sequence.is_some() {
            return;
        }
        let Some((pane, _)) = self.pane_of(id) else {
            return;
        };
        if self.pane(pane).active_id == id {
            self.switch_tab(pane, id, false, window, cx);
        }
    }

    pub(in crate::app) fn activate_tab(
        &mut self,
        id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.modal || self.close_sequence.is_some() {
            return;
        }
        if let Some((pane, _)) = self.pane_of(id) {
            self.switch_tab(pane, id, true, window, cx);
        }
    }

    fn leave_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.active_tab().id;
        self.active_editor()
            .update(cx, |ed, cx| ed.leave_workspace_tab(window, cx));
        self.close_editor_context_menu(false, window, cx);
        self.editor_toolbar.close_menus(cx);
        self.content_footer.close_word_count(cx);
        let auto =
            self.session.settings.file.auto_save || self.session.settings.file.auto_save_on_switch;
        let tab = self.active_tab();
        if self.close_sequence.is_none()
            && auto
            && !tab.doc.conflict
            && tab.editor.read(cx).editor.doc.is_dirty()
            && let Some(target) = tab.doc.path.clone()
        {
            self.silent_auto_save_to(previous, target, cx);
        }
    }

    fn switch_tab(
        &mut self,
        pane: PaneId,
        id: TabId,
        blur: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_tab().id != id {
            self.leave_active_tab(window, cx);
            self.pane_mut(pane).active_id = id;
            self.split.focused = pane;
            self.sync_active_tab(window, cx);
        }
        if blur {
            self.workspace_focus.focus(window);
        }
    }

    pub(super) fn sync_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.active_tab().id;
        self.check_tab_disk(id, cx);
        self.selection_stats_cache = None;
        let tab = self.active_tab();
        let editor = &tab.editor.read(cx).editor;
        let entries = editor.outline.clone();
        let offset = editor.top_offset();
        let active_path = tab
            .doc
            .path
            .clone()
            .or_else(|| tab.doc.opening_path.clone());
        let recent = self.session.settings.recent.clone();
        self.outline.update(cx, |view, cx| {
            view.prepare_reset(cx);
            view.sync(entries, cx);
            view.set_active_offset(offset, cx);
        });
        self.sidebar
            .update(cx, |view, cx| view.set_active_file(active_path, recent, cx));
        self.editor_toolbar.last_snapshot = None;
        self.refresh_find(true, false, cx);
        self.update_title(window);
        cx.notify();
    }

    pub(in crate::app) fn toggle_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.modal || self.split.enabled || self.close_sequence.is_some() {
            return;
        }
        if let Some((_, active)) = self.pane_of(self.left.active_id)
            && let Some(tab) = self
                .left
                .tabs
                .get(active + 1)
                .or_else(|| active.checked_sub(1).and_then(|i| self.left.tabs.get(i)))
        {
            self.move_tab_to_pane(tab.id, PaneId::Right, 0, window, cx);
        } else {
            self.enable_split();
            self.new_tab(PaneId::Right, window, cx);
        }
    }

    pub(in crate::app) fn enable_split(&mut self) {
        self.split.enabled = true;
        self.split.visibility.set_target(1.0, Instant::now(), false);
    }

    fn collapse_split(&mut self, keep: PaneId) {
        self.left.active_id = crate::app::files::merge_pane_tabs(
            &mut self.left.tabs,
            &mut self.right.tabs,
            [self.left.active_id, self.right.active_id],
            keep,
        );
        self.right.active_id = TabId::default();
        self.split.enabled = false;
        self.split.focused = PaneId::Left;
        self.split.divider_dragging = None;
        self.split.collapse_keep = keep;
        self.split.visibility.set_target(0.0, Instant::now(), false);
    }

    pub(super) fn render_split_divider(&self, left_w: f32, cx: &Context<Self>) -> AnyElement {
        let theme = *cx.theme();
        let lit = self.split.divider_hovered || self.split.divider_dragging.is_some();
        div()
            .id("split-divider")
            .absolute()
            .left(px(left_w - 4.))
            .top_0()
            .bottom_0()
            .w(px(9.))
            .cursor(CursorStyle::ResizeLeftRight)
            .occlude()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.split.divider_hovered = *hovered;
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if event.click_count >= 2 {
                        this.split.divider_dragging = None;
                        this.split
                            .ratio
                            .set_target(DEFAULT_SPLIT_RATIO, Instant::now(), false);
                    } else {
                        this.split.divider_dragging =
                            Some((event.position.x, this.split.ratio.value()));
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .left(px(4.))
                    .top_0()
                    .bottom_0()
                    .w(px(1.))
                    .bg(if lit {
                        theme.accent.primary
                    } else {
                        theme.borders.tab_divider
                    }),
            )
            .into_any_element()
    }

    pub(super) fn move_split_divider(
        &mut self,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((start, ratio)) = self.split.divider_dragging else {
            return false;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.split.divider_dragging = None;
            cx.notify();
            return false;
        }
        let width = f32::from(self.split.stage_bounds.get().size.width).max(1.);
        let ratio = (ratio + f32::from(event.position.x - start) * 100. / width)
            .clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO);
        self.split.ratio.set_target(ratio, Instant::now(), true);
        cx.notify();
        true
    }

    pub(in crate::app) fn merge_pane_into_other(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.split.enabled || self.session.modal || self.close_sequence.is_some() {
            return;
        }
        let keep = pane.other();
        if self.split.focused != keep {
            self.leave_active_tab(window, cx);
        }
        self.collapse_split(keep);
        self.workspace_focus.focus(window);
        self.sync_active_tab(window, cx);
        self.toast.show(
            if keep == PaneId::Left {
                "已合并到左侧"
            } else {
                "已合并到右侧"
            },
            cx,
        );
    }

    pub(in crate::app) fn move_tab_to_pane(
        &mut self,
        id: TabId,
        target: PaneId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.modal || self.close_sequence.is_some() {
            return;
        }
        let Some((source, original)) = self.pane_of(id) else {
            return;
        };
        if source == target {
            let pane = self.pane_mut(source);
            let tab = pane.tabs.remove(original);
            pane.tabs.insert(index.min(pane.tabs.len()), tab);
            cx.notify();
            return;
        }
        self.leave_active_tab(window, cx);
        let opening = !self.split.enabled;
        let tab = self.pane_mut(source).remove(original);
        let target_pane = self.pane_mut(target);
        target_pane
            .tabs
            .insert(index.min(target_pane.tabs.len()), tab);
        target_pane.active_id = id;
        if opening && self.pane(source).tabs.is_empty() {
            self.create_tab(source, window, cx);
        }
        if self.pane(source).tabs.is_empty() {
            self.collapse_split(target);
        } else {
            self.enable_split();
            self.split.focused = target;
        }
        self.workspace_focus.focus(window);
        self.sync_active_tab(window, cx);
    }

    pub(in crate::app) fn start_close(
        &mut self,
        target: CloseSequence,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.modal || self.close_sequence.is_some() || self.session.closing {
            return;
        }
        let ids = self.close_ids(target);
        for id in &ids {
            if let Some(tab) = self.tab_by_id_mut(*id) {
                tab.finish_auto_save(cx);
                tab.editor
                    .update(cx, |ed, cx| ed.commit_workspace_tab(window, cx));
            }
        }
        let remaining = ids.into();
        self.close_sequence = Some(ClosingTabs {
            target,
            remaining,
            discarded: HashMap::new(),
        });
        self.advance_close(window, cx);
    }

    fn close_ids(&self, target: CloseSequence) -> Vec<TabId> {
        match target {
            CloseSequence::CloseTab(id) => vec![id],
            CloseSequence::CloseOthers { pane, keep } => self
                .pane(pane)
                .tabs
                .iter()
                .filter(|tab| tab.id != keep)
                .map(|tab| tab.id)
                .collect(),
            CloseSequence::CloseWindow => self.all_tabs().map(|tab| tab.id).collect(),
        }
    }

    fn close_confirmation_version(&self, id: TabId, cx: &App) -> Option<(u64, u64)> {
        let closing = self.close_sequence.as_ref()?;
        let editor = &self.tab_by_id(id)?.editor.read(cx).editor;
        let version = (editor.generation, editor.doc.revision());
        closing
            .needs_confirmation(id, editor.doc.is_dirty(), version)
            .then_some(version)
    }

    fn next_close_confirmation(&mut self, cx: &App) -> Option<TabId> {
        while let Some(id) = self.close_sequence.as_mut()?.remaining.pop_front() {
            if self.close_confirmation_version(id, cx).is_some() {
                return Some(id);
            }
        }
        // 确认期间后台回填可能改动已经检查过的标签，按版本重新收集。
        let target = self.close_sequence.as_ref()?.target;
        let mut changed: VecDeque<_> = self
            .close_ids(target)
            .into_iter()
            .filter(|id| self.close_confirmation_version(*id, cx).is_some())
            .collect();
        let next = changed.pop_front();
        self.close_sequence.as_mut()?.remaining = changed;
        next
    }

    pub(super) fn cancel_close(&mut self, cx: &mut Context<Self>) {
        self.close_sequence = None;
        let auto_save = self.session.settings.file.auto_save;
        for tab in self.all_tabs_mut() {
            tab.ensure_auto_save(auto_save, cx);
        }
        cx.notify();
    }

    pub(super) fn advance_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.next_close_confirmation(cx) {
            let Some((pane, _)) = self.pane_of(id) else {
                return;
            };
            self.switch_tab(pane, id, true, window, cx);
            let editor = &self.active_editor().read(cx).editor;
            let version = (editor.generation, editor.doc.revision());
            self.session.modal = true;
            let reply = window.prompt(
                PromptLevel::Warning,
                "保存对文档的修改？",
                Some(&self.active_tab().doc.display_name()),
                &["保存并关闭", "不保存", "取消"],
                cx,
            );
            cx.spawn_in(window, async move |weak, cx| {
                let answer = reply.await.ok();
                _ = weak.update_in(cx, |this, window, cx| {
                    this.session.modal = false;
                    match answer {
                        Some(0) => this.save(false, Some(Destination::ContinueClose), window, cx),
                        Some(1) => {
                            if let Some(closing) = this.close_sequence.as_mut() {
                                closing.discarded.insert(id, version);
                            }
                            this.advance_close(window, cx);
                        }
                        _ => {
                            this.cancel_close(cx);
                        }
                    }
                });
            })
            .detach();
            return;
        }
        let Some(closing) = self.close_sequence.take() else {
            return;
        };
        if matches!(closing.target, CloseSequence::CloseWindow) {
            self.finish_close_window(window, cx);
            return;
        }
        let old_active = self.active_tab().id;
        for id in self.close_ids(closing.target) {
            if let Some((pane, index)) = self.pane_of(id) {
                let mut tab = self.pane_mut(pane).remove(index);
                tab.doc.discard_draft_sync();
            }
        }
        use crate::app::files::{EmptyPaneAction, after_tab_removal};
        match after_tab_removal(
            self.split.enabled,
            self.left.tabs.is_empty(),
            self.right.tabs.is_empty(),
        ) {
            EmptyPaneAction::Collapse(keep) => self.collapse_split(keep),
            EmptyPaneAction::NewBlank => {
                self.create_tab(PaneId::Left, window, cx);
            }
            EmptyPaneAction::Keep => {}
        }
        if let CloseSequence::CloseOthers { keep, .. } = closing.target
            && let Some((pane, _)) = self.pane_of(keep)
        {
            self.switch_tab(pane, keep, true, window, cx);
        }
        if self.active_tab().id != old_active {
            self.workspace_focus.focus(window);
            self.sync_active_tab(window, cx);
        }
        cx.notify();
    }

    fn finish_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        fn pane_session(pane: &PaneState) -> (Vec<PathBuf>, Option<usize>) {
            let mut active = None;
            let mut paths = Vec::new();
            for tab in &pane.tabs {
                if let Some(path) = &tab.doc.path {
                    if tab.id == pane.active_id {
                        active = Some(paths.len());
                    }
                    paths.push(path.clone());
                }
            }
            (paths, active)
        }
        let (left_tabs, active_left) = pane_session(&self.left);
        let (right_tabs, active_right) = pane_session(&self.right);
        let split_ratio = self.split.ratio.target();
        self.session.update_settings(
            move |settings| {
                settings.workspace_session = WorkspaceSessionSettings {
                    left_tabs,
                    right_tabs,
                    active_left,
                    active_right,
                    split_ratio,
                };
            },
            cx,
        );
        for tab in self.all_tabs_mut() {
            tab.doc.discard_draft_sync();
        }
        self.capture_window_bounds(window, false, cx);
        let _ = AppHub::flush_settings(cx);
        self.session.closing = true;
        AppHub::unregister_window(self.session.window_id, cx);
        window.remove_window();
    }

    pub(super) fn restore_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let session = self.session.settings.workspace_session.clone();
        let left_has_files = session.left_tabs.iter().any(|path| path.is_file());
        let right_has_files = session.right_tabs.iter().any(|path| path.is_file());
        if !left_has_files && !right_has_files {
            return false;
        }
        self.split
            .ratio
            .set_target(session.clamped_split_ratio(), Instant::now(), true);
        let initial = self.left.active_id;
        for (original, paths, active) in [
            (PaneId::Left, session.left_tabs, session.active_left),
            (PaneId::Right, session.right_tabs, session.active_right),
        ] {
            let pane = if !left_has_files {
                PaneId::Left
            } else {
                original
            };
            let mut first = None;
            let mut selected = None;
            for (index, path) in paths.into_iter().enumerate() {
                if !path.is_file() || self.find_open_tab(&path).is_some() {
                    continue;
                }
                let id = if pane == PaneId::Left && first.is_none() {
                    initial
                } else {
                    self.create_tab(pane, window, cx)
                };
                first.get_or_insert(id);
                if Some(index) == active {
                    selected = Some(id);
                }
                self.start_open(id, path, None, false, window, cx);
            }
            if let Some(id) = selected.or(first) {
                self.pane_mut(pane).active_id = id;
            }
        }
        if !self.right.tabs.is_empty() {
            self.enable_split();
            self.split.visibility.set_target(1., Instant::now(), true);
        }
        self.sync_active_tab(window, cx);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{CloseSequence, ClosingTabs, TabId};

    #[test]
    fn files_review_changed_tabs_again_before_close() {
        let id = TabId(4);
        let mut closing = ClosingTabs {
            target: CloseSequence::CloseTab(id),
            remaining: [id].into(),
            discarded: Default::default(),
        };
        assert!(!closing.needs_confirmation(id, false, (1, 1)));
        assert!(closing.needs_confirmation(id, true, (1, 2)));
        closing.discarded.insert(id, (1, 2));
        assert!(!closing.needs_confirmation(id, true, (1, 2)));
        assert!(closing.needs_confirmation(id, true, (1, 3)));
        assert!(closing.needs_confirmation(id, true, (2, 2)));
        assert!(closing.needs_confirmation(TabId(5), true, (1, 2)));
    }
}
