//! 大纲数据模型、折叠树查询算法与交互动画状态。

use std::{
    collections::{BTreeSet, HashMap},
    time::{Duration, Instant},
};

use crate::ui::anim::{self, Tween};

const FOLD_HOVER_DURATION: Duration = Duration::from_millis(140);
const SETTLED_EPSILON: f32 = 1e-4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub level: u8,
    pub title: String,
    pub start: usize,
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
    collapsible: bool,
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
            collapsible: true,
            selected: None,
            hovered_row: None,
            hovered_fold: None,
            fold_pending: true,
            active_pending: true,
            last_entries: Vec::new(),
        }
    }

    /// 当前是否允许折叠和展开大纲节点。
    pub fn collapsible(&self) -> bool {
        self.collapsible
    }

    /// 切换是否允许折叠大纲；关闭时立即全部展开并清除折叠态。
    pub fn set_collapsible(&mut self, collapsible: bool, _entries: &[Entry], now: Instant) {
        if self.collapsible == collapsible {
            return;
        }
        self.collapsible = collapsible;
        if !collapsible {
            self.folded.clear();
            self.hovered_fold = None;
            for node in &mut self.nodes {
                node.folded = false;
                node.open.set_target(1.0, now, true);
                node.fold_hover.set_target(0.0, now, true);
            }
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
        self.nodes.get(index).map_or(1.0, |node| node.open.value())
    }

    pub fn hover_progress(&self, index: usize) -> f32 {
        self.nodes
            .get(index)
            .map_or(0.0, |node| node.hover.value())
    }

    pub fn fold_hover_progress(&self, index: usize) -> f32 {
        self.nodes
            .get(index)
            .map_or(0.0, |node| node.fold_hover.value())
    }

    pub fn active_progress(&self, index: usize) -> f32 {
        self.nodes
            .get(index)
            .map_or(0.0, |node| node.active.value())
    }

    /// 同步最新解析出的标题列表。
    pub fn sync(&mut self, entries: &[Entry]) {
        if self.fold_pending {
            self.fold_pending = false;
            self.active_pending = true;
            self.folded = if self.collapsible {
                fold_all(entries)
            } else {
                BTreeSet::new()
            };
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

            let can_fold = self.collapsible && has_children(entries, index);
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
        if !self.collapsible || !has_children(entries, index) {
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

        state.toggle_fold(&entries, 0, t0);
        state.toggle_fold(&entries, 1, t0);
        let t1 = t0 + anim::FOLD;
        assert!(!state.advance(t1));
        assert_eq!(state.animated_subtree_height(&entries, 0, 27.0), 81.0);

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

    #[test]
    fn disabling_collapsible_expands_all_and_blocks_folding() {
        let entries = sample();
        let mut state = OutlineState::new();
        let t0 = Instant::now();
        state.sync(&entries);
        assert!(state.is_folded(0));
        assert!(state.is_folded(1));

        state.set_collapsible(false, &entries, t0);
        assert!(!state.collapsible());
        assert!(!state.is_folded(0));
        assert!(!state.is_folded(1));
        assert_eq!(state.open_progress(0), 1.0);
        assert_eq!(state.open_progress(1), 1.0);

        // 禁用期间点击折叠无效。
        state.toggle_fold(&entries, 0, t0);
        assert!(!state.is_folded(0));

        // 禁用期间切换新文档不默认折叠。
        state.prepare_reset();
        state.sync(&entries);
        assert!(!state.is_folded(0));
        assert!(!state.is_folded(1));

        // 重新启用后可恢复折叠交互。
        state.set_collapsible(true, &entries, t0);
        assert!(state.collapsible());
        state.toggle_fold(&entries, 0, t0);
        assert!(state.is_folded(0));
    }
}
