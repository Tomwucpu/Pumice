//! 标题栏胶囊、横向滚动、分栏拖放与标签菜单。

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::Instant,
};

use gpui::{prelude::*, *};

use super::{
    Workspace,
    files::{CloseSequence, PaneId, TabId},
    titlebar::{LEFT_CONTROLS_W, WINDOW_CONTROLS_W, drag_area, title_spacer_width},
};
use crate::ui::{
    MenuItem, MenuSurface,
    anim::{self, Tween},
    icons,
    theme::{ActiveTheme, Theme, fade, metrics},
    tooltip::attach_anchored_tooltip,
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
const TOOL_W: f32 = 24.;
const TOOL_SPACING: f32 = 11.;
const OVERFLOW_FADE: f32 = 32.;
const AUTO_SCROLL_EDGE: f32 = 36.;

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
        active: TabId,
        now: Instant,
    ) {
        let geometry_changed = (self.viewport_w - viewport).abs() > 0.01;
        let active_changed = self.active != Some(active);
        let initial = self.active.is_none();
        let previous_slot = self.slots.iter().find(|slot| slot.id == active).copied();
        self.slots = slots;
        self.tab_bounds
            .borrow_mut()
            .retain(|id, _| self.slots.iter().any(|slot| slot.id == *id));
        self.track_content_w = width;
        self.viewport_w = viewport;
        self.active = Some(active);
        self.close_fade
            .retain(|id, _| self.slots.iter().any(|slot| slot.id == *id));
        self.shifts
            .retain(|id, _| self.slots.iter().any(|slot| slot.id == *id));
        if self.scroll_x.target() > self.scroll_limit() {
            self.scroll_to(self.scroll_x.target(), now, geometry_changed);
        }
        if let Some(slot) = self.slots.iter().find(|slot| slot.id == active).copied() {
            let instant = initial || geometry_changed && !active_changed;
            if active_changed || geometry_changed || previous_slot != Some(slot) {
                let scroll =
                    visible_scroll(slot, viewport, self.scroll_x.target(), self.scroll_limit());
                self.scroll_to(scroll, now, instant);
            }
            self.pill_x.set_target(slot.x, now, instant);
            self.pill_w.set_target(slot.width, now, instant);
        }
    }

    fn animate(&mut self, inline: Option<(TabId, usize, usize)>, now: Instant) -> bool {
        let mut running =
            self.scroll_x.advance(now) | self.pill_x.advance(now) | self.pill_w.advance(now);
        let distance = inline
            .and_then(|(id, _, _)| self.slots.iter().find(|slot| slot.id == id))
            .map_or(0., |slot| slot.width + PILL_GAP);
        for (index, slot) in self.slots.iter().enumerate() {
            let dx = match inline {
                Some((_, from, to)) if from < index && index <= to => -distance,
                Some((_, from, to)) if to <= index && index < from => distance,
                _ => 0.,
            };
            if dx != 0. || self.shifts.contains_key(&slot.id) {
                let shift = self
                    .shifts
                    .entry(slot.id)
                    .or_insert_with(|| Tween::settled(0., anim::TAB_REORDER));
                shift.set_target(dx, now, false);
                running |= shift.advance(now);
            }
            let hovered = self.hovered_tab == Some(slot.id) && inline.is_none();
            if hovered || self.close_fade.contains_key(&slot.id) {
                let opacity = self
                    .close_fade
                    .entry(slot.id)
                    .or_insert_with(|| Tween::settled(0., anim::HOVER));
                opacity.set_target(if hovered { 1. } else { 0. }, now, false);
                running |= opacity.advance(now);
            }
        }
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
}

#[derive(Clone, Copy, Default)]
enum TabDragPhase {
    #[default]
    Idle,
    Pending(DragTab),
    InlineDrag {
        tab: DragTab,
        pointer: Point<Pixels>,
        target_index: usize,
    },
    SplitDrop {
        tab: DragTab,
        pointer: Point<Pixels>,
        target_side: PaneId,
    },
}

impl TabDragPhase {
    fn tab(self) -> Option<DragTab> {
        match self {
            Self::Idle => None,
            Self::Pending(tab) | Self::InlineDrag { tab, .. } | Self::SplitDrop { tab, .. } => {
                Some(tab)
            }
        }
    }

    fn dragging(self) -> bool {
        matches!(self, Self::InlineDrag { .. } | Self::SplitDrop { .. })
    }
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
    menu: Option<TabMenu>,
    list_hovered: Option<TabId>,
    drop_x: Tween,
    drop_w: Tween,
    last_frame: Option<Instant>,
}

impl Default for TabsBarState {
    fn default() -> Self {
        Self {
            left: PaneBarAnim::default(),
            right: PaneBarAnim::default(),
            drag: TabDragPhase::Idle,
            menu: None,
            list_hovered: None,
            drop_x: Tween::settled(0., anim::SPLIT_DROP),
            drop_w: Tween::settled(0., anim::SPLIT_DROP),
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

    pub fn cancel_drag(&mut self) -> bool {
        std::mem::take(&mut self.drag).tab().is_some()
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
        let interactive = !self.drag.dragging();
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

    fn advance(&mut self, now: Instant) -> bool {
        let dt = self
            .last_frame
            .replace(now)
            .map_or(0., |last| (now - last).as_secs_f32().min(0.034));
        let mut auto_scroll = false;
        if let TabDragPhase::InlineDrag { tab, pointer, .. } = self.drag {
            let bar = self.bar_mut(tab.pane);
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
                    let target_index = inline_index(&bar.slots, tab, x, next);
                    self.drag = TabDragPhase::InlineDrag {
                        tab,
                        pointer,
                        target_index,
                    };
                }
            }
        }
        let inline = |pane| match self.drag {
            TabDragPhase::InlineDrag {
                tab, target_index, ..
            } if tab.pane == pane => Some((tab.id, tab.orig_index, target_index)),
            _ => None,
        };
        auto_scroll
            | self.left.animate(inline(PaneId::Left), now)
            | self.right.animate(inline(PaneId::Right), now)
            | self.drop_x.advance(now)
            | self.drop_w.advance(now)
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
    let width = slots.get(tab.orig_index).map_or(0., |slot| slot.width);
    let center = rail_x + scroll - tab.grab_offset_x + width * 0.5;
    slots
        .iter()
        .filter(|slot| slot.id != tab.id && center > slot.x + slot.width * 0.5)
        .count()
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

impl Workspace {
    fn tab_labels(&self, pane: PaneId, window: &Window, cx: &App) -> Vec<TabLabel> {
        let theme = *cx.theme();
        self.pane(pane)
            .tabs
            .iter()
            .map(|tab| {
                let name = SharedString::from(tab.doc.display_name());
                let dirty = tab.editor.read(cx).editor.doc.is_dirty();
                let width = label_width(name.clone(), window, theme)
                    + PAD_LEFT
                    + PAD_RIGHT
                    + FILE_ICON
                    + CLOSE_SIDE
                    + PART_GAP * 2.
                    + if dirty { DIRTY_DOT + PART_GAP } else { 0. };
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
            split_bar_layout(divider_x, wrapper_x, width, TOOL_W * 3. + TOOL_SPACING + 8.)
        } else {
            (width, 0.)
        };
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
                        .top(px(5.))
                        .bottom(px(5.))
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
        let active = self.pane(pane).active_id;
        let tools = TOOL_W * 3. + TOOL_SPACING;
        let drag_min = if split { 8. } else { 24. };
        let max_rail = (width - tools - drag_min).max(0.);
        let badge = (content > max_rail).then(|| labels.len().to_string());
        let badge_w = badge
            .as_ref()
            .map_or(0., |count| 10. + count.len() as f32 * 6.);
        let rail_w = content.min((max_rail - badge_w).max(0.));
        let bar = self.tabs_bar.bar_mut(pane);
        bar.trigger_right = x + rail_w + 7. + TOOL_W * 2. + badge_w;
        bar.sync_track(slots, content, rail_w, active, now);
        TabGroup {
            pane,
            width,
            labels,
            badge,
            badge_w,
        }
    }

    fn render_tab_group(&self, group: TabGroup, cx: &mut Context<Self>) -> AnyElement {
        let TabGroup {
            pane,
            width,
            labels,
            badge,
            badge_w,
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
        let active = self.pane(pane).active_id;
        let drag = self.tabs_bar.drag;
        let drag_id = drag.tab().filter(|_| drag.dragging()).map(|tab| tab.id);
        let scroll = bar.scroll_x.value();
        if drag_id != Some(active) && bar.pill_w.value() > 0. {
            let dx = bar.shifts.get(&active).map_or(0., Tween::value);
            track = track.child(
                div()
                    .absolute()
                    .top(px(PILL_TOP))
                    .left(px(bar.pill_x.value() + dx - scroll))
                    .h(px(PILL_H))
                    .w(px(bar.pill_w.value()))
                    .rounded_full()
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
            let inline = matches!(drag, TabDragPhase::InlineDrag { tab, .. } if tab.id == id);
            if let TabDragPhase::InlineDrag { tab, pointer, .. } = drag
                && inline
            {
                x = f32::from(pointer.x - bar.viewport_bounds.get().left()) - tab.grab_offset_x;
            }
            let separator = index
                .checked_sub(1)
                .and_then(|i| labels.get(i))
                .is_some_and(|prev| {
                    id != active
                        && prev.id != active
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
            let opacity = bar.close_fade.get(&id).map_or(0., Tween::value);
            let pill = render_pill(
                label,
                pane,
                x,
                id == active,
                hovered,
                opacity,
                drag_source,
                inline,
                bar,
                cx,
            );
            if inline {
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
                        tool_button(("tab-add", pane_key), icons::PLUS, "新建标签", TOOL_W, cx)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.new_tab(pane, window, cx)
                            })),
                    )
                    .child(
                        tool_button(
                            ("tab-more", pane_key),
                            icons::CHEVRON_DOWN,
                            "更多标签",
                            TOOL_W + badge_w,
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
                        tool_button(("tab-split", pane_key), split_icon, split_tip, TOOL_W, cx)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if split {
                                    this.merge_pane_into_other(pane, window, cx);
                                } else {
                                    this.toggle_split(window, cx);
                                }
                            })),
                    ),
            )
            .child(drag_area(("tabs-drag-area", pane_key), &owner).flex_1())
            .when(split && self.split.focused == pane, |el| {
                el.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(px(2.))
                        .bg(fade(theme.accent.primary, 0.72)),
                )
            })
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
        self.tabs_bar.close_menu();
        self.tabs_bar.drag = TabDragPhase::Pending(DragTab {
            pane,
            id,
            start: event.position,
            grab_offset_x,
            orig_index,
        });
        self.workspace_focus.focus(window);
        cx.notify();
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
        let stage = self.split.stage_bounds.get();
        if pointer.y >= stage.top() + px(8.) && stage.contains(&pointer) {
            let width = f32::from(stage.size.width);
            let left = width
                * if self.split.enabled {
                    self.split.ratio.value() / 100.
                } else {
                    0.5
                };
            let target_side = if pointer.x < stage.left() + px(left) {
                PaneId::Left
            } else {
                PaneId::Right
            };
            let (x, w) = if target_side == PaneId::Left {
                (0., left)
            } else {
                (left, width - left)
            };
            let fresh = !matches!(self.tabs_bar.drag, TabDragPhase::SplitDrop { .. });
            let now = Instant::now();
            self.tabs_bar.drop_x.set_target(x, now, fresh);
            self.tabs_bar.drop_w.set_target(w, now, fresh);
            self.tabs_bar.drag = TabDragPhase::SplitDrop {
                tab,
                pointer,
                target_side,
            };
        } else {
            let bar = self.tabs_bar.bar(tab.pane);
            let x = f32::from(pointer.x - bar.viewport_bounds.get().left());
            let target_index = inline_index(&bar.slots, tab, x, bar.scroll_x.value());
            self.tabs_bar.drag = TabDragPhase::InlineDrag {
                tab,
                pointer,
                target_index,
            };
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
            TabDragPhase::InlineDrag {
                tab, target_index, ..
            } => {
                self.move_tab_to_pane(tab.id, tab.pane, target_index, window, cx);
                // 已按预览的槽位提交，清除旧顺序的偏移。
                self.tabs_bar.bar_mut(tab.pane).shifts.clear();
            }
            TabDragPhase::SplitDrop {
                tab, target_side, ..
            } => {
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
        }
        cx.notify();
        true
    }

    pub(super) fn render_split_drop_zone(&self, cx: &App) -> Option<AnyElement> {
        matches!(self.tabs_bar.drag, TabDragPhase::SplitDrop { .. }).then(|| {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(self.tabs_bar.drop_x.value()))
                .w(px(self.tabs_bar.drop_w.value()))
                .bg(cx.theme().states.drop_zone_bg)
                .into_any_element()
        })
    }

    pub(super) fn render_drag_ghost(&self, cx: &App) -> Option<AnyElement> {
        let TabDragPhase::SplitDrop { tab, pointer, .. } = self.tabs_bar.drag else {
            return None;
        };
        let document = self.tab_by_id(tab.id)?;
        let theme = *cx.theme();
        Some(
            div()
                .absolute()
                .left(pointer.x - px(tab.grab_offset_x))
                .top(pointer.y - px(PILL_H * 0.5))
                .h(px(PILL_H))
                .px(px(PAD_LEFT))
                .flex()
                .items_center()
                .gap(px(PART_GAP))
                .rounded_full()
                .bg(theme.surfaces.tab_active_bg)
                .text_size(px(TAB_FONT))
                .whitespace_nowrap()
                .opacity(0.92)
                .child(icons::icon(icons::FILE, FILE_ICON, theme.accent.primary))
                .child(document.doc.display_name())
                .into_any_element(),
        )
    }
}

struct TabGroup {
    pane: PaneId,
    width: f32,
    labels: Vec<TabLabel>,
    badge: Option<String>,
    badge_w: f32,
}

fn tool_button(
    id: impl Into<ElementId>,
    icon: &'static str,
    tip: &str,
    width: f32,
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
            .child(icons::inherit(icon, 14.)),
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
    opacity: f32,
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
        .top(px(PILL_TOP))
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
        .text_color(if active || hovered {
            theme.text.primary
        } else {
            theme.text.secondary
        })
        .when(inline, |el| {
            el.bg(theme.surfaces.tab_active_bg)
                .cursor(CursorStyle::ClosedHand)
        })
        .when(hovered && !active && !drag_source, |el| {
            el.bg(theme.states.tab_hover)
        })
        .when(drag_source && !inline, |el| el.opacity(0.32))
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
            opacity,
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
        let active = self.pane(pane).active_id;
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
                    .when(id == active, |el| el.bg(theme.accent.soft))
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
    use gpui::{point, px};

    use super::{
        DragTab, LEFT_CONTROLS_W, PaneId, TabId, TabSlot, WINDOW_CONTROLS_W, inline_index,
        overflow_edges, split_bar_layout, title_spacer_width, visible_scroll,
    };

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
        };
        assert_eq!(inline_index(&slots, tab, 116., 0.), 0);
        assert_eq!(inline_index(&slots, tab, 117., 0.), 1);
        assert_eq!(inline_index(&slots, tab, 165., 60.), 2);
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
