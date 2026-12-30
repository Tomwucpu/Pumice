//! 文内查找与替换纯算法：ASCII 大小写折叠、正则/全字/大小写选项、捕获组展开与按行相交切片。

use std::ops::Range;

use regex::{Regex, RegexBuilder};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FindOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub use_regex: bool,
}

/// 一次「全部替换」的最小连续编辑计划，可直接交给单次 `Document::edit` 实现单步撤销。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplaceAllPlan {
    pub range: Range<usize>,
    pub replacement: String,
    pub count: usize,
}

fn compile_find_regex(query: &str, options: FindOptions) -> Result<Regex, String> {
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
    RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .build()
        .map_err(|_| "无效的正则表达式".to_string())
}

/// 判断命中区间是否与已按起点排序的排除区间列表相交。
pub fn overlaps_sorted_ranges(hit: &Range<usize>, skip_ranges: &[Range<usize>]) -> bool {
    if skip_ranges.is_empty() {
        return false;
    }
    let idx = skip_ranges.partition_point(|r| r.end <= hit.start);
    skip_ranges
        .get(idx)
        .is_some_and(|r| r.start < hit.end && hit.start < r.end)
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
    let regex = compile_find_regex(query, options)?;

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

/// 计算单处命中在当前查找选项下的替换文本。
///
/// - 非正则模式按字面量返回 `replacement`（不解析 `$1`/`$$`）；
/// - 正则模式在完整 `text` 上按 `hit.start` 求值捕获组，保留 `\b`/`^`/`$` 等边界语境并支持 `$0`/`$1`/`${name}`/`$$`。
pub fn expand_replacement(
    text: &str,
    hit: Range<usize>,
    query: &str,
    replacement: &str,
    options: FindOptions,
) -> Result<String, String> {
    if !options.use_regex {
        return Ok(replacement.to_owned());
    }
    let regex = compile_find_regex(query, options)?;
    if hit.start <= hit.end
        && hit.end <= text.len()
        && text.is_char_boundary(hit.start)
        && text.is_char_boundary(hit.end)
    {
        if let Some(caps) = regex.captures_at(text, hit.start)
            && caps
                .get(0)
                .is_some_and(|m| m.start() == hit.start && m.end() == hit.end)
        {
            let mut out = String::new();
            caps.expand(replacement, &mut out);
            return Ok(out);
        }
        if let Some(caps) = regex.captures(&text[hit]) {
            let mut out = String::new();
            caps.expand(replacement, &mut out);
            return Ok(out);
        }
    }
    Ok(replacement.to_owned())
}

/// 扫描全文所有命中并生成「全部替换」的最小连续区间计划（不受高亮上限截断）。
///
/// `skip_ranges` 需按起点升序排列（如实时模式非空围栏代码块的开/闭行），相交命中将被跳过。
pub fn replace_all_matches(
    text: &str,
    query: &str,
    replacement: &str,
    options: FindOptions,
    skip_ranges: &[Range<usize>],
) -> Result<Option<ReplaceAllPlan>, String> {
    if query.is_empty() {
        return Ok(None);
    }

    let mut first_start: Option<usize> = None;
    let mut last_end = 0usize;
    let mut out = String::new();
    let mut count = 0usize;

    let mut push_literal = |hit: Range<usize>| {
        if overlaps_sorted_ranges(&hit, skip_ranges) {
            return;
        }
        if let Some(_) = first_start {
            out.push_str(&text[last_end..hit.start]);
        } else {
            first_start = Some(hit.start);
        }
        out.push_str(replacement);
        last_end = hit.end;
        count += 1;
    };

    if !options.use_regex && !options.whole_word && options.case_sensitive {
        for (start, matched) in text.match_indices(query) {
            push_literal(start..start + matched.len());
        }
    } else {
        let regex = compile_find_regex(query, options)?;
        if options.use_regex {
            for caps in regex.captures_iter(text) {
                let Some(m) = caps.get(0) else {
                    continue;
                };
                if m.start() == m.end() {
                    continue;
                }
                let hit = m.start()..m.end();
                if overlaps_sorted_ranges(&hit, skip_ranges) {
                    continue;
                }
                if first_start.is_some() {
                    out.push_str(&text[last_end..hit.start]);
                } else {
                    first_start = Some(hit.start);
                }
                caps.expand(replacement, &mut out);
                last_end = hit.end;
                count += 1;
            }
        } else {
            for m in regex.find_iter(text) {
                if m.start() == m.end() {
                    continue;
                }
                push_literal(m.start()..m.end());
            }
        }
    }

    Ok(first_start.map(|start| ReplaceAllPlan {
        range: start..last_end,
        replacement: out,
        count,
    }))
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

    #[test]
    fn expand_replacement_handles_literal_and_regex_capture_groups() {
        let text = "id=foo_42 next";
        // 非正则模式保持 $1 原样字面量。
        assert_eq!(
            expand_replacement(text, 3..9, "foo_42", "$1$$", FindOptions::default()).unwrap(),
            "$1$$"
        );
        // 正则模式展开 $1 / $2 / $$，并在完整文本上下文评估 \b。
        let opts = FindOptions {
            case_sensitive: true,
            whole_word: true,
            use_regex: true,
        };
        assert_eq!(
            expand_replacement(text, 3..9, r"([a-z]+)_(\d+)", "$2-$1-$$", opts).unwrap(),
            "42-foo-$"
        );
    }

    #[test]
    fn replace_all_matches_supports_options_captures_skip_ranges_and_unicode() {
        // 1. 大小写不敏感字面量替换，返回最小连续区间。
        let text = "prefix Alpha alpha ALPHA suffix";
        let plan = replace_all_matches(text, "alpha", "β", FindOptions::default(), &[])
            .unwrap()
            .unwrap();
        assert_eq!(plan.count, 3);
        assert_eq!(plan.range, 7..24);
        let mut applied = text.to_owned();
        applied.replace_range(plan.range, &plan.replacement);
        assert_eq!(applied, "prefix β β β suffix");

        // 2. 正则捕获组替换 + 跳过零宽与排除区间（如围栏代码块开闭行）。
        let fenced = "```rust\nlet x_1 = x_2;\n```";
        let skip = vec![0..7, 23..26];
        let plan = replace_all_matches(
            fenced,
            r"([a-z]+)_(\d+)",
            "$1[$2]",
            FindOptions {
                case_sensitive: true,
                whole_word: false,
                use_regex: true,
            },
            &skip,
        )
        .unwrap()
        .unwrap();
        assert_eq!(plan.count, 2);
        let mut out = fenced.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        assert_eq!(out, "```rust\nlet x[1] = x[2];\n```");

        // 3. 排除区间完全覆盖命中时返回 None。
        let plan = replace_all_matches("```rust\nbody\n```", "rust", "js", FindOptions::default(), &[0..7])
            .unwrap();
        assert!(plan.is_none());

        // 4. 非法正则返回错误。
        assert!(
            replace_all_matches(
                "abc",
                "(unclosed",
                "$1",
                FindOptions {
                    use_regex: true,
                    ..FindOptions::default()
                },
                &[],
            )
            .is_err()
        );
    }
}
