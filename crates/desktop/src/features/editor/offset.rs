//! 编辑器文档编辑与撤销/重做后的字节偏移迁移原语。
//!
//! 将原本散落在 `replace_with`、`edit_history` 与 `source_reveal` 中的手写偏移更新收敛到
//! 统一纯函数，并显式区分两套既有端点粘附语义，保证零行为偏差。

use std::{
    collections::{BTreeSet, HashMap},
    ops::Range,
};

use crate::features::table::TableState;

/// 替换编辑时对已有 UTF-8 字节偏移的端点粘附规则。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShiftRule {
    /// 严格左侧保留：`pos < range.start` 不变，`pos >= range.end` 平移，`[range.start, range.end)` 丢弃。
    ///
    /// 用于 `open_details`：当空范围编辑精准发生在 `pos`（`range == pos..pos`）时，向右推移 `pos`。
    StrictLeft,
    /// 宽松左侧保留：`pos <= range.start` 不变，`pos >= range.end` 平移，`(range.start, range.end)` 丢弃。
    ///
    /// 用于公式/图表/HTML/Emoji 编辑态与预览缓存、源码展开动画：在 `pos` 处空插入时保持 `pos` 不动。
    StickyLeft,
}

/// 按给定端点规则迁移单个字节偏移；落入被覆盖区间时返回 `None`。
#[inline]
pub(super) fn shift_offset(
    pos: usize,
    range: &Range<usize>,
    inserted_len: usize,
    rule: ShiftRule,
) -> Option<usize> {
    let keep = match rule {
        ShiftRule::StrictLeft => pos < range.start,
        ShiftRule::StickyLeft => pos <= range.start,
    };
    if keep {
        Some(pos)
    } else if pos >= range.end {
        Some(pos - range.len() + inserted_len)
    } else {
        None
    }
}

/// 按给定端点规则就地迁移 `Option<usize>` 偏移。
#[inline]
pub(super) fn shift_option_offset(
    slot: &mut Option<usize>,
    range: &Range<usize>,
    inserted_len: usize,
    rule: ShiftRule,
) {
    *slot = slot.and_then(|start| shift_offset(start, range, inserted_len, rule));
}

/// 按给定端点规则就地迁移以字节偏移为元素的有序集合（如 `open_details`）。
pub(super) fn shift_btreeset(
    set: &mut BTreeSet<usize>,
    range: &Range<usize>,
    inserted_len: usize,
    rule: ShiftRule,
) {
    if set.is_empty() {
        return;
    }
    *set = set
        .iter()
        .filter_map(|&start| shift_offset(start, range, inserted_len, rule))
        .collect();
}

/// 按给定端点规则就地迁移以字节偏移为键的映射表（如各子功能的 `*_previews`）。
pub(super) fn shift_offset_map<V>(
    map: &mut HashMap<usize, V>,
    range: &Range<usize>,
    inserted_len: usize,
    rule: ShiftRule,
) {
    if map.is_empty() {
        return;
    }
    let shifted = std::mem::take(map)
        .into_iter()
        .filter_map(|(start, value)| {
            shift_offset(start, range, inserted_len, rule).map(|next| (next, value))
        })
        .collect();
    *map = shifted;
}

/// 供撤销/重做（`edit_history`）按 `doc.history_anchor` 重映射以字节偏移为键的缓存表。
pub(super) fn remap_offset_map<V: Clone>(
    map: &HashMap<usize, V>,
    mut remap: impl FnMut(usize) -> usize,
) -> HashMap<usize, V> {
    map.iter()
        .map(|(&pos, value)| (remap(pos), value.clone()))
        .collect()
}

/// 替换编辑命中活跃表格单元格时，推导传入 `parsed.patch` 的表格新区间并同步伸缩表格选区与 `active_span`。
///
/// 1:1 保持原 `replace_with` 内的表格区间推导与更新语义。
pub(super) fn update_table_after_edit(
    table: &mut TableState,
    source_mode: bool,
    updated_table: Option<Range<usize>>,
    range: &Range<usize>,
    inserted_len: usize,
) -> Option<Range<usize>> {
    let cell_updated_table = if updated_table.is_none()
        && !source_mode
        && let Some(sel) = table.selected
        && let Some(span) = &table.active_span
        && range.start >= span.start
        && range.end <= span.end
    {
        let delta = inserted_len as isize - range.len() as isize;
        let next_end = (sel.end as isize + delta).max(sel.start as isize) as usize;
        Some(sel.start..next_end)
    } else {
        updated_table
    };
    let mut should_unlock = false;
    if let Some(ref next_table) = cell_updated_table
        && !source_mode
        && let Some(sel) = &mut table.selected
        && sel.start == next_table.start
    {
        sel.end = next_table.end;
        should_unlock = true;
        if let Some(span) = &mut table.active_span
            && range.start >= span.start
            && range.end <= span.end
        {
            let delta = inserted_len as isize - range.len() as isize;
            span.end = (span.end as isize + delta).max(span.start as isize) as usize;
        }
    }
    if should_unlock {
        // 内容增删后解锁列宽快照，让表格按未展开定界符/图片尺寸实时自适应。
        table.unlock_widths();
    }
    cell_updated_table
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_left_vs_sticky_left_on_empty_insert_at_boundary() {
        // 在偏移 10 处插入 3 字节：StrictLeft 推动 10 -> 13，StickyLeft 保持 10 不动。
        assert_eq!(shift_offset(10, &(10..10), 3, ShiftRule::StrictLeft), Some(13));
        assert_eq!(shift_offset(10, &(10..10), 3, ShiftRule::StickyLeft), Some(10));
        // 严格位于左侧或右侧时两者一致。
        assert_eq!(shift_offset(9, &(10..10), 3, ShiftRule::StrictLeft), Some(9));
        assert_eq!(shift_offset(9, &(10..10), 3, ShiftRule::StickyLeft), Some(9));
        assert_eq!(shift_offset(11, &(10..10), 3, ShiftRule::StrictLeft), Some(14));
        assert_eq!(shift_offset(11, &(10..10), 3, ShiftRule::StickyLeft), Some(14));
    }

    #[test]
    fn replacement_drops_covered_offsets_and_shifts_trailing_without_underflow() {
        // 替换 20..35（删 15 字节）为 4 字节（净 delta = -11）
        let range = 20..35;
        // 左端点 20：StrictLeft 丢弃，StickyLeft 保留
        assert_eq!(shift_offset(20, &range, 4, ShiftRule::StrictLeft), None);
        assert_eq!(shift_offset(20, &range, 4, ShiftRule::StickyLeft), Some(20));
        // 区间内部 25：均丢弃
        assert_eq!(shift_offset(25, &range, 4, ShiftRule::StrictLeft), None);
        assert_eq!(shift_offset(25, &range, 4, ShiftRule::StickyLeft), None);
        // 右端点 35 及之后：均平移 -11
        assert_eq!(shift_offset(35, &range, 4, ShiftRule::StrictLeft), Some(24));
        assert_eq!(shift_offset(35, &range, 4, ShiftRule::StickyLeft), Some(24));
        assert_eq!(shift_offset(50, &range, 4, ShiftRule::StickyLeft), Some(39));
    }

    #[test]
    fn shift_btreeset_and_offset_map_preserve_rules_and_handle_empty() {
        let mut details = BTreeSet::from([5, 10, 15, 25]);
        shift_btreeset(&mut details, &(10..20), 2, ShiftRule::StrictLeft);
        // 5 保留；10 与 15 落入 [10, 20) 丢弃；25 -> 25 - 10 + 2 = 17
        assert_eq!(details, BTreeSet::from([5, 17]));

        let mut previews: HashMap<usize, &str> =
            HashMap::from([(10, "at_start"), (15, "inside"), (20, "at_end"), (30, "after")]);
        shift_offset_map(&mut previews, &(10..20), 2, ShiftRule::StickyLeft);
        assert_eq!(previews.get(&10), Some(&"at_start"));
        assert!(!previews.contains_key(&15));
        assert_eq!(previews.get(&12), Some(&"at_end"));
        assert_eq!(previews.get(&22), Some(&"after"));

        let mut empty: HashMap<usize, u8> = HashMap::new();
        shift_offset_map(&mut empty, &(0..5), 1, ShiftRule::StickyLeft);
        assert!(empty.is_empty());
    }

    #[test]
    fn remap_offset_map_rekeys_all_entries() {
        let previews = HashMap::from([(10usize, "a"), (42usize, "b")]);
        let remapped = remap_offset_map(&previews, |pos| pos + 5);
        assert_eq!(remapped, HashMap::from([(15usize, "a"), (47usize, "b")]));
    }

    #[test]
    fn update_table_after_edit_stretches_selected_and_active_span_in_live_mode() {
        let mut table = TableState::default();
        table.selected = Some(TableState::selection_for(100..200, (1, 0)));
        table.active_span = Some(120..130);
        *table.locked_widths.borrow_mut() = Some(crate::features::table::LockedColWidths {
            table_start: 100,
            available_width: 600.0,
            col_count: 2,
            widths: vec![gpui::px(300.), gpui::px(300.)],
        });

        // Live 模式在 active_span 内插入 5 字节：推导新表范围 100..205，同步伸缩并解锁列宽
        let next = update_table_after_edit(&mut table, false, None, &(122..122), 5);
        assert_eq!(next, Some(100..205));
        assert_eq!(table.selected.unwrap().end, 205);
        assert_eq!(table.active_span, Some(120..135));
        assert!(table.locked_widths.borrow().is_none());

        // 删除超过单元格末尾长度时保持无下溢（受限到 span.start / sel.start）
        let next2 = update_table_after_edit(&mut table, false, None, &(120..135), 0);
        assert_eq!(next2, Some(100..190));
        assert_eq!(table.selected.unwrap().end, 190);
        assert_eq!(table.active_span, Some(120..120));
    }

    #[test]
    fn update_table_after_edit_skips_inference_in_source_mode_or_outside_span() {
        let mut table = TableState::default();
        table.selected = Some(TableState::selection_for(100..200, (0, 0)));
        table.active_span = Some(120..130);

        // Source 模式下不推导、不修改 selected/active_span
        assert_eq!(
            update_table_after_edit(&mut table, true, None, &(122..122), 4),
            None
        );
        assert_eq!(table.selected.unwrap().end, 200);
        assert_eq!(table.active_span, Some(120..130));

        // 活跃单元格之外的编辑不推导表格范围
        assert_eq!(
            update_table_after_edit(&mut table, false, None, &(50..55), 10),
            None
        );
        assert_eq!(table.selected.unwrap().end, 200);

        // 显式传入同起点 updated_table 时同步更新 sel.end，但 range 在 span 外不改 active_span
        let explicit = update_table_after_edit(&mut table, false, Some(100..210), &(140..150), 20);
        assert_eq!(explicit, Some(100..210));
        assert_eq!(table.selected.unwrap().end, 210);
        assert_eq!(table.active_span, Some(120..130));
    }
}
