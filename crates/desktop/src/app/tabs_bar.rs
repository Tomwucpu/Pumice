//! 标题栏胶囊、横向滚动、跨分屏顶栏互拖、侧边栏拖放与标签菜单。

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{prelude::*, *};

use super::{
    Workspace,
    files::{CloseSequence, PaneId, TabId},
    titlebar::{LEFT_CONTROLS_W, WINDOW_CONTROLS_W, drag_area, title_spacer_width},
};
use crate::{
    features::sidebar::DraggedEntry,
    ui::{
        MenuItem, MenuSurface,
        anim::{self, Tween},
        icons,
        theme::{ActiveTheme, Theme, fade, metrics},
        tooltip::attach_anchored_tooltip,
    },
};

const BAR_H: f32 = metrics::TITLEBAR_H;
const PILL_H: f32 = 28.;
const PILL_TOP: f32 = (BAR_H - PILL_H) * 0.5;
const TAB_FONT: f32 = 12.2;
const PILL_GAP: f32 = 4.;
const PART_GAP: f32 = 6.;
const PAD_LEFT: f32 = 11.;
const PAD_RIGHT: f32 = 7.;
const FILE_ICON: f32 = 13.5;
const CLOSE_SIDE: f32 = 18.;
const DIRTY_DOT: f32 = 6.;
const TOOL_W: f32 = 26.;
const TOOL_ICON_SIZE: f32 = 14.;
const SPLIT_TOOL_ICON_SIZE: f32 = 17.;
const TOOL_SPACING: f32 = 11.;
const SPLIT_RIGHT_LEAD: f32 = 10.;
const OVERFLOW_FADE: f32 = 32.;
const AUTO_SCROLL_EDGE: f32 = 36.;
const STAGE_SPLIT_EDGE_RATIO: f32 = 0.28;
const PULSE_DURATION: Duration = Duration::from_millis(420);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum StageDropZone {
    Full,
    SplitLeft,
    SplitRight,
    Pane(PaneId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum BarDragEffect {
    None,
    SamePane {
        from: usize,
        to: usize,
        distance: f32,
    },
    Leaving {
        from: usize,
        distance: f32,
    },
    Entering {
        to: usize,
        width: f32,
        distance: f32,
    },
}

#[derive(Clone)]
struct TabLabel {
    id: TabId,
    name: SharedString,
    tooltip: SharedString,
    dirty: bool,
    width: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TabSlot {
    id: TabId,
    x: f32,
    width: f32,
}

struct PaneBarAnim {
    scroll_x: Tween,
    pill_x: Tween,
    pill_w: Tween,
    viewport_bounds: Rc<Cell<Bounds<Pixels>>>,
    trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
    tab_bounds: Rc<RefCell<HashMap<TabId, Bounds<Pixels>>>>,
    slots: Vec<TabSlot>,
    track_content_w: f32,
    viewport_w: f32,
    active: Option<TabId>,
    rail_hovered: bool,
    hovered_tab: Option<TabId>,
    close_fade: HashMap<TabId, Tween>,
    shifts: HashMap<TabId, Tween>,
    enter: HashMap<TabId, Tween>,
    pulse: HashMap<TabId, Tween>,
    insert_x: Tween,
    insert_w: Tween,
    insert_alpha: Tween,
    trigger_right: f32,
}

impl Default for PaneBarAnim {
    fn default() -> Self {
        Self {
            scroll_x: Tween::settled(0., anim::TAB_SCROLL),
            pill_x: Tween::settled(0., anim::TAB_PILL),
            pill_w: Tween::settled(0., anim::TAB_PILL),
            viewport_bounds: Rc::default(),
            trigger_bounds: Rc::default(),
            tab_bounds: Rc::default(),
            slots: Vec::new(),
            track_content_w: 0.,
            viewport_w: 0.,
            active: None,
            rail_hovered: false,
            hovered_tab: None,
            close_fade: HashMap::new(),
            shifts: HashMap::new(),
            enter: HashMap::new(),
            pulse: HashMap::new(),
            insert_x: Tween::settled(0., anim::TAB_REORDER),
            insert_w: Tween::settled(0., anim::TAB_REORDER),
            insert_alpha: Tween::settled(0., anim::HOVER),
            trigger_right: 0.,
        }
    }
}

impl PaneBarAnim {
    fn scroll_limit(&self) -> f32 {
        (self.track_content_w - self.viewport_w).max(0.)
    }

    fn scroll_to(&mut self, target: f32, now: Instant, instant: bool) {
        self.scroll_x
            .set_target(target.clamp(0., self.scroll_limit()), now, instant);
    }

    fn scroll_by(&mut self, delta: f32, now: Instant) {
        self.scroll_to(self.scroll_x.target() + delta, now, false);
    }

    fn sync_track(
        &mut self,
        slots: Vec<TabSlot>,
        width: f32,
        viewport: f32,
        active: Option<TabId>,
        now: Instant,
    ) {
        let geometry_changed = (self.viewport_w - viewport).abs() > 0.01;
        let active_changed = self.active != active;
        let initial = self.active.is_none();
        let previous_slot = active.and_then(|id| self.slots.iter().find(|slot| slot.id == id).copied());
        self.slots = slots;
        self.tab_bounds
            .borrow_mut()
            .retain(|id, _| self.slots.iter().any(|slot| slot.id == *id));
        self.track_content_w = width;
        self.viewport_w = viewport;
        self.active = active;
        self.close_fade
            .retain(|id, _| self.slots.iter().any(|slot| slot.id == *id));
        self.shifts
            .retain(|id, _| self.slots.iter().any(|slot| slot.id == *id));
        self.enter
            .retain(|id, _| self.slots.iter().any(|slot| slot.id == *id));
        self.pulse
            .retain(|id, _| self.slots.iter().any(|slot| slot.id == *id));
        if self.scroll_x.target() > self.scroll_limit() {
            self.scroll_to(self.scroll_x.target(), now, geometry_changed);
        }
        if let Some(active) = active
            && let Some(slot) = self.slots.iter().find(|slot| slot.id == active).copied()
        {
            let instant = initial || geometry_changed && !active_changed;
            if active_changed || geometry_changed || previous_slot != Some(slot) {
                let scroll =
                    visible_scroll(slot, viewport, self.scroll_x.target(), self.scroll_limit());
                self.scroll_to(scroll, now, instant);
            }
            self.pill_x.set_target(slot.x, now, instant);
            self.pill_w.set_target(slot.width, now, instant);
        } else {
            self.pill_w.set_target(0., now, true);
            self.scroll_to(0., now, true);
        }
    }

    fn animate(&mut self, effect: BarDragEffect, interactive: bool, now: Instant) -> bool {
        let mut running =
            self.scroll_x.advance(now) | self.pill_x.advance(now) | self.pill_w.advance(now);
        for (index, slot) in self.slots.iter().enumerate() {
            let dx = slot_shift(index, effect);
            if dx != 0. || self.shifts.contains_key(&slot.id) {
                let shift = self
                    .shifts
                    .entry(slot.id)
                    .or_insert_with(|| Tween::settled(0., anim::TAB_REORDER));
                shift.set_target(dx, now, false);
                running |= shift.advance(now);
            }
            let hovered = interactive && self.hovered_tab == Some(slot.id);
            if hovered || self.close_fade.contains_key(&slot.id) {
                let opacity = self
                    .close_fade
                    .entry(slot.id)
                    .or_insert_with(|| Tween::settled(0., anim::HOVER));
                opacity.set_target(if hovered { 1. } else { 0. }, now, false);
                running |= opacity.advance(now);
            }
        }
        for tween in self.enter.values_mut() {
            running |= tween.advance(now);
        }
        self.enter.retain(|_, tween| tween.is_running());
        for tween in self.pulse.values_mut() {
            running |= tween.advance(now);
        }
        self.pulse.retain(|_, tween| !tween.is_idle_zero());

        match effect {
            BarDragEffect::Entering { to, width, .. } => {
                let slot_x = self.slots.get(to).map_or_else(
                    || {
                        self.slots
                            .last()
                            .map_or(0., |last| last.x + last.width + PILL_GAP)
                    },
                    |slot| slot.x,
                );
                let fresh = self.insert_alpha.target() <= 0.01;
                self.insert_x.set_target(slot_x, now, fresh);
                self.insert_w.set_target(width, now, fresh);
                self.insert_alpha.set_target(1., now, false);
            }
            _ => {
                self.insert_alpha.set_target(0., now, false);
            }
        }
        running |= self.insert_x.advance(now)
            | self.insert_w.advance(now)
            | self.insert_alpha.advance(now);
        running
    }
}

#[derive(Clone, Copy)]
struct DragTab {
    pane: PaneId,
    id: TabId,
    start: Point<Pixels>,
    grab_offset_x: f32,
    orig_index: usize,
    width: f32,
}

#[derive(Clone, Copy, Default)]
enum TabDragPhase {
    #[default]
    Idle,
    Pending(DragTab),
    BarDrag {
        tab: DragTab,
        target_pane: PaneId,
        pointer: Point<Pixels>,
        target_index: usize,
    },
    SplitDrop {
        tab: DragTab,
        pointer: Point<Pixels>,
        target_side: PaneId,
    },
    Outside {
        tab: DragTab,
        pointer: Point<Pixels>,
    },
}

impl TabDragPhase {
    fn tab(self) -> Option<DragTab> {
        match self {
            Self::Idle => None,
            Self::Pending(tab)
            | Self::BarDrag { tab, .. }
            | Self::SplitDrop { tab, .. }
            | Self::Outside { tab, .. } => Some(tab),
        }
    }

    fn dragging(self) -> bool {
        matches!(
            self,
            Self::BarDrag { .. } | Self::SplitDrop { .. } | Self::Outside { .. }
        )
    }
}

#[derive(Clone, Debug)]
enum SidebarDropTarget {
    TabBar { pane: PaneId, index: usize },
    Stage { zone: StageDropZone },
}

#[derive(Clone, Debug)]
struct SidebarDropPreview {
    path: PathBuf,
    pill_width: f32,
    pointer: Point<Pixels>,
    target: SidebarDropTarget,
}

#[derive(Clone, Copy)]
enum TabMenu {
    List(PaneId),
    Context {
        pane: PaneId,
        tab: TabId,
        at: Point<Pixels>,
    },
}

pub struct TabsBarState {
    left: PaneBarAnim,
    right: PaneBarAnim,
    drag: TabDragPhase,
    sidebar_drop: Option<SidebarDropPreview>,
    menu: Option<TabMenu>,
    list_hovered: Option<TabId>,
    drop_x: Tween,
    drop_w: Tween,
    drop_alpha: Tween,
    ghost_y: Tween,
    wrapper_left: f32,
    wrapper_width: f32,
    split_rule_x: f32,
    last_frame: Option<Instant>,
}

impl Default for TabsBarState {
    fn default() -> Self {
        Self {
            left: PaneBarAnim::default(),
            right: PaneBarAnim::default(),
            drag: TabDragPhase::Idle,
            sidebar_drop: None,
            menu: None,
            list_hovered: None,
            drop_x: Tween::settled(0., anim::SPLIT_DROP),
            drop_w: Tween::settled(0., anim::SPLIT_DROP),
            drop_alpha: Tween::settled(0., anim::HOVER),
            ghost_y: Tween::settled(PILL_TOP, anim::TAB_REORDER),
            wrapper_left: 0.,
            wrapper_width: 0.,
            split_rule_x: 0.,
            last_frame: None,
        }
    }
}

impl TabsBarState {
    fn bar(&self, pane: PaneId) -> &PaneBarAnim {
        match pane {
            PaneId::Left => &self.left,
            PaneId::Right => &self.right,
        }
    }

    fn bar_mut(&mut self, pane: PaneId) -> &mut PaneBarAnim {
        match pane {
            PaneId::Left => &mut self.left,
            PaneId::Right => &mut self.right,
        }
    }

    /// 使用实际标签轨道的命中范围，避免把侧栏或窗口控件当作投放目标。
    fn tab_bar_at(&self, pointer: Point<Pixels>, split: bool) -> Option<PaneId> {
        [PaneId::Left, PaneId::Right].into_iter().find(|&pane| {
            let bounds = self.bar(pane).viewport_bounds.get();
            (split || pane == PaneId::Left)
                && bounds.size.width > px(0.)
                && bounds.contains(&pointer)
        })
    }

    pub fn mark_tab_entered(&mut self, id: TabId) {
        let now = Instant::now();
        for bar in [&mut self.left, &mut self.right] {
            let mut tween = Tween::settled(0., anim::TAB_REORDER);
            tween.set_target(1., now, false);
            bar.enter.insert(id, tween);
        }
    }

    pub fn pulse_tab(&mut self, id: TabId) {
        let now = Instant::now();
        for bar in [&mut self.left, &mut self.right] {
            if bar.slots.iter().any(|slot| slot.id == id) {
                let mut tween = Tween::settled(1., PULSE_DURATION);
                tween.set_target(0., now, false);
                bar.pulse.insert(id, tween);
            }
        }
    }

    pub fn clear_sidebar_drop(&mut self) -> bool {
        if self.sidebar_drop.take().is_some() {
            self.drop_alpha.set_target(0., Instant::now(), false);
            true
        } else {
            false
        }
    }

    pub fn close_context(&mut self) -> bool {
        matches!(self.menu, Some(TabMenu::Context { .. })) && self.close_menu()
    }

    pub fn close_list(&mut self) -> bool {
        matches!(self.menu, Some(TabMenu::List(_))) && self.close_menu()
    }

    fn close_menu(&mut self) -> bool {
        self.list_hovered = None;
        self.menu.take().is_some()
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.tab().is_some()
    }

    pub fn cancel_drag(&mut self) -> bool {
        let had = std::mem::take(&mut self.drag).tab().is_some();
        if had {
            self.drop_alpha.set_target(0., Instant::now(), false);
        }
        had
    }

    fn set_menu(&mut self, menu: TabMenu) {
        let same_list =
            matches!((self.menu, menu), (Some(TabMenu::List(a)), TabMenu::List(b)) if a == b);
        self.close_menu();
        if !same_list {
            self.menu = Some(menu);
        }
    }

    fn update_hover(&mut self, pointer: Point<Pixels>) -> bool {
        let mut changed = false;
        let interactive = !self.drag.dragging() && self.sidebar_drop.is_none();
        for bar in [&mut self.left, &mut self.right] {
            let hovered =
                interactive && bar.viewport_w > 0. && bar.viewport_bounds.get().contains(&pointer);
            let tab = if hovered {
                bar.slots
                    .iter()
                    .find(|slot| {
                        bar.tab_bounds
                            .borrow()
                            .get(&slot.id)
                            .is_some_and(|bounds| bounds.contains(&pointer))
                    })
                    .map(|slot| slot.id)
            } else {
                None
            };
            changed |= hovered != bar.rail_hovered || tab != bar.hovered_tab;
            bar.rail_hovered = hovered;
            bar.hovered_tab = tab;
        }
        changed
    }

    fn incoming_width_for(&self, pane: PaneId) -> f32 {
        match self.drag {
            TabDragPhase::BarDrag {
                tab, target_pane, ..
            } if target_pane == pane && tab.pane != pane => tab.width,
            _ => match &self.sidebar_drop {
                Some(SidebarDropPreview {
                    pill_width,
                    target: SidebarDropTarget::TabBar { pane: target, .. },
                    ..
                }) if *target == pane => *pill_width,
                _ => 0.,
            },
        }
    }

    fn effect_for(&self, pane: PaneId) -> BarDragEffect {
        match self.drag {
            TabDragPhase::BarDrag {
                tab,
                target_pane,
                target_index,
                ..
            } => {
                let distance = tab.width + PILL_GAP;
                if tab.pane == pane && target_pane == pane {
                    BarDragEffect::SamePane {
                        from: tab.orig_index,
                        to: target_index,
                        distance,
                    }
                } else if tab.pane == pane {
                    BarDragEffect::Leaving {
                        from: tab.orig_index,
                        distance,
                    }
                } else if target_pane == pane {
                    BarDragEffect::Entering {
                        to: target_index,
                        width: tab.width,
                        distance,
                    }
                } else {
                    BarDragEffect::None
                }
            }
            TabDragPhase::SplitDrop { tab, .. } if tab.pane == pane => BarDragEffect::Leaving {
                from: tab.orig_index,
                distance: tab.width + PILL_GAP,
            },
            _ => match &self.sidebar_drop {
                Some(SidebarDropPreview {
                    pill_width,
                    target: SidebarDropTarget::TabBar { pane: target, index },
                    ..
                }) if *target == pane => BarDragEffect::Entering {
                    to: *index,
                    width: *pill_width,
                    distance: *pill_width + PILL_GAP,
                },
                _ => BarDragEffect::None,
            },
        }
    }

    fn advance(&mut self, now: Instant) -> bool {
        let dt = self
            .last_frame
            .replace(now)
            .map_or(0., |last| (now - last).as_secs_f32().min(0.034));
        let mut auto_scroll = false;
        if let TabDragPhase::BarDrag {
            tab,
            target_pane,
            pointer,
            ..
        } = self.drag
        {
            let bar = self.bar_mut(target_pane);
            let rect = bar.viewport_bounds.get();
            let x = f32::from(pointer.x - rect.left());
            let edge = AUTO_SCROLL_EDGE.min(bar.viewport_w / 2.);
            if edge > 0. {
                let left = (1. - x / edge).clamp(0., 1.);
                let right = (1. - (bar.viewport_w - x) / edge).clamp(0., 1.);
                let scroll = bar.scroll_x.value();
                let next = (scroll + (right - left) * 500. * dt).clamp(0., bar.scroll_limit());
                auto_scroll = next != scroll;
                if auto_scroll {
                    bar.scroll_to(next, now, true);
                    let target_index = if target_pane == tab.pane {
                        inline_index(&bar.slots, tab, x, next)
                    } else {
                        insert_index(&bar.slots, tab.width, x, next, tab.grab_offset_x)
                    };
                    self.drag = TabDragPhase::BarDrag {
                        tab,
                        target_pane,
                        pointer,
                        target_index,
                    };
                }
            }
        } else if let Some(preview) = self.sidebar_drop.clone()
            && let SidebarDropTarget::TabBar { pane, .. } = preview.target
        {
            let bar = self.bar_mut(pane);
            let rect = bar.viewport_bounds.get();
            let x = f32::from(preview.pointer.x - rect.left());
            let edge = AUTO_SCROLL_EDGE.min(bar.viewport_w / 2.);
            if edge > 0. {
                let left = (1. - x / edge).clamp(0., 1.);
                let right = (1. - (bar.viewport_w - x) / edge).clamp(0., 1.);
                let scroll = bar.scroll_x.value();
                let next = (scroll + (right - left) * 500. * dt).clamp(0., bar.scroll_limit());
                auto_scroll = next != scroll;
                if auto_scroll {
                    bar.scroll_to(next, now, true);
                    let next_index = insert_index(
                        &bar.slots,
                        preview.pill_width,
                        x,
                        next,
                        preview.pill_width * 0.5,
                    );
                    if let Some(active_preview) = self.sidebar_drop.as_mut() {
                        active_preview.target = SidebarDropTarget::TabBar {
                            pane,
                            index: next_index,
                        };
                    }
                }
            }
        }

        let interactive = !self.drag.dragging() && self.sidebar_drop.is_none();
        let left_effect = self.effect_for(PaneId::Left);
        let right_effect = self.effect_for(PaneId::Right);
        auto_scroll
            | self.left.animate(left_effect, interactive, now)
            | self.right.animate(right_effect, interactive, now)
            | self.drop_x.advance(now)
            | self.drop_w.advance(now)
            | self.drop_alpha.advance(now)
            | self.ghost_y.advance(now)
    }
}

fn slot_shift(index: usize, effect: BarDragEffect) -> f32 {
    match effect {
        BarDragEffect::None => 0.,
        BarDragEffect::SamePane { from, to, distance } => {
            if from < index && index <= to {
                -distance
            } else if to <= index && index < from {
                distance
            } else {
                0.
            }
        }
        BarDragEffect::Leaving { from, distance } => {
            if index > from {
                -distance
            } else {
                0.
            }
        }
        BarDragEffect::Entering { to, distance, .. } => {
            if index >= to {
                distance
            } else {
                0.
            }
        }
    }
}

fn visible_scroll(slot: TabSlot, viewport: f32, scroll: f32, limit: f32) -> f32 {
    let trailing = slot.x + slot.width - viewport;
    let desired = if slot.width >= viewport {
        slot.x
    } else {
        scroll.clamp(trailing, slot.x)
    };
    desired.clamp(0., limit)
}

fn overflow_edges(scroll: f32, limit: f32) -> (bool, bool) {
    (scroll > 0.5, scroll < limit - 0.5)
}

fn inline_index(slots: &[TabSlot], tab: DragTab, rail_x: f32, scroll: f32) -> usize {
    let width = slots.get(tab.orig_index).map_or(tab.width, |slot| slot.width);
    let center = rail_x + scroll - tab.grab_offset_x + width * 0.5;
    slots
        .iter()
        .filter(|slot| slot.id != tab.id && center > slot.x + slot.width * 0.5)
        .count()
}

fn insert_index(
    slots: &[TabSlot],
    dragged_width: f32,
    rail_x: f32,
    scroll: f32,
    grab_offset_x: f32,
) -> usize {
    let center = rail_x + scroll - grab_offset_x + dragged_width * 0.5;
    slots
        .iter()
        .filter(|slot| center > slot.x + slot.width * 0.5)
        .count()
}

/// 编辑区拖放热区判定：0 标签全区、双栏按左/右半区、单栏按 28% 边缘分屏与中部整区打开。
pub(in crate::app) fn classify_stage_drop_zone(
    rel_x: f32,
    width: f32,
    split: bool,
    left_w: f32,
    has_tabs: bool,
) -> (StageDropZone, f32, f32) {
    let width = width.max(0.);
    if !has_tabs {
        return (StageDropZone::Full, 0., width);
    }
    if split {
        let left_w = left_w.clamp(0., width);
        if rel_x < left_w {
            (StageDropZone::Pane(PaneId::Left), 0., left_w)
        } else {
            (StageDropZone::Pane(PaneId::Right), left_w, (width - left_w).max(0.))
        }
    } else {
        let edge = width * STAGE_SPLIT_EDGE_RATIO;
        if rel_x < edge {
            (StageDropZone::SplitLeft, 0., width * 0.5)
        } else if rel_x > width - edge {
            (StageDropZone::SplitRight, width * 0.5, width * 0.5)
        } else {
            (StageDropZone::Full, 0., width)
        }
    }
}

fn split_bar_layout(divider_x: f32, wrapper_x: f32, wrapper_w: f32, min_group: f32) -> (f32, f32) {
    let min_group = min_group.min(wrapper_w * 0.5);
    let divider = divider_x - wrapper_x;
    (divider.clamp(min_group, wrapper_w - min_group), divider)
}

fn pane_key(pane: PaneId) -> usize {
    match pane {
        PaneId::Left => 0,
        PaneId::Right => 1,
    }
}

fn dirty_dot(theme: Theme) -> Div {
    div()
        .size(px(DIRTY_DOT))
        .flex_shrink_0()
        .rounded_full()
        .bg(theme.accent.primary)
}

fn label_width(name: SharedString, window: &Window, theme: Theme) -> f32 {
    let run = TextRun {
        len: name.len(),
        font: font(theme.font()),
        color: theme.text.primary.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    f32::from(
        window
            .text_system()
            .shape_line(name, px(TAB_FONT), &[run], None)
            .width,
    )
    .ceil()
}

fn pill_width_for_name(name: SharedString, dirty: bool, window: &Window, theme: Theme) -> f32 {
    label_width(name, window, theme)
        + PAD_LEFT
        + PAD_RIGHT
        + FILE_ICON
        + CLOSE_SIDE
        + PART_GAP * 2.
        + if dirty { DIRTY_DOT + PART_GAP } else { 0. }
}

impl Workspace {
    fn tab_labels(&self, pane: PaneId, window: &Window, cx: &App) -> Vec<TabLabel> {
        let theme = *cx.theme();
        self.pane(pane)
            .tabs
            .iter()
            .map(|tab| {
                let name = SharedString::from(tab.doc.display_name());
                let dirty = tab.editor.read(cx).editor.doc.is_dirty();
                let width = pill_width_for_name(name.clone(), dirty, window, theme);
                TabLabel {
                    id: tab.id,
                    name,
                    tooltip: tab.doc.tooltip_text().into(),
                    dirty,
                    width,
                }
            })
            .collect()
    }

    pub(super) fn render_tabs_wrapper(
        &mut self,
        sidebar_w: f32,
        divider_x: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let now = Instant::now();
        let wrapper_x = LEFT_CONTROLS_W + title_spacer_width(sidebar_w);
        let width =
            (f32::from(window.viewport_size().width) - wrapper_x - WINDOW_CONTROLS_W).max(0.);
        let split = self.split.enabled;
        let (left_w, rule_x) = if split {
            split_bar_layout(
                divider_x,
                wrapper_x,
                width,
                TOOL_W * 3. + TOOL_SPACING + 8. + SPLIT_RIGHT_LEAD,
            )
        } else {
            (width, 0.)
        };
        self.tabs_bar.wrapper_left = wrapper_x;
        self.tabs_bar.wrapper_width = width;
        self.tabs_bar.split_rule_x = wrapper_x + left_w;

        let prepared_left =
            self.layout_tab_group(PaneId::Left, wrapper_x, left_w, split, window, cx, now);
        let prepared_right = if split {
            Some(self.layout_tab_group(
                PaneId::Right,
                wrapper_x + left_w,
                width - left_w,
                true,
                window,
                cx,
                now,
            ))
        } else {
            if !self.tabs_bar.right.slots.is_empty() {
                self.tabs_bar.right = PaneBarAnim::default();
            }
            if matches!(self.tabs_bar.menu, Some(TabMenu::List(PaneId::Right))) {
                self.tabs_bar.close_menu();
            }
            None
        };
        if self.tabs_bar.advance(now) {
            window.request_animation_frame();
        }
        let theme = *cx.theme();
        div()
            .id("tabs-wrapper")
            .relative()
            .flex()
            .min_w_0()
            .flex_1()
            .h_full()
            // 先画中线。最窄宽度下保留工具命中区，分隔线仍使用编辑区的绝对坐标。
            .when(split, |el| {
                el.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom(px(-1.))
                        .left(px(rule_x))
                        .w(px(1.))
                        .bg(theme.borders.tab_divider),
                )
            })
            .child(self.render_tab_group(prepared_left, cx))
            .when_some(prepared_right, |el, group| {
                el.child(self.render_tab_group(group, cx))
            })
            .into_any_element()
    }

    fn layout_tab_group(
        &mut self,
        pane: PaneId,
        x: f32,
        width: f32,
        split: bool,
        window: &Window,
        cx: &App,
        now: Instant,
    ) -> TabGroup {
        let labels = self.tab_labels(pane, window, cx);
        let has_any_tabs = self.has_tabs();
        let mut content = 0.;
        let slots = labels
            .iter()
            .map(|label| {
                let slot = TabSlot {
                    id: label.id,
                    x: content,
                    width: label.width,
                };
                content += label.width + PILL_GAP;
                slot
            })
            .collect::<Vec<_>>();
        content = (content - PILL_GAP).max(0.);
        let incoming_w = self.tabs_bar.incoming_width_for(pane);
        let effective_content = if incoming_w > 0. {
            if slots.is_empty() {
                incoming_w
            } else {
                content + PILL_GAP + incoming_w
            }
        } else {
            content
        };
        let active = self.pane(pane).active().map(|tab| tab.id);
        let lead = if split && pane == PaneId::Right {
            SPLIT_RIGHT_LEAD
        } else {
            0.
        };
        let show_secondary_tools = split || has_any_tabs;
        let tools = if show_secondary_tools {
            TOOL_W * 3. + TOOL_SPACING
        } else {
            TOOL_W + 7.
        };
        let drag_min = if split { 8. } else { 24. };
        let max_rail = (width - lead - tools - drag_min).max(0.);
        let badge = (show_secondary_tools && content > max_rail).then(|| labels.len().to_string());
        let badge_w = badge
            .as_ref()
            .map_or(0., |count| 10. + count.len() as f32 * 6.);
        let rail_w = effective_content.min((max_rail - badge_w).max(0.));
        let bar = self.tabs_bar.bar_mut(pane);
        bar.trigger_right = x + lead + rail_w + 7. + TOOL_W * 2. + badge_w;
        bar.sync_track(slots, effective_content, rail_w, active, now);
        TabGroup {
            pane,
            width,
            lead,
            labels,
            badge,
            badge_w,
            show_secondary_tools,
        }
    }

    fn render_tab_group(&self, group: TabGroup, cx: &mut Context<Self>) -> AnyElement {
        let TabGroup {
            pane,
            width,
            lead,
            labels,
            badge,
            badge_w,
            show_secondary_tools,
        } = group;
        let theme = *cx.theme();
        let bar = self.tabs_bar.bar(pane);
        let owner = cx.entity().clone();
        let pane_key = pane_key(pane);
        let viewport = bar.viewport_bounds.clone();
        let mut track = div()
            .id(("tab-rail", pane_key))
            .relative()
            .h_full()
            .w(px(bar.viewport_w))
            .flex_shrink_0()
            .overflow_hidden()
            .child(
                canvas(move |bounds, _, _| viewport.set(bounds), |_, _, _, _| ())
                    .absolute()
                    .inset_0(),
            )
            .on_scroll_wheel(cx.listener(move |this, event: &ScrollWheelEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(35.));
                let amount = if delta.x.abs() >= delta.y.abs() {
                    delta.x
                } else {
                    delta.y
                };
                this.tabs_bar
                    .bar_mut(pane)
                    .scroll_by(-f32::from(amount), Instant::now());
                cx.stop_propagation();
                cx.notify();
            }));
        let active = self.pane(pane).active().map(|tab| tab.id);
        let drag = self.tabs_bar.drag;
        let drag_id = drag.tab().filter(|_| drag.dragging()).map(|tab| tab.id);
        let scroll = bar.scroll_x.value();

        // 跨分屏拖入或侧边栏拖入顶栏时，在目标让位空隙展示平滑滑移的柔和占位胶囊。
        let insert_alpha = bar.insert_alpha.value();
        if insert_alpha > 0.01 && bar.insert_w.value() > 4. {
            track = track.child(
                div()
                    .absolute()
                    .top(px(PILL_TOP))
                    .left(px(bar.insert_x.value() - scroll))
                    .h(px(PILL_H))
                    .w(px(bar.insert_w.value()))
                    .rounded_full()
                    .bg(fade(theme.accent.soft, insert_alpha * 0.9))
                    .border_1()
                    .border_color(fade(theme.accent.primary, insert_alpha * 0.55)),
            );
        }

        if let Some(active_id) = active
            && drag_id != Some(active_id)
            && bar.pill_w.value() > 0.
        {
            let dx = bar.shifts.get(&active_id).map_or(0., Tween::value);
            let enter_t = bar.enter.get(&active_id).map_or(1., Tween::value);
            track = track.child(
                div()
                    .absolute()
                    .top(px(PILL_TOP + (1. - enter_t) * 4.))
                    .left(px(bar.pill_x.value() + dx - scroll))
                    .h(px(PILL_H))
                    .w(px(bar.pill_w.value()))
                    .rounded_full()
                    .opacity(enter_t)
                    .bg(theme.surfaces.tab_active_bg),
            );
        }
        let mut inline_pill = None;
        for (index, (label, slot)) in labels.iter().zip(&bar.slots).enumerate() {
            let id = label.id;
            let drag_source = drag_id == Some(id);
            let hovered = bar.hovered_tab == Some(id);
            let dx = bar.shifts.get(&id).map_or(0., Tween::value);
            let mut x = slot.x + dx - scroll;
            let same_pane_inline = matches!(
                drag,
                TabDragPhase::BarDrag {
                    tab,
                    target_pane,
                    ..
                } if tab.id == id && target_pane == pane
            );
            let floating_elsewhere = drag_source && !same_pane_inline;
            if floating_elsewhere {
                // 已跨出源栏或进入分屏拖放区：源槽位已由相邻标签收口，不再留下残影。
                continue;
            }
            if let TabDragPhase::BarDrag { tab, pointer, .. } = drag
                && same_pane_inline
            {
                x = f32::from(pointer.x - bar.viewport_bounds.get().left()) - tab.grab_offset_x;
            }
            let separator = index
                .checked_sub(1)
                .and_then(|i| labels.get(i))
                .is_some_and(|prev| {
                    Some(id) != active
                        && Some(prev.id) != active
                        && !hovered
                        && bar.hovered_tab != Some(prev.id)
                        && !drag_source
                        && drag_id != Some(prev.id)
                });
            if separator {
                track = track.child(
                    div()
                        .absolute()
                        .top(px(PILL_TOP + 7.))
                        .left(px(x - 2.5))
                        .w(px(1.))
                        .h(px(14.))
                        .bg(theme.borders.tab_divider),
                );
            }
            let close_opacity = bar.close_fade.get(&id).map_or(0., Tween::value);
            let enter_t = bar.enter.get(&id).map_or(1., Tween::value);
            let pulse_t = bar.pulse.get(&id).map_or(0., Tween::value);
            let pill = render_pill(
                label,
                pane,
                x,
                Some(id) == active,
                hovered,
                close_opacity,
                enter_t,
                pulse_t,
                drag_source,
                same_pane_inline,
                bar,
                cx,
            );
            if same_pane_inline {
                inline_pill = Some(pill);
            } else {
                track = track.child(pill);
            }
        }
        track = track.children(inline_pill);
        let (has_left, has_right) = overflow_edges(scroll, bar.scroll_limit());
        for (is_left, visible) in [(true, has_left), (false, has_right)] {
            if visible {
                track = track.child(render_edge(is_left, bar.rail_hovered, pane, &owner, theme));
            }
        }
        let trigger = bar.trigger_bounds.clone();
        let list_open = matches!(self.tabs_bar.menu, Some(TabMenu::List(open)) if open == pane);
        let split = self.split.enabled;
        let (split_icon, split_tip) = match (split, pane) {
            (false, _) => (icons::SPLIT_HORIZONTAL, "开启左右分屏"),
            (true, PaneId::Left) => (icons::MERGE_RIGHT, "合并到右侧"),
            (true, PaneId::Right) => (icons::MERGE_LEFT, "合并到左侧"),
        };
        div()
            .id(("tab-group", pane_key))
            .relative()
            .flex()
            .items_center()
            .w(px(width))
            .h_full()
            .flex_shrink_0()
            .when(lead > 0., |el| el.pl(px(lead)))
            .child(track)
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .pl(px(5.))
                    .pr(px(2.))
                    .gap(px(2.))
                    .child(
                        tool_button(
                            ("tab-add", pane_key),
                            icons::PLUS,
                            "新建标签",
                            TOOL_W,
                            TOOL_ICON_SIZE,
                            cx,
                        )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.new_tab(pane, window, cx)
                            })),
                    )
                    .when(show_secondary_tools, |el| {
                        el.child(
                            tool_button(
                                ("tab-more", pane_key),
                                icons::CHEVRON_DOWN,
                                "更多标签",
                                TOOL_W + badge_w,
                                TOOL_ICON_SIZE,
                                cx,
                            )
                            .when(list_open, |el| el.bg(theme.accent.soft))
                            .when_some(badge, |el, count| {
                                el.child(
                                    div()
                                        .px(px(4.))
                                        .rounded_full()
                                        .bg(theme.accent.soft)
                                        .text_color(theme.accent.primary)
                                        .text_size(px(10.))
                                        .child(count),
                                )
                            })
                            .child(
                                canvas(move |bounds, _, _| trigger.set(bounds), |_, _, _, _| ())
                                    .absolute()
                                    .inset_0(),
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.tabs_bar.set_menu(TabMenu::List(pane));
                                    this.workspace_focus.focus(window);
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            tool_button(
                                ("tab-split", pane_key),
                                split_icon,
                                split_tip,
                                TOOL_W,
                                SPLIT_TOOL_ICON_SIZE,
                                cx,
                            )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if split {
                                        this.merge_pane_into_other(pane, window, cx);
                                    } else {
                                        this.toggle_split(window, cx);
                                    }
                                })),
                        )
                    }),
            )
            .child(drag_area(("tabs-drag-area", pane_key), &owner).flex_1())
            .into_any_element()
    }

    fn start_tab_drag(
        &mut self,
        pane: PaneId,
        id: TabId,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.modal {
            return;
        }
        let Some((_, orig_index)) = self.pane_of(id) else {
            return;
        };
        let bar = self.tabs_bar.bar(pane);
        let grab_offset_x = bar
            .tab_bounds
            .borrow()
            .get(&id)
            .map_or(0., |bounds| f32::from(event.position.x - bounds.left()));
        let width = bar
            .slots
            .get(orig_index)
            .map_or(110., |slot| slot.width);
        self.tabs_bar.close_menu();
        self.tabs_bar.ghost_y.set_target(PILL_TOP, Instant::now(), true);
        self.tabs_bar.drag = TabDragPhase::Pending(DragTab {
            pane,
            id,
            start: event.position,
            grab_offset_x,
            orig_index,
            width,
        });
        self.workspace_focus.focus(window);
        cx.notify();
    }

    /// 返回标签当前命中的编辑区分屏和预览矩形的横向位置。
    fn tab_split_drop_at(&self, pointer: Point<Pixels>) -> Option<(PaneId, f32, f32)> {
        let stage = self.split.stage_bounds.get();
        if pointer.y < stage.top() + px(8.) || !stage.contains(&pointer) {
            return None;
        }
        let width = f32::from(stage.size.width);
        let left = width
            * if self.split.enabled {
                self.split.ratio.value() / 100.
            } else {
                0.5
            };
        if pointer.x < stage.left() + px(left) {
            Some((PaneId::Left, 0., left))
        } else {
            Some((PaneId::Right, left, width - left))
        }
    }

    pub(super) fn handle_tab_move(
        &mut self,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let pointer = event.position;
        if self.tabs_bar.update_hover(pointer) {
            cx.notify();
        }
        let Some(tab) = self.tabs_bar.drag.tab() else {
            return false;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.tabs_bar.cancel_drag();
            cx.notify();
            return false;
        }
        if matches!(self.tabs_bar.drag, TabDragPhase::Pending(_))
            && f32::from(pointer.x - tab.start.x).hypot(f32::from(pointer.y - tab.start.y)) <= 4.
        {
            return true;
        }
        let now = Instant::now();
        if let Some((target_side, x, w)) = self.tab_split_drop_at(pointer) {
            let fresh = !matches!(self.tabs_bar.drag, TabDragPhase::SplitDrop { .. });
            self.tabs_bar.drop_x.set_target(x, now, fresh);
            self.tabs_bar.drop_w.set_target(w, now, fresh);
            self.tabs_bar.drop_alpha.set_target(1., now, false);
            self.tabs_bar
                .ghost_y
                .set_target(f32::from(pointer.y) - PILL_H * 0.5, now, false);
            self.tabs_bar.drag = TabDragPhase::SplitDrop {
                tab,
                pointer,
                target_side,
            };
        } else if let Some(target_pane) = self.tabs_bar.tab_bar_at(pointer, self.split.enabled) {
            let bar = self.tabs_bar.bar(target_pane);
            let rail_left = f32::from(bar.viewport_bounds.get().left());
            let x = f32::from(pointer.x) - rail_left;
            let target_index = if target_pane == tab.pane {
                inline_index(&bar.slots, tab, x, bar.scroll_x.value())
            } else {
                insert_index(&bar.slots, tab.width, x, bar.scroll_x.value(), tab.grab_offset_x)
            };
            self.tabs_bar.drop_alpha.set_target(0., now, false);
            self.tabs_bar.ghost_y.set_target(PILL_TOP, now, false);
            self.tabs_bar.drag = TabDragPhase::BarDrag {
                tab,
                target_pane,
                pointer,
                target_index,
            };
        } else {
            self.tabs_bar.drop_alpha.set_target(0., now, false);
            self.tabs_bar
                .ghost_y
                .set_target(f32::from(pointer.y) - PILL_H * 0.5, now, false);
            self.tabs_bar.drag = TabDragPhase::Outside { tab, pointer };
        }
        cx.notify();
        true
    }

    pub(super) fn finish_tab_drag(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let drag = std::mem::take(&mut self.tabs_bar.drag);
        self.tabs_bar.drop_alpha.set_target(0., Instant::now(), false);
        match drag {
            TabDragPhase::Idle => return false,
            TabDragPhase::Pending(tab) => {
                if self
                    .tabs_bar
                    .bar(tab.pane)
                    .tab_bounds
                    .borrow()
                    .get(&tab.id)
                    .is_some_and(|bounds| bounds.contains(&position))
                {
                    self.activate_tab(tab.id, window, cx);
                }
            }
            TabDragPhase::BarDrag {
                tab,
                target_pane,
                target_index,
                ..
            } => {
                if self.tabs_bar.tab_bar_at(position, self.split.enabled) == Some(target_pane) {
                    self.move_tab_to_pane(tab.id, target_pane, target_index, window, cx);
                }
                self.tabs_bar
                    .bar_mut(target_pane)
                    .insert_alpha
                    .set_target(0., Instant::now(), true);
            }
            TabDragPhase::SplitDrop {
                tab, target_side, ..
            } if self.tab_split_drop_at(position).map(|(side, _, _)| side) == Some(target_side)
                && self.can_move_tabs()
                && self.pane_of(tab.id).is_some() =>
            {
                if !self.split.enabled && target_side == PaneId::Left {
                    let neighbor = self
                        .left
                        .tabs
                        .get(tab.orig_index + 1)
                        .or_else(|| {
                            tab.orig_index
                                .checked_sub(1)
                                .and_then(|i| self.left.tabs.get(i))
                        })
                        .map(|tab| tab.id);
                    if let Some(neighbor) = neighbor {
                        self.move_tab_to_pane(neighbor, PaneId::Right, 0, window, cx);
                    } else {
                        // 唯一标签留在左侧，右侧补一个空白标签以完成分屏。
                        self.enable_split();
                        self.create_tab(PaneId::Right, window, cx);
                    }
                    self.activate_tab(tab.id, window, cx);
                } else if tab.pane != target_side {
                    self.move_tab_to_pane(
                        tab.id,
                        target_side,
                        self.pane(target_side).tabs.len(),
                        window,
                        cx,
                    );
                }
            }
            TabDragPhase::SplitDrop { .. } | TabDragPhase::Outside { .. } => {}
        }
        self.tabs_bar.left.shifts.clear();
        self.tabs_bar.right.shifts.clear();
        cx.notify();
        true
    }

    pub(super) fn handle_sidebar_drag_move(
        &mut self,
        event: &DragMoveEvent<DraggedEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pointer = event.event.position;
        // 指针移出当前 Pumice 窗口边界时，无缝交接给 Windows 原生 OLE 拖放（支持文件与文件夹）。
        if event.event.pressed_button == Some(MouseButton::Left)
            && crate::ui::external_drag::is_outside_viewport(pointer, window.viewport_size())
        {
            let path = event.drag(cx).path.clone();
            self.begin_external_file_drag(path, window, cx);
            return;
        }
        let drag = event.drag(cx);
        if drag.is_dir || !drag.editable {
            if self.tabs_bar.clear_sidebar_drop() {
                cx.notify();
            }
            return;
        }
        let sb_bounds = self.sidebar.read(cx).state.sidebar_bounds.get();
        if self.sidebar.read(cx).visible && sb_bounds.contains(&pointer) {
            if self.tabs_bar.clear_sidebar_drop() {
                cx.notify();
            }
            return;
        }
        let now = Instant::now();
        let stage = self.split.stage_bounds.get();
        let theme = *cx.theme();
        let pill_width = pill_width_for_name(drag.name.clone().into(), false, window, theme);
        let wrapper_left = self.tabs_bar.wrapper_left;
        let wrapper_right = wrapper_left + self.tabs_bar.wrapper_width;

        if pointer.y < stage.top() + px(8.)
            && f32::from(pointer.x) >= wrapper_left
            && f32::from(pointer.x) <= wrapper_right
        {
            let pane = if self.split.enabled {
                if f32::from(pointer.x) < self.tabs_bar.split_rule_x {
                    PaneId::Left
                } else {
                    PaneId::Right
                }
            } else {
                PaneId::Left
            };
            let bar = self.tabs_bar.bar(pane);
            let rail_left = if f32::from(bar.viewport_bounds.get().size.width) > 0. {
                f32::from(bar.viewport_bounds.get().left())
            } else if pane == PaneId::Right && self.split.enabled {
                self.tabs_bar.split_rule_x + SPLIT_RIGHT_LEAD
            } else {
                wrapper_left
            };
            let rel_x = f32::from(pointer.x) - rail_left;
            let index = insert_index(&bar.slots, pill_width, rel_x, bar.scroll_x.value(), pill_width * 0.5);
            self.tabs_bar.drop_alpha.set_target(0., now, false);
            self.tabs_bar.sidebar_drop = Some(SidebarDropPreview {
                path: drag.path.clone(),
                pill_width,
                pointer,
                target: SidebarDropTarget::TabBar { pane, index },
            });
            cx.notify();
        } else if stage.contains(&pointer) {
            let width = f32::from(stage.size.width);
            let rel_x = f32::from(pointer.x - stage.left());
            let left_w = width * self.split.ratio.value() / 100.;
            let (zone, x, w) =
                classify_stage_drop_zone(rel_x, width, self.split.enabled, left_w, self.has_tabs());
            let fresh = !matches!(
                self.tabs_bar.sidebar_drop.as_ref().map(|p| &p.target),
                Some(SidebarDropTarget::Stage { .. })
            );
            self.tabs_bar.drop_x.set_target(x, now, fresh);
            self.tabs_bar.drop_w.set_target(w, now, fresh);
            self.tabs_bar.drop_alpha.set_target(1., now, false);
            self.tabs_bar.sidebar_drop = Some(SidebarDropPreview {
                path: drag.path.clone(),
                pill_width,
                pointer,
                target: SidebarDropTarget::Stage { zone },
            });
            cx.notify();
        } else if self.tabs_bar.clear_sidebar_drop() {
            cx.notify();
        }
    }

    pub(super) fn handle_sidebar_drop(
        &mut self,
        drag: &DraggedEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let preview = self.tabs_bar.sidebar_drop.take();
        self.tabs_bar.drop_alpha.set_target(0., Instant::now(), false);
        self.tabs_bar.left.shifts.clear();
        self.tabs_bar.right.shifts.clear();
        self.tabs_bar.left.insert_alpha.set_target(0., Instant::now(), true);
        self.tabs_bar.right.insert_alpha.set_target(0., Instant::now(), true);
        if drag.is_dir || !drag.editable {
            cx.notify();
            return;
        }
        let Some(preview) = preview else {
            cx.notify();
            return;
        };
        let path = if preview.path == drag.path {
            preview.path
        } else {
            drag.path.clone()
        };
        match preview.target {
            SidebarDropTarget::TabBar { pane, index } => {
                self.open_or_move_file_to_pane_at(path, pane, index, window, cx);
            }
            SidebarDropTarget::Stage { zone } => {
                self.open_or_move_file_to_stage_zone(path, zone, window, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn render_split_drop_zone(&self, cx: &App) -> Option<AnyElement> {
        let alpha = self.tabs_bar.drop_alpha.value();
        let active = matches!(self.tabs_bar.drag, TabDragPhase::SplitDrop { .. })
            || matches!(
                self.tabs_bar.sidebar_drop.as_ref().map(|p| &p.target),
                Some(SidebarDropTarget::Stage { .. })
            );
        if !active && alpha <= 0.01 {
            return None;
        }
        let theme = *cx.theme();
        Some(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(self.tabs_bar.drop_x.value()))
                .w(px(self.tabs_bar.drop_w.value()))
                .opacity(alpha)
                .bg(theme.states.drop_zone_bg)
                .border_1()
                .border_color(fade(theme.accent.primary, 0.35))
                .into_any_element(),
        )
    }

    pub(super) fn render_drag_ghost(&self, cx: &App) -> Option<AnyElement> {
        let (tab, pointer) = match self.tabs_bar.drag {
            TabDragPhase::SplitDrop { tab, pointer, .. }
            | TabDragPhase::Outside { tab, pointer } => (tab, pointer),
            TabDragPhase::BarDrag {
                tab,
                target_pane,
                pointer,
                ..
            } if target_pane != tab.pane => (tab, pointer),
            _ => return None,
        };
        let document = self.tab_by_id(tab.id)?;
        let theme = *cx.theme();
        let top = self.tabs_bar.ghost_y.value();
        Some(
            div()
                .absolute()
                .left(pointer.x - px(tab.grab_offset_x))
                .top(px(top))
                .h(px(PILL_H))
                .px(px(PAD_LEFT))
                .flex()
                .items_center()
                .gap(px(PART_GAP))
                .rounded_full()
                .bg(theme.surfaces.tab_active_bg)
                .border_1()
                .border_color(fade(theme.accent.primary, 0.45))
                .shadow(theme.shadow_card())
                .text_size(px(TAB_FONT))
                .text_color(theme.text.primary)
                .whitespace_nowrap()
                .opacity(0.95)
                .child(icons::icon(icons::FILE, FILE_ICON, theme.accent.primary))
                .child(document.doc.display_name())
                .into_any_element(),
        )
    }
}

struct TabGroup {
    pane: PaneId,
    width: f32,
    lead: f32,
    labels: Vec<TabLabel>,
    badge: Option<String>,
    badge_w: f32,
    show_secondary_tools: bool,
}

fn tool_button(
    id: impl Into<ElementId>,
    icon: &'static str,
    tip: &str,
    width: f32,
    icon_size: f32,
    cx: &mut App,
) -> Stateful<Div> {
    let id = id.into();
    let theme = *cx.theme();
    attach_anchored_tooltip(
        div()
            .id(id.clone())
            .relative()
            .w(px(width))
            .h(px(TOOL_W))
            .flex_shrink_0()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(3.))
            .cursor(CursorStyle::PointingHand)
            .text_color(theme.text.secondary)
            .hover(move |s| s.bg(theme.states.tab_hover).text_color(theme.text.primary))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(icons::inherit(icon, icon_size)),
        id,
        SharedString::from(tip.to_owned()),
        cx,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_pill(
    label: &TabLabel,
    pane: PaneId,
    x: f32,
    active: bool,
    hovered: bool,
    close_opacity: f32,
    enter_t: f32,
    pulse_t: f32,
    drag_source: bool,
    inline: bool,
    bar: &PaneBarAnim,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let id = label.id;
    let theme = *cx.theme();
    let element_id = ElementId::from(("tab-pill", id.0));
    let bounds = bar.tab_bounds.clone();
    let pill = div()
        .id(element_id.clone())
        .absolute()
        .top(px(PILL_TOP + (1. - enter_t) * 4.))
        .left(px(x))
        .w(px(label.width))
        .h(px(PILL_H))
        .pl(px(PAD_LEFT))
        .pr(px(PAD_RIGHT))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(PART_GAP))
        .rounded_full()
        .whitespace_nowrap()
        .text_size(px(TAB_FONT))
        .opacity(enter_t)
        .text_color(if active || hovered {
            theme.text.primary
        } else {
            theme.text.secondary
        })
        .when(inline, |el| {
            el.bg(theme.surfaces.tab_active_bg)
                .shadow(theme.shadow_card())
                .cursor(CursorStyle::ClosedHand)
        })
        .when(hovered && !active && !drag_source, |el| {
            el.bg(theme.states.tab_hover)
        })
        .when(pulse_t > 0.01, |el| {
            el.bg(fade(theme.accent.soft, pulse_t))
                .border_1()
                .border_color(fade(theme.accent.primary, pulse_t * 0.65))
        })
        .child(
            canvas(
                move |rect, _, _| {
                    bounds.borrow_mut().insert(id, rect);
                },
                |_, _, _, _| (),
            )
            .absolute()
            .inset_0(),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.start_tab_drag(pane, id, event, window, cx);
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(move |this, _, window, cx| {
                this.start_close(CloseSequence::CloseTab(id), window, cx);
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.tabs_bar.set_menu(TabMenu::Context {
                    pane,
                    tab: id,
                    at: event.position,
                });
                this.workspace_focus.focus(window);
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .child(icons::icon(
            icons::FILE,
            FILE_ICON,
            if active {
                theme.accent.primary
            } else {
                theme.text.muted
            },
        ))
        .child(div().flex_shrink_0().child(label.name.clone()))
        .when(label.dirty, |el| el.child(dirty_dot(theme)))
        .child(close_slot(
            id,
            hovered && !drag_source,
            close_opacity,
            "tab-close",
            cx,
        ));
    attach_anchored_tooltip(pill, element_id, label.tooltip.clone(), cx).into_any_element()
}

fn close_slot(
    id: TabId,
    clickable: bool,
    alpha: f32,
    key: &'static str,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let theme = *cx.theme();
    div()
        .id((key, id.0))
        .size(px(CLOSE_SIDE))
        .flex_shrink_0()
        .rounded_full()
        .opacity(alpha)
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme.text.muted)
        .when(clickable, |el| {
            el.cursor(CursorStyle::PointingHand)
                .hover(move |s| s.bg(theme.states.active).text_color(theme.text.primary))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.start_close(CloseSequence::CloseTab(id), window, cx);
                }))
        })
        .child(icons::inherit(icons::CLOSE, 11.))
        .into_any_element()
}

fn render_edge(
    left: bool,
    hovered: bool,
    pane: PaneId,
    owner: &Entity<Workspace>,
    theme: Theme,
) -> AnyElement {
    let side = usize::from(!left);
    let owner = owner.clone();
    let color = theme.surfaces.titlebar_bg;
    let gradient = linear_gradient(
        if left { 90. } else { 270. },
        linear_color_stop(color, 0.18),
        linear_color_stop(fade(color, 0.), 1.),
    );
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .w(px(OVERFLOW_FADE))
        .bg(gradient)
        .map(|el| if left { el.left_0() } else { el.right_0() })
        .when(hovered, |el| {
            el.child(
                div()
                    .id(("tab-scroll-arrow", side))
                    .absolute()
                    .top(px(9.))
                    .map(|el| {
                        if left {
                            el.left(px(2.))
                        } else {
                            el.right(px(2.))
                        }
                    })
                    .size(px(22.))
                    .rounded_full()
                    .bg(theme.surfaces.tab_active_bg)
                    .text_color(theme.text.secondary)
                    .hover(move |s| s.text_color(theme.accent.primary))
                    .cursor(CursorStyle::PointingHand)
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        owner.update(cx, |this, cx| {
                            let bar = this.tabs_bar.bar_mut(pane);
                            bar.scroll_by(
                                bar.viewport_w.max(80.) * if left { -0.75 } else { 0.75 },
                                Instant::now(),
                            );
                            cx.notify();
                        });
                    })
                    .child(icons::inherit(
                        if left {
                            icons::CHEVRON_LEFT
                        } else {
                            icons::CHEVRON_RIGHT
                        },
                        12.,
                    )),
            )
        })
        .into_any_element()
}

impl Workspace {
    pub(super) fn render_tab_menu(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.tabs_bar.menu?;
        if matches!(menu, TabMenu::Context { tab, .. } if self.tab_by_id(tab).is_none()) {
            self.tabs_bar.close_menu();
            return None;
        }
        let viewport = window.viewport_size();
        let (top, content) = match menu {
            TabMenu::List(pane) => (BAR_H, self.render_tab_list(pane, window, cx)),
            TabMenu::Context { pane, tab, at } => {
                (0., self.render_tab_context(pane, tab, at, viewport, cx))
            }
        };
        let mouse_dismiss = cx.listener(|this, _: &MouseDownEvent, _, cx| {
            this.tabs_bar.close_menu();
            cx.stop_propagation();
            cx.notify();
        });
        Some(
            div()
                .id("tab-menu-dismiss")
                .absolute()
                .top(px(top))
                .left_0()
                .right_0()
                .bottom_0()
                .occlude()
                .on_mouse_down(MouseButton::Left, mouse_dismiss)
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        this.tabs_bar.close_menu();
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .child(content)
                .into_any_element(),
        )
    }

    fn render_tab_list(&self, pane: PaneId, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = *cx.theme();
        let viewport = window.viewport_size();
        let bar = self.tabs_bar.bar(pane);
        let labels = self.tab_labels(pane, window, cx);
        let inner_w = labels.iter().map(|label| label.width).fold(160., f32::max);
        let max_w = (f32::from(viewport.width) - 12.).max(1.);
        let width = (inner_w + 10.).min(max_w);
        let max_height = (f32::from(viewport.height) - BAR_H - 10.).clamp(20., 400.);
        let trigger = bar.trigger_bounds.get();
        let measured = trigger.size.width > px(0.);
        let right = if (f32::from(trigger.right()) - bar.trigger_right).abs() < 1. {
            f32::from(trigger.right())
        } else {
            bar.trigger_right
        };
        let x = (right - width).clamp(6., (max_w + 6. - width).max(6.));
        let y = if measured {
            f32::from(trigger.bottom()) - BAR_H
        } else {
            (TOOL_W - BAR_H) * 0.5
        };
        let active = self.pane(pane).active().map(|tab| tab.id);
        let inner = div()
            .id("tab-list-scroll")
            .w(px(width - 10.))
            .max_h(px(max_height))
            .overflow_scroll()
            .flex()
            .flex_col()
            .children(labels.into_iter().map(|label| {
                let id = label.id;
                let hovered = self.tabs_bar.list_hovered == Some(id);
                div()
                    .id(("tab-list-item", id.0))
                    .w(px(inner_w))
                    .min_h(px(30.))
                    .flex_shrink_0()
                    .px(px(8.))
                    .rounded(px(5.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .whitespace_nowrap()
                    .text_size(px(TAB_FONT))
                    .text_color(theme.text.primary)
                    .cursor(CursorStyle::PointingHand)
                    .when(Some(id) == active, |el| el.bg(theme.accent.soft))
                    .hover(move |s| s.bg(theme.states.tab_hover))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.tabs_bar.list_hovered = Some(id);
                        } else if this.tabs_bar.list_hovered == Some(id) {
                            this.tabs_bar.list_hovered = None;
                        }
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.start_close(CloseSequence::CloseTab(id), window, cx);
                        }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.tabs_bar.close_menu();
                        this.activate_tab(id, window, cx);
                        cx.notify();
                    }))
                    .child(div().flex_1().child(label.name))
                    .when(label.dirty, |el| el.child(dirty_dot(theme)))
                    .child(close_slot(
                        id,
                        hovered,
                        if hovered { 1. } else { 0. },
                        "tab-list-close",
                        cx,
                    ))
            }));
        div()
            .absolute()
            .left(px(x))
            .top(px(y))
            .child(
                MenuSurface::new(("tab-list", pane_key(pane)))
                    .width(width)
                    .child(inner),
            )
            .into_any_element()
    }

    fn render_tab_context(
        &self,
        pane: PaneId,
        tab: TabId,
        at: Point<Pixels>,
        viewport: Size<Pixels>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let split = self.split.enabled;
        let already_alone = self.pane(pane).tabs.len() <= 1;
        let width = 196.;
        let height = if split { 170. } else { 138. };
        let left = f32::from(at.x).clamp(6., (f32::from(viewport.width) - width - 6.).max(6.));
        let top = f32::from(at.y).clamp(6., (f32::from(viewport.height) - height - 6.).max(6.));
        let mut menu = MenuSurface::new("tab-context")
            .width(width)
            .child(
                MenuItem::new(
                    "tab-context-move",
                    if split {
                        "移动到另一分屏"
                    } else {
                        "在右侧分屏打开"
                    },
                )
                .leading_icon(icons::SPLIT_HORIZONTAL)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.tabs_bar.close_menu();
                    let target = pane.other();
                    this.move_tab_to_pane(tab, target, this.pane(target).tabs.len(), window, cx);
                })),
            )
            .child(
                MenuItem::new("tab-context-close", "关闭标签")
                    .leading_icon(icons::CLOSE)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.tabs_bar.close_menu();
                        this.start_close(CloseSequence::CloseTab(tab), window, cx);
                    })),
            )
            .child(
                MenuItem::new("tab-context-others", "关闭本栏其他标签")
                    .disabled(already_alone)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.tabs_bar.close_menu();
                        this.start_close(
                            CloseSequence::CloseOthers { pane, keep: tab },
                            window,
                            cx,
                        );
                    })),
            );
        if split {
            let icon = if pane == PaneId::Left {
                icons::MERGE_RIGHT
            } else {
                icons::MERGE_LEFT
            };
            menu = menu.child(
                MenuItem::new("tab-context-merge", "合并本栏到另一侧")
                    .leading_icon(icon)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.tabs_bar.close_menu();
                        this.merge_pane_into_other(pane, window, cx);
                    })),
            );
        }
        menu = menu.child(
            MenuItem::new("tab-context-copy", "复制文件名")
                .leading_icon(icons::COPY)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.tabs_bar.close_menu();
                    if let Some(tab) = this.tab_by_id(tab) {
                        cx.write_to_clipboard(ClipboardItem::new_string(tab.doc.display_name()));
                    }
                    cx.notify();
                })),
        );
        div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .child(menu)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px, size};

    use super::{
        BarDragEffect, DragTab, LEFT_CONTROLS_W, PaneId, StageDropZone, TabId, TabSlot,
        TabsBarState, WINDOW_CONTROLS_W, classify_stage_drop_zone, inline_index, insert_index,
        overflow_edges, slot_shift, split_bar_layout, title_spacer_width, visible_scroll,
    };

    #[test]
    fn tab_bar_drop_requires_a_visible_rail_under_the_pointer() {
        let bars = TabsBarState::default();
        bars.left.viewport_bounds.set(Bounds::new(
            point(px(200.), px(5.)),
            size(px(180.), px(35.)),
        ));
        bars.right.viewport_bounds.set(Bounds::new(
            point(px(400.), px(5.)),
            size(px(180.), px(35.)),
        ));

        // 左侧栏、轨道间隙与轨道下方均不接受标签投放。
        assert_eq!(bars.tab_bar_at(point(px(100.), px(225.)), true), None);
        assert_eq!(bars.tab_bar_at(point(px(390.), px(20.)), true), None);
        assert_eq!(bars.tab_bar_at(point(px(300.), px(50.)), true), None);
        assert_eq!(
            bars.tab_bar_at(point(px(300.), px(20.)), true),
            Some(PaneId::Left)
        );
        assert_eq!(
            bars.tab_bar_at(point(px(500.), px(20.)), true),
            Some(PaneId::Right)
        );
        assert_eq!(bars.tab_bar_at(point(px(500.), px(20.)), false), None);
    }

    #[test]
    fn divider_uses_editor_coordinates_even_with_system_controls() {
        for sidebar in [0., 125., 268.] {
            let viewport = 1200.;
            let wrapper_x = LEFT_CONTROLS_W + title_spacer_width(sidebar);
            let width = viewport - wrapper_x - WINDOW_CONTROLS_W;
            for ratio in [0.26, 0.5, 0.74] {
                let divider = sidebar + (viewport - sidebar) * ratio;
                let (left, rule) = split_bar_layout(divider, wrapper_x, width, 91.);
                assert!((wrapper_x + rule - divider).abs() < 0.01);
                assert_eq!(rule, left);
            }
        }
        let sidebar = 268.;
        let wrapper_x = sidebar;
        let width = 720. - wrapper_x - WINDOW_CONTROLS_W;
        let divider = sidebar + (720. - sidebar) * 0.74;
        let (left, rule) = split_bar_layout(divider, wrapper_x, width, 91.);
        assert_eq!(width - left, 91.);
        assert!((wrapper_x + rule - divider).abs() < 0.01);
    }

    #[test]
    fn variable_width_reorder_uses_dragged_center_and_scroll_offset() {
        let slots = [
            TabSlot {
                id: TabId(1),
                x: 0.,
                width: 50.,
            },
            TabSlot {
                id: TabId(2),
                x: 54.,
                width: 125.,
            },
            TabSlot {
                id: TabId(3),
                x: 183.,
                width: 65.,
            },
        ];
        let tab = DragTab {
            pane: PaneId::Left,
            id: TabId(1),
            orig_index: 0,
            start: point(px(0.), px(0.)),
            grab_offset_x: 25.,
            width: 50.,
        };
        assert_eq!(inline_index(&slots, tab, 116., 0.), 0);
        assert_eq!(inline_index(&slots, tab, 117., 0.), 1);
        assert_eq!(inline_index(&slots, tab, 165., 60.), 2);
    }

    #[test]
    fn cross_pane_insert_index_and_slot_shifts_handle_leaving_and_entering() {
        let slots = [
            TabSlot {
                id: TabId(10),
                x: 0.,
                width: 80.,
            },
            TabSlot {
                id: TabId(11),
                x: 84.,
                width: 100.,
            },
            TabSlot {
                id: TabId(12),
                x: 188.,
                width: 70.,
            },
        ];
        // 指针中点分别落在第 0、1、2、3 槽位。
        assert_eq!(insert_index(&slots, 90., 20., 0., 45.), 0);
        assert_eq!(insert_index(&slots, 90., 45., 0., 45.), 1);
        assert_eq!(insert_index(&slots, 90., 140., 0., 45.), 2);
        assert_eq!(insert_index(&slots, 90., 240., 0., 45.), 3);
        assert_eq!(insert_index(&slots, 90., 140., 100., 45.), 3);

        // 源栏收口：原索引之后的胶囊左移。
        let leaving = BarDragEffect::Leaving {
            from: 1,
            distance: 94.,
        };
        assert_eq!(slot_shift(0, leaving), 0.);
        assert_eq!(slot_shift(1, leaving), 0.);
        assert_eq!(slot_shift(2, leaving), -94.);

        // 目标栏让位：目标索引及之后的胶囊右移。
        let entering = BarDragEffect::Entering {
            to: 1,
            width: 90.,
            distance: 94.,
        };
        assert_eq!(slot_shift(0, entering), 0.);
        assert_eq!(slot_shift(1, entering), 94.);
        assert_eq!(slot_shift(2, entering), 94.);
    }

    #[test]
    fn stage_drop_zone_splits_edges_in_single_pane_and_halves_in_split_mode() {
        // 0 标签时任意位置均为整区打开。
        assert_eq!(
            classify_stage_drop_zone(10., 1000., false, 500., false),
            (StageDropZone::Full, 0., 1000.)
        );
        // 单栏三区：左 28% 分左，中间 44% 整区，右 28% 分右。
        assert_eq!(
            classify_stage_drop_zone(200., 1000., false, 500., true),
            (StageDropZone::SplitLeft, 0., 500.)
        );
        assert_eq!(
            classify_stage_drop_zone(500., 1000., false, 500., true),
            (StageDropZone::Full, 0., 1000.)
        );
        assert_eq!(
            classify_stage_drop_zone(800., 1000., false, 500., true),
            (StageDropZone::SplitRight, 500., 500.)
        );
        // 双栏模式按实际分屏宽度划分左右半区。
        assert_eq!(
            classify_stage_drop_zone(350., 1000., true, 400., true),
            (StageDropZone::Pane(PaneId::Left), 0., 400.)
        );
        assert_eq!(
            classify_stage_drop_zone(450., 1000., true, 400., true),
            (StageDropZone::Pane(PaneId::Right), 400., 600.)
        );
    }

    #[test]
    fn scrolling_reveals_tabs_and_tracks_both_edges() {
        let tab = TabSlot {
            id: TabId(1),
            x: 150.,
            width: 70.,
        };
        assert_eq!(visible_scroll(tab, 120., 0., 190.), 100.);
        assert_eq!(visible_scroll(tab, 120., 110., 190.), 110.);
        assert_eq!(visible_scroll(tab, 120., 170., 190.), 150.);
        assert_eq!(
            visible_scroll(TabSlot { width: 180., ..tab }, 120., 0., 220.),
            150.
        );
        assert_eq!(overflow_edges(0., 190.), (false, true));
        assert_eq!(overflow_edges(90., 190.), (true, true));
        assert_eq!(overflow_edges(190., 190.), (true, false));
    }
}
