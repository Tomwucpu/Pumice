//! 源码行与超长行的 8 KiB UTF-8 分段显示索引。

use crate::{Document, ROW_CHUNK_BYTES as CHUNK_BYTES};

#[derive(Clone, Default)]
pub struct Rows {
    // 普通行不分配索引。只记录需要拆分排版的超长行。
    long: Vec<LongLine>,
}

#[derive(Clone)]
struct LongLine {
    line: usize,
    extra_before: usize,
    count: usize,
}

impl Rows {
    pub fn new(doc: &Document) -> Self {
        let mut long = Vec::new();
        let mut extra = 0usize;
        // 单次顺序扫描所有行：绝大多数行字节数不超过 `CHUNK_BYTES`，无需触发随机行定位或换行修剪。
        for (line, slice) in doc.rope().lines().enumerate() {
            let raw_bytes = slice.len_bytes();
            if raw_bytes <= CHUNK_BYTES {
                continue;
            }
            let mut trimmed_bytes = raw_bytes;
            for ch in slice.chars_at(slice.len_chars()).reversed() {
                if matches!(
                    ch,
                    '\r' | '\n' | '\u{0085}' | '\u{2028}' | '\u{2029}' | '\u{000b}' | '\u{000c}'
                ) {
                    trimmed_bytes -= ch.len_utf8();
                } else {
                    break;
                }
            }
            let count = trimmed_bytes.div_ceil(CHUNK_BYTES);
            if count > 1 {
                long.push(LongLine {
                    line,
                    extra_before: extra,
                    count,
                });
                extra += count - 1;
            }
        }
        Self { long }
    }

    pub fn update(&mut self, first: usize, old: usize, new: usize, doc: &Document) {
        let from = self.long.partition_point(|entry| entry.line < first);
        let to = self.long.partition_point(|entry| entry.line < first + old);
        for entry in &mut self.long[to..] {
            entry.line = entry.line - old + new;
        }
        let entries = (first..first + new).filter_map(|line| {
            if doc.line_raw_bytes(line) <= CHUNK_BYTES {
                return None;
            }
            let length = doc.line_end(line) - doc.line_start(line);
            let count = length.div_ceil(CHUNK_BYTES);
            (count > 1).then_some(LongLine {
                line,
                extra_before: 0,
                count,
            })
        });
        self.long.splice(from..to, entries);
        let mut extra = if from == 0 {
            0
        } else {
            let preceding = &self.long[from - 1];
            preceding.extra_before + preceding.count - 1
        };
        for entry in &mut self.long[from..] {
            entry.extra_before = extra;
            extra += entry.count - 1;
        }
    }

    pub fn count(&self, doc: &Document) -> usize {
        doc.line_count()
            + self
                .long
                .last()
                .map_or(0, |entry| entry.extra_before + entry.count - 1)
    }

    pub fn first(&self, line: usize) -> usize {
        let i = self.long.partition_point(|entry| entry.line < line);
        line + if i == 0 {
            0
        } else {
            let entry = &self.long[i - 1];
            entry.extra_before + entry.count - 1
        }
    }

    pub fn row(&self, doc: &Document, offset: usize) -> usize {
        let line = doc.line_at(offset);
        let first = self.first(line);
        let end = doc.line_end(line);
        let start = doc.line_start(line);
        let count = (end - start).div_ceil(CHUNK_BYTES).max(1);
        let chunk = ((offset.min(end) - start) / CHUNK_BYTES).min(count - 1);
        if chunk + 1 == count {
            return first + chunk;
        }
        let boundary = doc.floor_boundary(start + (chunk + 1) * CHUNK_BYTES);
        first + chunk + usize::from(offset >= boundary)
    }

    pub fn range(&self, doc: &Document, row: usize) -> (usize, std::ops::Range<usize>) {
        let i = self
            .long
            .partition_point(|entry| entry.line + entry.extra_before <= row);
        let (line, chunk) = if i == 0 {
            (row, 0)
        } else {
            let entry = &self.long[i - 1];
            let relative = row - entry.line - entry.extra_before;
            if relative < entry.count {
                (entry.line, relative)
            } else {
                (row - entry.extra_before - entry.count + 1, 0)
            }
        };
        let start = doc.line_start(line);
        let end = doc.line_end(line);
        (
            line,
            doc.floor_boundary(start + chunk * CHUNK_BYTES)
                ..doc.floor_boundary((start + (chunk + 1) * CHUNK_BYTES).min(end)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Selection;

    #[test]
    fn long_line_rows_keep_utf8_offsets_after_line_insertion() {
        let mid_line = format!("[img-badge]: data:image/png;base64,{}\nend", "A".repeat(1600));
        let mid_doc = Document::new(&mid_line);
        let mid_rows = Rows::new(&mid_doc);
        assert_eq!(mid_rows.count(&mid_doc), 2);
        assert_eq!(mid_rows.range(&mid_doc, 0).1, 0..mid_doc.line_end(0));

        let text = format!("a{}\nend", "中".repeat(CHUNK_BYTES / 3 + 64));
        let mut doc = Document::new(&text);
        let mut rows = Rows::new(&doc);
        let (_, first) = rows.range(&doc, 0);
        let (_, second) = rows.range(&doc, 1);
        assert_eq!(first.end, second.start);
        assert!(text.is_char_boundary(second.start));
        assert_eq!(rows.row(&doc, second.start), 1);
        doc.edit(0..0, "new\n", Selection::caret(0), Selection::caret(4));
        rows.update(0, 1, 2, &doc);
        assert_eq!(rows.range(&doc, 2).1.start, second.start + 4);
        assert_eq!(rows.range(&doc, rows.count(&doc) - 1).0, 2);
    }
}
