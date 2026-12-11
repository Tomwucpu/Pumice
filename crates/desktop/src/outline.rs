use std::{
    collections::{BTreeSet, HashMap},
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px, radians,
};

use crate::{
    anim, icons,
    theme::{self, Theme, metrics},
    workspace::Workspace,
};

const FOLD_HOVER_DURATION: Duration = Duration::from_millis(140);
const SETTLED_EPSILON: f32 = 0.0005;

/// 大纲条目：一个标题在源文中的起始偏移。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub level: u8,
    pub title: String,
    pub start: usize,
}

/// 单个可中断缓动值：目标变更时从当前插值平滑转向，避免闪烁与跳变。
#[derive(Clone, Debug)]
struct Tween {
    from: f32,
    to: f32,
    value: f32,
    started: Option<Instant>,
    duration: Duration,
}

impl Tween {
    fn settled(value: f32, duration: Duration) -> Self {
        Self {
            from: value,
            to: value,
            value,
            started: None,
            duration,
        }
    }

    fn set_target(&mut self, target: f32, now: Instant, instant: bool) {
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

    fn advance(&mut self, now: Instant) -> bool {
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

    #[cfg(test)]
    fn is_running(&self) -> bool {
        self.started.is_some()
    }
}

#[derive(Clone, Debug)]
struct NodeState {
    folded: bool,
    open: Tween,
    hover: Tween,
    fold_hover: Tween,
    active: Tween,
}

impl NodeState {
    fn new(folded: bool) -> Self {
        let open = if folded { 0.0 } else { 1.0 };
        Self {
            folded,
            open: Tween::settled(open, anim::FOLD),
            hover: Tween::settled(0.0, anim::HOVER),
            fold_hover: Tween::settled(0.0, FOLD_HOVER_DURATION),
            active: Tween::settled(0.0, anim::HOVER),
        }
    }

    fn advance(&mut self, now: Instant) -> bool {
        let open = self.open.advance(now);
        let hover = self.hover.advance(now);
        let fold_hover = self.fold_hover.advance(now);
        let active = self.active.advance(now);
        open || hover || fold_hover || active
    }

    #[cfg(test)]
    fn is_running(&self) -> bool {
        self.open.is_running()
            || self.hover.is_running()
            || self.fold_hover.is_running()
            || self.active.is_running()
    }
}

/// 大纲面板交互与动画状态：独立于 GPUI 元素树存活，切页或收起侧栏不会重播动画。
#[derive(Clone, Debug)]
pub struct OutlineState {
    nodes: Vec<NodeState>,
    folded: BTreeSet<usize>,
    selected: Option<usize>,
    hovered_row: Option<usize>,
    hovered_fold: Option<usize>,
    fold_pending: bool,
    active_pending: bool,
    last_entries: Vec<(u8, String)>,
}

impl Default for OutlineState {
    fn default() -> Self {
        Self::new()
    }
}

impl OutlineState {
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            folded: BTreeSet::new(),
            selected: None,
            hovered_row: None,
            hovered_fold: None,
            fold_pending: true,
            active_pending: true,
            last_entries: Vec::new(),
        }
    }

    /// 文档切换或重新加载前重置：等解析产出首份大纲后再静默全折叠。
    pub fn prepare_reset(&mut self) {
        self.nodes.clear();
        self.folded.clear();
        self.selected = None;
        self.hovered_row = None;
        self.hovered_fold = None;
        self.fold_pending = true;
        self.active_pending = true;
        self.last_entries.clear();
    }

    /// 清除点击选中态，使高亮回到跟随视口滚动联动。
    pub fn clear_selection(&mut self) {
        self.selected = None;
    }

    /// 隐藏或切出大纲视图时清理悬停状态，避免下次切回时残留高亮。
    pub fn clear_hover(&mut self) {
        self.hovered_row = None;
        self.hovered_fold = None;
        let now = Instant::now();
        for node in &mut self.nodes {
            node.hover.set_target(0.0, now, true);
            node.fold_hover.set_target(0.0, now, true);
        }
    }

    pub fn select(&mut self, index: usize) {
        self.selected = Some(index);
    }

    #[cfg(test)]
    pub fn is_folded(&self, index: usize) -> bool {
        self.nodes.get(index).is_some_and(|node| node.folded)
    }

    pub fn open_progress(&self, index: usize) -> f32 {
        self.nodes.get(index).map_or(1.0, |node| node.open.value)
    }

    pub fn hover_progress(&self, index: usize) -> f32 {
        self.nodes.get(index).map_or(0.0, |node| node.hover.value)
    }

    pub fn fold_hover_progress(&self, index: usize) -> f32 {
        self.nodes
            .get(index)
            .map_or(0.0, |node| node.fold_hover.value)
    }

    pub fn active_progress(&self, index: usize) -> f32 {
        self.nodes.get(index).map_or(0.0, |node| node.active.value)
    }

    /// 同步最新解析出的标题列表。
    ///
    /// 新文档首次就绪时静默全折叠；编辑后重解析则按 `(level, title, 出现序号)`
    /// 保留原有折叠与激活过渡状态，避免增删前序标题造成后续节点跳动。
    pub fn sync(&mut self, entries: &[Entry]) {
        if self.fold_pending {
            self.fold_pending = false;
            self.active_pending = true;
            self.folded = fold_all(entries);
            self.nodes = (0..entries.len())
                .map(|index| NodeState::new(self.folded.contains(&index)))
                .collect();
            self.last_entries = entries
                .iter()
                .map(|entry| (entry.level, entry.title.clone()))
                .collect();
            return;
        }

        if self.nodes.len() == entries.len()
            && self
                .last_entries
                .iter()
                .zip(entries)
                .all(|((level, title), entry)| *level == entry.level && *title == entry.title)
        {
            return;
        }

        let mut old_occ: HashMap<(u8, String), usize> = HashMap::new();
        let mut old_by_key: HashMap<(u8, String, usize), usize> =
            HashMap::with_capacity(self.last_entries.len());
        for (index, (level, title)) in self.last_entries.iter().enumerate() {
            let count = old_occ.entry((*level, title.clone())).or_default();
            old_by_key.insert((*level, title.clone(), *count), index);
            *count += 1;
        }

        let mut new_occ: HashMap<(u8, String), usize> = HashMap::new();
        let mut old_to_new = vec![None; self.nodes.len()];
        let mut next_nodes = Vec::with_capacity(entries.len());
        let mut next_folded = BTreeSet::new();

        for (index, entry) in entries.iter().enumerate() {
            let count = new_occ.entry((entry.level, entry.title.clone())).or_default();
            let key = (entry.level, entry.title.clone(), *count);
            *count += 1;

            let can_fold = has_children(entries, index);
            let node = if let Some(&old_idx) = old_by_key.get(&key) {
                old_to_new[old_idx] = Some(index);
                let mut prev = self.nodes[old_idx].clone();
                if !can_fold {
                    prev.folded = false;
                    prev.open = Tween::settled(1.0, anim::FOLD);
                }
                if prev.folded {
                    next_folded.insert(index);
                }
                if old_idx != index {
                    prev.hover = Tween::settled(0.0, anim::HOVER);
                    prev.fold_hover = Tween::settled(0.0, FOLD_HOVER_DURATION);
                }
                prev
            } else {
                NodeState::new(false)
            };
            next_nodes.push(node);
        }

        self.selected = self
            .selected
            .and_then(|old_idx| old_to_new.get(old_idx).copied().flatten());
        self.hovered_row = self
            .hovered_row
            .and_then(|old_idx| old_to_new.get(old_idx).copied().flatten());
        self.hovered_fold = self
            .hovered_fold
            .and_then(|old_idx| old_to_new.get(old_idx).copied().flatten());
        self.nodes = next_nodes;
        self.folded = next_folded;
        self.last_entries = entries
            .iter()
            .map(|entry| (entry.level, entry.title.clone()))
            .collect();
    }

    fn set_folded(&mut self, entries: &[Entry], index: usize, folded: bool, now: Instant) {
        if !has_children(entries, index) {
            return;
        }
        let Some(node) = self.nodes.get_mut(index) else {
            return;
        };
        if node.folded == folded {
            return;
        }
        node.folded = folded;
        if folded {
            self.folded.insert(index);
            node.open.set_target(0.0, now, false);
        } else {
            self.folded.remove(&index);
            node.open.set_target(1.0, now, false);
        }
    }

    pub fn toggle_fold(&mut self, entries: &[Entry], index: usize, now: Instant) {
        if let Some(node) = self.nodes.get(index) {
            let next = !node.folded;
            self.set_folded(entries, index, next, now);
        }
    }

    /// 展开处于折叠状态的标题；已展开或无子标题时保持原状。
    pub fn expand(&mut self, entries: &[Entry], index: usize, now: Instant) {
        self.set_folded(entries, index, false, now);
    }

    fn row_is_hovered(&self, index: usize) -> bool {
        self.hovered_row == Some(index) || self.hovered_fold == Some(index)
    }

    pub fn set_row_hover(&mut self, index: usize, hovered: bool, now: Instant) -> bool {
        let prev = self.hovered_row;
        if hovered {
            self.hovered_row = Some(index);
        } else if self.hovered_row == Some(index) {
            self.hovered_row = None;
        }
        if prev == self.hovered_row {
            return false;
        }
        if let Some(old) = prev {
            let active = self.row_is_hovered(old);
            if let Some(node) = self.nodes.get_mut(old) {
                node.hover
                    .set_target(if active { 1.0 } else { 0.0 }, now, false);
            }
        }
        let active = self.row_is_hovered(index);
        if let Some(node) = self.nodes.get_mut(index) {
            node.hover
                .set_target(if active { 1.0 } else { 0.0 }, now, false);
        }
        true
    }

    pub fn set_fold_hover(&mut self, index: usize, hovered: bool, now: Instant) -> bool {
        let prev = self.hovered_fold;
        if hovered {
            self.hovered_fold = Some(index);
        } else if self.hovered_fold == Some(index) {
            self.hovered_fold = None;
        }
        if prev == self.hovered_fold {
            return false;
        }
        if let Some(old) = prev {
            let row_lit = self.row_is_hovered(old);
            let fold_lit = self.hovered_fold == Some(old);
            if let Some(node) = self.nodes.get_mut(old) {
                node.hover
                    .set_target(if row_lit { 1.0 } else { 0.0 }, now, false);
                node.fold_hover
                    .set_target(if fold_lit { 1.0 } else { 0.0 }, now, false);
            }
        }
        let row_lit = self.row_is_hovered(index);
        let fold_lit = self.hovered_fold == Some(index);
        if let Some(node) = self.nodes.get_mut(index) {
            node.hover
                .set_target(if row_lit { 1.0 } else { 0.0 }, now, false);
            node.fold_hover
                .set_target(if fold_lit { 1.0 } else { 0.0 }, now, false);
        }
        true
    }

    pub fn resolve_active(&self, entries: &[Entry], top_offset: usize) -> Option<usize> {
        self.selected
            .filter(|index| is_visible(entries, &self.folded, *index))
            .or_else(|| active_at(entries, &self.folded, top_offset))
    }

    pub fn update_active(&mut self, active: Option<usize>, now: Instant) {
        let instant = std::mem::take(&mut self.active_pending);
        for (index, node) in self.nodes.iter_mut().enumerate() {
            let target = if active == Some(index) { 1.0 } else { 0.0 };
            node.active.set_target(target, now, instant);
        }
    }

    pub fn advance(&mut self, now: Instant) -> bool {
        let mut running = false;
        for node in &mut self.nodes {
            running |= node.advance(now);
        }
        running
    }

    #[cfg(test)]
    pub fn is_animating(&self) -> bool {
        self.nodes.iter().any(NodeState::is_running)
    }

    /// 递归计算折叠容器当前的动画高度，使嵌套子节点展开或收起时父容器同步伸缩。
    pub fn animated_subtree_height(&self, entries: &[Entry], index: usize, row_h: f32) -> f32 {
        let open = self.open_progress(index);
        if open <= SETTLED_EPSILON {
            return 0.0;
        }
        let sum: f32 = children(entries, index)
            .into_iter()
            .map(|child| row_h + self.animated_subtree_height(entries, child, row_h))
            .sum();
        open * sum
    }
}

/// 该标题后面紧跟了更深一级的标题，因此可以折叠。
pub fn has_children(entries: &[Entry], index: usize) -> bool {
    entries
        .get(index + 1)
        .is_some_and(|next| next.level > entries[index].level)
}

/// 最近的上级标题。
pub fn parent(entries: &[Entry], index: usize) -> Option<usize> {
    let level = entries.get(index)?.level;
    (0..index).rev().find(|prev| entries[*prev].level < level)
}

/// 是否被某个已折叠的祖先标题隐藏。
pub fn is_visible(entries: &[Entry], folded: &BTreeSet<usize>, index: usize) -> bool {
    let Some(entry) = entries.get(index) else {
        return false;
    };
    let mut level = entry.level;
    for prev in (0..index).rev() {
        let prev_level = entries[prev].level;
        if prev_level < level {
            if folded.contains(&prev) {
                return false;
            }
            level = prev_level;
        }
    }
    true
}

/// 下一个同级或更高级标题的下标，用于界定一棵子树的结束位置。
fn subtree_end(entries: &[Entry], index: usize) -> usize {
    let level = entries[index].level;
    entries[index + 1..]
        .iter()
        .position(|entry| entry.level <= level)
        .map_or(entries.len(), |offset| index + 1 + offset)
}

/// 直接子标题下标；更深层的条目归属各自的父标题。
pub fn children(entries: &[Entry], index: usize) -> Vec<usize> {
    let mut result = Vec::new();
    let mut cursor = index + 1;
    while cursor < entries.len() && entries[cursor].level > entries[index].level {
        result.push(cursor);
        cursor = subtree_end(entries, cursor);
    }
    result
}

/// 顶层标题下标。
pub fn roots(entries: &[Entry]) -> Vec<usize> {
    let mut result = Vec::new();
    let mut cursor = 0;
    while cursor < entries.len() {
        result.push(cursor);
        cursor = subtree_end(entries, cursor);
    }
    result
}

/// 折叠容器的完整高度：可见子行按行高累加，已折叠的子标题只算自身一行。
#[cfg(test)]
pub fn subtree_height(entries: &[Entry], folded: &BTreeSet<usize>, index: usize, row: f32) -> f32 {
    let mut height = 0.0;
    for child in children(entries, index) {
        height += row;
        if !folded.contains(&child) {
            height += subtree_height(entries, folded, child, row);
        }
    }
    height
}

/// 所有可折叠（存在子标题）的条目下标，用于打开文档时的默认全折叠。
pub fn fold_all(entries: &[Entry]) -> BTreeSet<usize> {
    (0..entries.len())
        .filter(|index| has_children(entries, *index))
        .collect()
}

/// 给定视口顶部的源文偏移，返回应当高亮的大纲条目。
///
/// 命中被折叠的条目时上溯到可见的祖先，与原型中滚动联动的行为一致。
pub fn active_at(entries: &[Entry], folded: &BTreeSet<usize>, offset: usize) -> Option<usize> {
    if entries.is_empty() {
        return None;
    }
    let mut index = entries
        .partition_point(|entry| entry.start <= offset)
        .saturating_sub(1);
    let mut guard = 0;
    while !is_visible(entries, folded, index) && guard < entries.len() {
        match parent(entries, index) {
            Some(up) => index = up,
            None => break,
        }
        guard += 1;
    }
    Some(index)
}

/// 渲染侧边栏大纲面板并驱动逐帧交互动画。
pub fn view(work: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = work.theme;
    if work.editor.outline.is_empty() {
        return div()
            .px(px(10.))
            .py(px(14.))
            .text_size(px(12.5))
            .text_color(theme.text_3)
            .child("此文档没有标题")
            .into_any_element();
    }

    let now = Instant::now();
    work.outline_state.sync(&work.editor.outline);
    let active = work
        .outline_state
        .resolve_active(&work.editor.outline, work.editor.top_offset());
    work.outline_state.update_active(active, now);
    if work.outline_state.advance(now) {
        window.request_animation_frame();
    }

    let entries = &work.editor.outline;
    let state = &work.outline_state;
    let mut list = div().flex().flex_col().gap(px(1.));
    for index in roots(entries) {
        list = list.child(render_node(entries, state, index, theme, cx));
    }
    list.into_any_element()
}

/// 递归渲染标题节点：标题行 + 高度与透明度同步过渡的子项容器。
fn render_node(
    entries: &[Entry],
    state: &OutlineState,
    index: usize,
    theme: Theme,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let row = render_row(index, &entries[index], entries, state, theme, cx);
    let children = children(entries, index);
    if children.is_empty() {
        return row;
    }

    let open = state.open_progress(index);
    if open <= SETTLED_EPSILON {
        return row;
    }

    let mut body = div().flex().flex_col().gap(px(1.));
    for child in children {
        body = body.child(render_node(entries, state, child, theme, cx));
    }
    if open < 1.0 - SETTLED_EPSILON {
        let height = state.animated_subtree_height(entries, index, metrics::TOC_ROW_H + 1.0);
        body = body
            .overflow_hidden()
            .h(px(height))
            .opacity(0.2 + 0.8 * open);
    }

    div()
        .flex()
        .flex_col()
        .gap(px(1.))
        .child(row)
        .child(body)
        .into_any_element()
}

fn render_row(
    index: usize,
    entry: &Entry,
    entries: &[Entry],
    state: &OutlineState,
    theme: Theme,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let has_children = has_children(entries, index);
    let indent = 2. + f32::from(entry.level.saturating_sub(1)) * 16.;
    let (size, base_color, base_weight) = match entry.level {
        1 => (px(13.), theme.text, FontWeight(550.)),
        2 => (px(12.5), theme.text_2, FontWeight::NORMAL),
        _ => (px(12.5), theme.text_3, FontWeight::NORMAL),
    };

    let open = state.open_progress(index);
    let hover = state.hover_progress(index);
    let fold_hover = state.fold_hover_progress(index);
    let active = state.active_progress(index);
    let lit = active.max(hover);
    let text_color = theme::mix(base_color, theme.text, lit);
    let weight = if active > 0.5 || entry.level == 1 {
        FontWeight(550.)
    } else {
        base_weight
    };
    let offset = entry.start;

    let toggle = if has_children {
        render_fold_toggle(index, open, hover, fold_hover, theme, cx)
    } else {
        div().w(px(16.)).h(px(16.)).flex_shrink_0().into_any_element()
    };

    let row = div()
        .id(("outline", index))
        .flex()
        .items_center()
        .h(px(metrics::TOC_ROW_H))
        .pl(px(indent))
        .pr(px(6.))
        .rounded(px(5.))
        .cursor_pointer()
        // 悬停底色在激活时让位给下层选中色，避免两层叠色偏暗。
        .bg(theme::fade(theme.hover, hover * (1.0 - active)))
        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
            if this
                .outline_state
                .set_row_hover(index, *hovered, Instant::now())
            {
                cx.notify();
            }
        }))
        .on_click(cx.listener(move |this, _, window, cx| {
            // 点击即选中并自动展开已折叠分组，随后把标题顶部对齐到视口；
            // 选中态盖过视口联动，直到点击正文或输入。
            this.outline_state.select(index);
            this.outline_state
                .expand(&this.editor.outline, index, Instant::now());
            this.jump_top(offset, window, cx);
        }))
        .child(toggle)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .px(px(4.))
                .truncate()
                .text_size(size)
                .font_weight(weight)
                .text_color(text_color)
                .child(entry.title.clone()),
        );

    div()
        .rounded(px(5.))
        .h(px(metrics::TOC_ROW_H))
        .bg(theme::fade(theme.selected, active))
        .child(row)
        .into_any_element()
}

fn render_fold_toggle(
    index: usize,
    open: f32,
    row_hover: f32,
    fold_hover: f32,
    theme: Theme,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let angle = anim::lerp(-90., 0., open);
    let emphasis = (1.0 - open).max(row_hover).max(fold_hover);
    let opacity = anim::lerp(0.55, 1.0, emphasis);
    let base = theme::mix(theme.text_3, theme.text_2, emphasis);
    let color = theme::mix(base, theme.text, fold_hover);

    let mut icon = icons::icon(icons::CHEVRON_DOWN, 9., theme::fade(color, opacity));
    if angle.abs() > 0.01 {
        icon = icon.with_rotation(radians(angle.to_radians()));
    }

    div()
        .id(("fold", index))
        .w(px(16.))
        .h(px(16.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .rounded(px(4.))
        .bg(theme::fade(theme.hover, fold_hover))
        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
            if this
                .outline_state
                .set_fold_hover(index, *hovered, Instant::now())
            {
                cx.notify();
            }
        }))
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.outline_state
                .toggle_fold(&this.editor.outline, index, Instant::now());
            cx.notify();
        }))
        .child(icon)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<Entry> {
        vec![
            Entry {
                level: 1,
                title: "一".into(),
                start: 0,
            },
            Entry {
                level: 2,
                title: "一点一".into(),
                start: 40,
            },
            Entry {
                level: 3,
                title: "一点一之一".into(),
                start: 80,
            },
            Entry {
                level: 2,
                title: "一点二".into(),
                start: 120,
            },
            Entry {
                level: 1,
                title: "二".into(),
                start: 200,
            },
        ]
    }

    #[test]
    fn fold_all_collects_every_parent() {
        let entries = sample();
        assert_eq!(fold_all(&entries), BTreeSet::from([0, 1]));
        assert!(fold_all(&[]).is_empty());
    }

    #[test]
    fn children_follow_deeper_levels() {
        let entries = sample();
        assert!(has_children(&entries, 0));
        assert!(has_children(&entries, 1));
        assert!(!has_children(&entries, 2));
        assert!(!has_children(&entries, 3));
        assert!(!has_children(&entries, 4));
    }

    #[test]
    fn folding_hides_descendants_only() {
        let entries = sample();
        let folded = BTreeSet::from([0]);
        assert!(is_visible(&entries, &folded, 0));
        assert!(!is_visible(&entries, &folded, 1));
        assert!(!is_visible(&entries, &folded, 2));
        assert!(is_visible(&entries, &folded, 4));

        let folded = BTreeSet::from([1]);
        assert!(is_visible(&entries, &folded, 1));
        assert!(!is_visible(&entries, &folded, 2));
        assert!(is_visible(&entries, &folded, 3));
    }

    #[test]
    fn children_and_roots_follow_levels() {
        let entries = sample();
        assert_eq!(children(&entries, 0), vec![1, 3]);
        assert_eq!(children(&entries, 1), vec![2]);
        assert!(children(&entries, 2).is_empty());
        assert_eq!(roots(&entries), vec![0, 4]);
    }

    #[test]
    fn subtree_height_respects_nested_folds() {
        let entries = sample();
        assert_eq!(subtree_height(&entries, &BTreeSet::new(), 0, 27.), 81.);
        assert_eq!(subtree_height(&entries, &BTreeSet::from([1]), 0, 27.), 54.);
        assert_eq!(subtree_height(&entries, &BTreeSet::from([0]), 0, 27.), 81.);
        assert_eq!(subtree_height(&entries, &BTreeSet::new(), 2, 27.), 0.);
    }

    #[test]
    fn folded_rows_stay_hidden_from_visibility_checks() {
        let entries = sample();
        let folded = BTreeSet::from([0]);
        assert!(is_visible(&entries, &folded, 0));
        assert!(!is_visible(&entries, &folded, 1));
        assert!(!is_visible(&entries, &folded, 2));
        assert!(is_visible(&entries, &folded, 4));
    }

    #[test]
    fn active_heading_follows_offset_and_climbs() {
        let entries = sample();
        let folded = BTreeSet::new();
        assert_eq!(active_at(&entries, &folded, 0), Some(0));
        assert_eq!(active_at(&entries, &folded, 90), Some(2));
        assert_eq!(active_at(&entries, &folded, 150), Some(3));
        assert_eq!(active_at(&entries, &folded, 400), Some(4));

        let folded = BTreeSet::from([1]);
        assert_eq!(active_at(&entries, &folded, 90), Some(1));
    }

    #[test]
    fn empty_outline_has_no_active_entry() {
        assert_eq!(active_at(&[], &BTreeSet::new(), 0), None);
    }

    #[test]
    fn initial_sync_folds_silently_without_animating() {
        let entries = sample();
        let mut state = OutlineState::new();
        let t0 = Instant::now();
        state.sync(&entries);
        state.update_active(Some(0), t0);

        assert!(state.is_folded(0));
        assert!(state.is_folded(1));
        assert!(!state.is_folded(4));
        assert_eq!(state.open_progress(0), 0.0);
        assert_eq!(state.open_progress(1), 0.0);
        assert_eq!(state.open_progress(4), 1.0);
        assert_eq!(state.active_progress(0), 1.0);
        assert_eq!(state.active_progress(4), 0.0);
        assert!(!state.is_animating());
    }

    #[test]
    fn toggle_fold_animates_and_reverses_from_current_progress() {
        let entries = sample();
        let mut state = OutlineState::new();
        let t0 = Instant::now();
        state.sync(&entries);

        state.toggle_fold(&entries, 0, t0);
        assert!(!state.is_folded(0));
        assert!(state.is_animating());

        let t_mid = t0 + anim::FOLD / 2;
        assert!(state.advance(t_mid));
        let mid_open = state.open_progress(0);
        assert!(mid_open > 0.0 && mid_open < 1.0);

        // 动画尚未结束时再次折叠，应从当前位置反向收起而非跳回 1.0。
        state.toggle_fold(&entries, 0, t_mid);
        assert!(state.is_folded(0));
        assert_eq!(state.open_progress(0), mid_open);

        let t_end = t_mid + anim::FOLD;
        assert!(!state.advance(t_end));
        assert_eq!(state.open_progress(0), 0.0);
    }

    #[test]
    fn nested_subtree_height_tracks_child_collapse_smoothly() {
        let entries = sample();
        let mut state = OutlineState::new();
        let t0 = Instant::now();
        state.sync(&entries);

        // 先完全展开 0 和 1。
        state.toggle_fold(&entries, 0, t0);
        state.toggle_fold(&entries, 1, t0);
        let t1 = t0 + anim::FOLD;
        assert!(!state.advance(t1));
        assert_eq!(state.animated_subtree_height(&entries, 0, 27.0), 81.0);

        // 收起子标题 1 时，父标题 0 的动画高度随 1 的开合度平滑缩小到 54.0。
        state.toggle_fold(&entries, 1, t1);
        let t_mid = t1 + anim::FOLD / 2;
        assert!(state.advance(t_mid));
        let mid_height = state.animated_subtree_height(&entries, 0, 27.0);
        assert!(mid_height > 54.0 && mid_height < 81.0);

        let t_end = t1 + anim::FOLD;
        assert!(!state.advance(t_end));
        assert_eq!(state.animated_subtree_height(&entries, 0, 27.0), 54.0);
    }

    #[test]
    fn hover_and_fold_hover_keep_row_lit_without_disturbing_fold_state() {
        let entries = sample();
        let mut state = OutlineState::new();
        let t0 = Instant::now();
        state.sync(&entries);

        assert!(state.set_row_hover(0, true, t0));
        assert!(state.set_fold_hover(0, true, t0));
        assert!(state.set_row_hover(0, false, t0));

        let t1 = t0 + anim::HOVER;
        state.advance(t1);
        // 鼠标落在折叠按钮上时，整行悬停高亮仍应保持。
        assert_eq!(state.hover_progress(0), 1.0);
        assert_eq!(state.fold_hover_progress(0), 1.0);
        assert_eq!(state.open_progress(0), 0.0);
    }

    #[test]
    fn reparse_preserves_fold_state_across_inserted_headings() {
        let mut entries = sample();
        let mut state = OutlineState::new();
        let t0 = Instant::now();
        state.sync(&entries);
        state.toggle_fold(&entries, 0, t0);
        state.advance(t0 + anim::FOLD);
        assert!(!state.is_folded(0));
        assert!(state.is_folded(1));

        // 在最前面插入一个新标题，原有条目下标全部后移一位。
        entries.insert(
            0,
            Entry {
                level: 1,
                title: "序".into(),
                start: 0,
            },
        );
        state.sync(&entries);
        assert!(!state.is_folded(0));
        assert!(!state.is_folded(1));
        assert!(state.is_folded(2));
    }

    #[test]
    fn expand_opens_folded_heading_and_keeps_expanded_heading_open() {
        let entries = sample();
        let mut state = OutlineState::new();
        let t0 = Instant::now();
        state.sync(&entries);
        assert!(state.is_folded(0));

        // 展开已折叠的标题会触发向 1.0 的动画；再次调用保持展开而不收起。
        state.expand(&entries, 0, t0);
        assert!(!state.is_folded(0));
        assert!(state.is_animating());

        let t1 = t0 + anim::FOLD;
        assert!(!state.advance(t1));
        assert_eq!(state.open_progress(0), 1.0);

        state.expand(&entries, 0, t1);
        state.expand(&entries, 4, t1);
        assert!(!state.is_folded(0));
        assert!(!state.is_animating());
    }
}
