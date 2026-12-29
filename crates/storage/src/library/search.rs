//! 跨文件正则/字面量全文搜索与命中行上下文裁剪。

use std::{
    collections::HashSet,
    fs,
    ops::Range,
    path::Path,
    sync::atomic::{AtomicBool, Ordering as AtomicOrdering},
};

use anyhow::{Context, Result};
use regex::RegexBuilder;

use super::{
    filter::{FileFilter, is_hidden, split_name_parts},
    scan::{relative_slash, should_skip_special_dir},
    sort::natural_cmp,
    types::{FileSearchGroup, MAX_EDITABLE_BYTES, SearchHit, SearchOptions},
};

/// 跨文件全文搜索扫描文件数上限。
const SEARCH_MAX_FILES: usize = 2000;
/// 跨文件全文搜索单文件命中条数上限。
const SEARCH_MAX_HITS_PER_FILE: usize = 50;
/// 跨文件全文搜索全局命中条数上限。
const SEARCH_MAX_TOTAL_HITS: usize = 1000;

/// 跨文件全文搜索（支持区分大小写、全字匹配与正则表达式，以及原子取消标记）。
pub fn search_folder(
    root: &Path,
    query: &str,
    options: &SearchOptions,
    filter: &FileFilter,
    cancel: &AtomicBool,
) -> Result<Vec<FileSearchGroup>> {
    if query.is_empty() {
        return Ok(Vec::new());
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
        .context("无效的正则表达式")?;

    let mut stack = vec![root.to_path_buf()];
    let mut visited = HashSet::new();
    let mut files = Vec::new();

    while let Some(dir) = stack.pop() {
        if cancel.load(AtomicOrdering::Relaxed) {
            return Ok(Vec::new());
        }
        if let Ok(canon) = fs::canonicalize(&dir)
            && !visited.insert(canon)
        {
            continue;
        }
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        for item in read_dir.flatten() {
            let Ok(file_type) = item.file_type() else {
                continue;
            };
            let path = item.path();
            let meta = item.metadata().ok();
            let name = item.file_name().to_string_lossy().into_owned();
            let rel_path = relative_slash(root, &path);
            let hidden = is_hidden(&path, meta.as_ref());

            if file_type.is_dir() {
                if should_skip_special_dir(&name) || !filter.allows_dir(&rel_path, &name, hidden) {
                    continue;
                }
                stack.push(path);
            } else if file_type.is_file() {
                if !filter.allows_file(&rel_path, &name, &path, hidden) {
                    continue;
                }
                if meta.as_ref().is_some_and(|m| m.len() > MAX_EDITABLE_BYTES) {
                    continue;
                }
                files.push((path, rel_path, name));
                if files.len() >= SEARCH_MAX_FILES {
                    break;
                }
            }
        }
        if files.len() >= SEARCH_MAX_FILES {
            break;
        }
    }

    files.sort_by(|a, b| natural_cmp(&a.1, &b.1));

    let mut groups = Vec::new();
    let mut total_hits = 0usize;

    for (path, rel_path, name) in files {
        if cancel.load(AtomicOrdering::Relaxed) || total_hits >= SEARCH_MAX_TOTAL_HITS {
            break;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        if bytes.len() as u64 > MAX_EDITABLE_BYTES {
            continue;
        }
        if bytes[..bytes.len().min(8192)].contains(&0) {
            continue;
        }
        let body_bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
        let Ok(text) = std::str::from_utf8(body_bytes) else {
            continue;
        };

        let mut file_hits = Vec::new();
        let mut offset = 0usize;
        for (line_idx, raw_line) in text.split_inclusive('\n').enumerate() {
            if (line_idx & 0x3f) == 0 && cancel.load(AtomicOrdering::Relaxed) {
                return Ok(Vec::new());
            }
            let line = raw_line.trim_end_matches(['\r', '\n']);
            for m in regex.find_iter(line) {
                if m.start() == m.end() {
                    continue;
                }
                let (line_text, highlight) = clip_search_line(line, m.start()..m.end());
                file_hits.push(SearchHit {
                    line_number: line_idx + 1,
                    byte_offset: offset + m.start(),
                    line_text,
                    highlight,
                });
                total_hits += 1;
                if file_hits.len() >= SEARCH_MAX_HITS_PER_FILE || total_hits >= SEARCH_MAX_TOTAL_HITS
                {
                    break;
                }
            }
            offset += raw_line.len();
            if file_hits.len() >= SEARCH_MAX_HITS_PER_FILE || total_hits >= SEARCH_MAX_TOTAL_HITS {
                break;
            }
        }

        if !file_hits.is_empty() {
            let (stem, ext) = split_name_parts(&name, false);
            groups.push(FileSearchGroup {
                path,
                rel_path,
                name,
                stem,
                ext,
                hits: file_hits,
            });
        }
    }

    Ok(groups)
}

pub(super) fn clip_search_line(line: &str, range: Range<usize>) -> (String, Range<usize>) {
    const MAX_CHARS: usize = 120;
    const LEAD_CHARS: usize = 32;
    let short_line = line.len() <= MAX_CHARS || line.chars().nth(MAX_CHARS).is_none();
    if short_line {
        let trimmed_start = line.len() - line.trim_start().len();
        let trimmed = line.trim();
        let start = range.start.saturating_sub(trimmed_start).min(trimmed.len());
        let end = range.end.saturating_sub(trimmed_start).min(trimmed.len());
        let start = floor_char_boundary(trimmed, start);
        let end = ceil_char_boundary(trimmed, end).max(start);
        return (trimmed.to_owned(), start..end);
    }

    let safe_start = floor_char_boundary(line, range.start);
    let mut byte_start = line[..safe_start]
        .char_indices()
        .rev()
        .nth(LEAD_CHARS.saturating_sub(1))
        .map_or(0, |(idx, _)| idx);
    let byte_end = line[byte_start..]
        .char_indices()
        .nth(MAX_CHARS)
        .map_or(line.len(), |(idx, _)| byte_start + idx);

    let prefix = if byte_start > 0 { "…" } else { "" };
    let suffix = if byte_end < line.len() { "…" } else { "" };
    let slice = &line[byte_start..byte_end];
    let trimmed_slice = slice.trim_start();
    byte_start += slice.len() - trimmed_slice.len();
    let trimmed_slice = trimmed_slice.trim_end();

    let mut result = String::with_capacity(prefix.len() + trimmed_slice.len() + suffix.len());
    result.push_str(prefix);
    result.push_str(trimmed_slice);
    result.push_str(suffix);

    let hl_start = prefix.len() + range.start.saturating_sub(byte_start).min(trimmed_slice.len());
    let hl_end = prefix.len() + range.end.saturating_sub(byte_start).min(trimmed_slice.len());
    let hl_start = floor_char_boundary(&result, hl_start);
    let hl_end = ceil_char_boundary(&result, hl_end).max(hl_start);
    (result, hl_start..hl_end)
}

fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    index = index.min(s.len());
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(s: &str, mut index: usize) -> usize {
    index = index.min(s.len());
    while index < s.len() && !s.is_char_boundary(index) {
        index += 1;
    }
    index
}
