//! 文内查找纯算法：ASCII 大小写折叠与按行相交切片。

use std::ops::Range;

/// 大小写不敏感的逐字节查找，只折叠 ASCII 大小写。
///
/// 非 ASCII 字节按原样比较：UTF-8 的首字节不会是延续字节，
/// 因此命中区间必然落在字符边界上，可以直接当作源文偏移使用。
pub fn find_matches(text: &str, query: &str, limit: usize) -> Vec<Range<usize>> {
    let query = query.trim();
    if query.is_empty() || limit == 0 {
        return Vec::new();
    }
    let haystack = text.as_bytes();
    let needle = query.as_bytes();
    let mut hits = Vec::new();
    let mut offset = 0;
    while offset + needle.len() <= haystack.len() {
        let matched = needle
            .iter()
            .enumerate()
            .all(|(i, want)| haystack[offset + i].eq_ignore_ascii_case(want));
        if matched {
            hits.push(offset..offset + needle.len());
            if hits.len() >= limit {
                break;
            }
            offset += needle.len();
        } else {
            offset += 1;
        }
    }
    hits
}

/// 取出与某一行（源文区间）相交的命中，按偏移有序。
pub fn hits_in_row<'a>(
    hits: &'a [Range<usize>],
    span: Range<usize>,
) -> impl Iterator<Item = &'a Range<usize>> + 'a {
    let first = hits.partition_point(|hit| hit.end <= span.start);
    let last = hits.partition_point(|hit| hit.start < span.end);
    hits[first..last].iter()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_query_matches_nothing() {
        assert!(find_matches("abc", "", 10).is_empty());
        assert!(find_matches("abc", "   ", 10).is_empty());
        assert!(find_matches("abc", "a", 0).is_empty());
    }

    #[test]
    fn ascii_case_is_folded() {
        assert_eq!(
            find_matches("Delta delta DELTA", "delta", 8),
            vec![0..5, 6..11, 12..17]
        );
    }

    #[test]
    fn unicode_offsets_stay_on_char_boundaries() {
        let text = "增量解析的实现";
        let hits = find_matches(text, "解析", 8);
        assert_eq!(hits, vec![6..12]);
        assert!(text.is_char_boundary(hits[0].start) && text.is_char_boundary(hits[0].end));
    }

    #[test]
    fn limit_caps_hit_count() {
        assert_eq!(find_matches("aaaa", "a", 2).len(), 2);
    }

    #[test]
    fn rows_only_see_intersecting_hits() {
        let hits = find_matches("one two one two", "two", 8);
        let ids: Vec<_> = hits_in_row(&hits, 4..11).map(|hit| hit.start).collect();
        assert_eq!(ids, vec![4]);
        let ids: Vec<_> = hits_in_row(&hits, 11..15).map(|hit| hit.start).collect();
        assert_eq!(ids, vec![12]);
        assert!(hits_in_row(&hits, 0..3).next().is_none());
    }
}
