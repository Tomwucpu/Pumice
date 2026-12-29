//! 文内查找纯算法：ASCII 大小写折叠、正则/全字/大小写选项与按行相交切片。

use std::ops::Range;

use regex::RegexBuilder;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FindOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub use_regex: bool,
}

/// 按给定查找选项执行文内检索（支持区分大小写、全字匹配与正则表达式）。
pub fn find_matches_with(
    text: &str,
    query: &str,
    options: FindOptions,
    limit: usize,
) -> Result<Vec<Range<usize>>, String> {
    if query.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    // 纯字面量且区分大小写走标准库 SIMD 子串检索快路径，免去每次 Regex 编译开销。
    if !options.use_regex && !options.whole_word && options.case_sensitive {
        let mut hits = Vec::new();
        for (start, matched) in text.match_indices(query) {
            hits.push(start..start + matched.len());
            if hits.len() >= limit {
                break;
            }
        }
        return Ok(hits);
    }
    let base = if options.use_regex {
        query.to_owned()
    } else {
        regex::escape(query)
    };
    let pattern = if options.whole_word {
        format!(r"\b(?:{base})\b")
    } else {
        base
    };
    let regex = RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .build()
        .map_err(|_| "无效的正则表达式".to_string())?;

    let mut hits = Vec::new();
    for m in regex.find_iter(text) {
        if m.start() == m.end() {
            continue;
        }
        hits.push(m.start()..m.end());
        if hits.len() >= limit {
            break;
        }
    }
    Ok(hits)
}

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
        let default = FindOptions::default();
        assert!(find_matches_with("abc", "", default, 10).unwrap().is_empty());
        assert!(find_matches_with("abc", "   ", default, 10).unwrap().is_empty());
        assert!(find_matches_with("abc", "a", default, 0).unwrap().is_empty());
    }

    #[test]
    fn ascii_case_is_folded() {
        assert_eq!(
            find_matches_with("Delta delta DELTA", "delta", FindOptions::default(), 8).unwrap(),
            vec![0..5, 6..11, 12..17]
        );
    }

    #[test]
    fn unicode_offsets_stay_on_char_boundaries() {
        let text = "增量解析的实现";
        let hits = find_matches_with(text, "解析", FindOptions::default(), 8).unwrap();
        assert_eq!(hits, vec![6..12]);
        assert!(text.is_char_boundary(hits[0].start) && text.is_char_boundary(hits[0].end));
    }

    #[test]
    fn limit_caps_hit_count() {
        assert_eq!(
            find_matches_with("aaaa", "a", FindOptions::default(), 2)
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn rows_only_see_intersecting_hits() {
        let hits = find_matches_with("one two one two", "two", FindOptions::default(), 8).unwrap();
        let ids: Vec<_> = hits_in_row(&hits, 4..11).map(|hit| hit.start).collect();
        assert_eq!(ids, vec![4]);
        let ids: Vec<_> = hits_in_row(&hits, 11..15).map(|hit| hit.start).collect();
        assert_eq!(ids, vec![12]);
        assert!(hits_in_row(&hits, 0..3).next().is_none());
    }

    #[test]
    fn find_matches_with_supports_case_word_and_regex_options() {
        let text = "Foo foo foobar FOO_1";
        let case_hits = find_matches_with(
            text,
            "Foo",
            FindOptions {
                case_sensitive: true,
                whole_word: false,
                use_regex: false,
            },
            10,
        )
        .unwrap();
        assert_eq!(case_hits, vec![0..3]);

        let word_hits = find_matches_with(
            text,
            "foo",
            FindOptions {
                case_sensitive: false,
                whole_word: true,
                use_regex: false,
            },
            10,
        )
        .unwrap();
        assert_eq!(word_hits, vec![0..3, 4..7]);

        let regex_hits = find_matches_with(
            text,
            r"FOO_\d+",
            FindOptions {
                case_sensitive: true,
                whole_word: false,
                use_regex: true,
            },
            10,
        )
        .unwrap();
        assert_eq!(regex_hits, vec![15..20]);

        assert!(find_matches_with(
            text,
            "[unclosed",
            FindOptions {
                use_regex: true,
                ..FindOptions::default()
            },
            10,
        )
        .is_err());
    }
}
