//! 文件列表自然排序与按目录分组排序。

use std::{cmp::Ordering, time::SystemTime};

use super::types::FileEntry;
use crate::settings::{SortBy, SortOrder};

/// 自然排序比较：ASCII 不区分大小写，连续数字按数值大小比较（避免 `10` 排在 `2` 前面）。
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ia = 0;
    let mut ib = 0;
    let ba = a.as_bytes();
    let bb = b.as_bytes();

    while ia < ba.len() && ib < bb.len() {
        if ba[ia].is_ascii_digit() && bb[ib].is_ascii_digit() {
            let start_a = ia;
            while ia < ba.len() && ba[ia].is_ascii_digit() {
                ia += 1;
            }
            let start_b = ib;
            while ib < bb.len() && bb[ib].is_ascii_digit() {
                ib += 1;
            }
            let digits_a = &a[start_a..ia];
            let digits_b = &b[start_b..ib];
            let trimmed_a = digits_a.trim_start_matches('0');
            let trimmed_b = digits_b.trim_start_matches('0');
            let ord = trimmed_a
                .len()
                .cmp(&trimmed_b.len())
                .then_with(|| trimmed_a.cmp(trimmed_b))
                // 数值相等时比较前导零长度（更多位数略靠后，保证全序确定性）。
                .then_with(|| digits_a.len().cmp(&digits_b.len()));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let ca = a[ia..].chars().next().unwrap();
            let cb = b[ib..].chars().next().unwrap();
            let ord = ca.to_ascii_lowercase().cmp(&cb.to_ascii_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
            ia += ca.len_utf8();
            ib += cb.len_utf8();
        }
    }

    ba.len().cmp(&bb.len()).then_with(|| a.cmp(b))
}

pub(super) fn compare_entry_core(
    a: &FileEntry,
    b: &FileEntry,
    sort_by: SortBy,
    sort_order: SortOrder,
) -> Ordering {
    let base = match sort_by {
        SortBy::Natural => natural_cmp(&a.name, &b.name),
        SortBy::Name => a
            .name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name)),
        SortBy::Modified => cmp_opt_time(a.modified, b.modified)
            .then_with(|| natural_cmp(&a.name, &b.name)),
        SortBy::Created => cmp_opt_time(a.created, b.created)
            .then_with(|| natural_cmp(&a.name, &b.name)),
    };
    let ordered = match sort_order {
        SortOrder::Asc => base,
        SortOrder::Desc => base.reverse(),
    };
    ordered.then_with(|| a.path.cmp(&b.path))
}

fn cmp_opt_time(a: Option<SystemTime>, b: Option<SystemTime>) -> Ordering {
    match (a, b) {
        (Some(ta), Some(tb)) => ta.cmp(&tb),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => Ordering::Equal,
    }
}

/// 按给定模式与分组选项对树或库条目排序。
pub fn sort_entries(
    entries: &mut [FileEntry],
    sort_by: SortBy,
    sort_order: SortOrder,
    group_by_folder: bool,
) {
    entries.sort_by(|a, b| {
        if group_by_folder {
            let dir_ord = (!a.is_dir)
                .cmp(&!b.is_dir)
                .then_with(|| natural_cmp(&a.rel_dir, &b.rel_dir));
            if dir_ord != Ordering::Equal {
                return dir_ord;
            }
        }
        compare_entry_core(a, b, sort_by, sort_order)
    });
}
