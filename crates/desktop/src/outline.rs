use std::collections::BTreeSet;

/// 大纲条目：一个标题在源文中的起始偏移。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub level: u8,
    pub title: String,
    pub start: usize,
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
}
