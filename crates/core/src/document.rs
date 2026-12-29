use std::ops::Range;

pub use ropey::Rope;
use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};

/// Unicode 定义的行终止符，`ropey` 的行切片会把它们带在末尾。
fn is_line_ending(ch: char) -> bool {
    matches!(
        ch,
        '\r' | '\n' | '\u{0085}' | '\u{2028}' | '\u{2029}' | '\u{000b}' | '\u{000c}'
    )
}

/// 字符词边界分类（区分空白、ASCII 标识符、CJK 文字与标点）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WordClass {
    Whitespace,
    WordAscii,
    Cjk,
    Punct,
}

fn is_cjk_word_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2FA1F
    )
}

fn word_class(ch: char) -> WordClass {
    if ch.is_whitespace() {
        WordClass::Whitespace
    } else if ch.is_ascii_alphanumeric() || ch == '_' {
        WordClass::WordAscii
    } else if is_cjk_word_char(ch) {
        WordClass::Cjk
    } else {
        WordClass::Punct
    }
}

/// 在纯字符串内按当前行词边界向前/向后跳跃，不跨行吞并换行符。
pub fn word_boundary_in_str(text: &str, offset: usize, forward: bool) -> usize {
    let mut at = offset.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let mut line_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    if line_end > line_start && text.as_bytes()[line_end - 1] == b'\r' {
        line_end -= 1;
    }
    if forward {
        if at >= line_end {
            return at;
        }
        let mut iter = text[at..line_end].char_indices().peekable();
        // 先跳过前导空白（若有），再跳过同一词类连续字符。
        while let Some(&(_, ch)) = iter.peek() {
            if word_class(ch) == WordClass::Whitespace {
                iter.next();
            } else {
                break;
            }
        }
        let Some(&(_, first)) = iter.peek() else {
            return line_end;
        };
        let target = word_class(first);
        iter.next();
        while let Some(&(idx, ch)) = iter.peek() {
            if word_class(ch) != target {
                return at + idx;
            }
            iter.next();
        }
        line_end
    } else {
        if at <= line_start {
            return at;
        }
        let mut iter = text[line_start..at].char_indices().rev().peekable();
        // 先跳过尾随空白（若有），再跳过同一词类连续字符。
        while let Some(&(_, ch)) = iter.peek() {
            if word_class(ch) == WordClass::Whitespace {
                iter.next();
            } else {
                break;
            }
        }
        let Some(&(_, first)) = iter.peek() else {
            return line_start;
        };
        let target = word_class(first);
        let mut last_idx = iter.next().map_or(0, |(idx, _)| idx);
        for (idx, ch) in iter {
            if word_class(ch) != target {
                break;
            }
            last_idx = idx;
        }
        line_start + last_idx
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn caret(offset: usize) -> Self {
        Self {
            anchor: offset,
            head: offset,
        }
    }

    pub fn range(self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
}

/// 撤销/重做操作对应的精确字节变更描述，供编辑器执行增量更新。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryChange {
    pub selection: Selection,
    /// 变更前文档中被替换的字节区间。
    pub range: Range<usize>,
    /// 写回新文本的字节长度。
    pub inserted_len: usize,
    /// 写回新文本是否不含换行符。
    pub inserted_single_line: bool,
}

/// 撤销/重做前的只读预检信息（不拷贝正文）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryPreview {
    pub range: Range<usize>,
    pub inserted_len: usize,
    pub inserted_single_line: bool,
    pub may_contain_picture: bool,
}

struct Edit {
    start: usize,
    removed: String,
    inserted: String,
    before: Selection,
    after: Selection,
    before_state: u64,
    after_state: u64,
}

/// 对应当前文档历史中的一个文本状态，可在异步保存完成后确认。
#[derive(Clone, Copy)]
pub struct DocumentSavePoint(u64);

pub struct Document {
    text: Rope,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    revision: u64,
    state: u64,
    saved_state: Option<u64>,
}

impl Document {
    pub fn new(text: &str) -> Self {
        Self {
            text: Rope::from_str(text),
            undo: Vec::new(),
            redo: Vec::new(),
            revision: 0,
            state: 0,
            saved_state: Some(0),
        }
    }

    pub fn snapshot(&self) -> Rope {
        self.text.clone()
    }
    pub fn rope(&self) -> &Rope {
        &self.text
    }
    pub fn chunks_in(&self, range: Range<usize>) -> impl Iterator<Item = &str> {
        self.text.byte_slice(range).chunks()
    }
    pub fn line_raw_bytes(&self, line: usize) -> usize {
        self.text.line(line).len_bytes()
    }
    pub fn overlay(&self, range: Range<usize>, inserted: &str) -> Self {
        let mut display = Self {
            text: self.snapshot(),
            ..Self::new("")
        };
        display.replace_bytes(range, inserted);
        display
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn len(&self) -> usize {
        self.text.len_bytes()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn is_dirty(&self) -> bool {
        self.saved_state != Some(self.state)
    }
    pub fn mark_saved(&mut self) {
        self.mark_saved_at(self.save_point());
    }
    pub fn save_point(&self) -> DocumentSavePoint {
        DocumentSavePoint(self.state)
    }
    pub fn mark_saved_at(&mut self, point: DocumentSavePoint) {
        self.saved_state = Some(point.0);
    }
    pub fn mark_recovered(&mut self) {
        self.saved_state = None;
    }
    pub fn line_count(&self) -> usize {
        self.text.len_lines()
    }
    pub fn line_at(&self, offset: usize) -> usize {
        self.text.byte_to_line(offset)
    }
    pub fn line_start(&self, line: usize) -> usize {
        self.text.line_to_byte(line)
    }

    /// 行末字节位置（不含行尾换行符），供排版层按行切片。
    pub fn line_end(&self, line: usize) -> usize {
        let start = self.text.line_to_byte(line);
        let slice = self.text.line(line);
        let mut bytes = slice.len_bytes();
        // 从行尾游标逆向扫描（chunk 内顺序访问），避免反复调用 `slice.char()` 触发树节点查找。
        for ch in slice.chars_at(slice.len_chars()).reversed() {
            if is_line_ending(ch) {
                bytes -= ch.len_utf8();
            } else {
                break;
            }
        }
        start + bytes
    }

    /// 逐块判断空行，超长段落在第一个非空白字处即可返回。
    pub fn is_blank_line(&self, line: usize) -> bool {
        self.text.line(line).chunks().all(|s| s.trim().is_empty())
    }

    pub fn floor_boundary(&self, offset: usize) -> usize {
        self.text
            .char_to_byte(self.text.byte_to_char(offset.min(self.len())))
    }

    pub fn line(&self, index: usize) -> (usize, String) {
        let offset = self.text.line_to_byte(index);
        (offset, self.text.line(index).to_string())
    }

    pub fn slice(&self, range: Range<usize>) -> String {
        self.text.byte_slice(range).to_string()
    }

    // UTF-16 只在系统输入法的接口上使用。
    pub fn to_utf16(&self, offset: usize) -> usize {
        self.text
            .char_to_utf16_cu(self.text.byte_to_char(offset.min(self.len())))
    }

    pub fn from_utf16(&self, offset: usize) -> usize {
        self.text.char_to_byte(
            self.text
                .utf16_cu_to_char(offset.min(self.text.len_utf16_cu())),
        )
    }

    /// 按词边界向前或向后移动（行内按空白/ASCII 词/CJK/标点切分，行首/行尾回退到单字素）。
    pub fn word_boundary(&self, offset: usize, forward: bool) -> usize {
        let at = self.floor_boundary(offset.min(self.len()));
        let line = self.line_at(at);
        let line_start = self.line_start(line);
        let line_end = self.line_end(line);
        if (!forward && at == line_start) || (forward && at == line_end) {
            return self.grapheme(at, forward);
        }
        let line_text = self.slice(line_start..line_end);
        line_start + word_boundary_in_str(&line_text, at - line_start, forward)
    }

    pub fn grapheme(&self, offset: usize, forward: bool) -> usize {
        let mut cursor = GraphemeCursor::new(offset, self.len(), true);
        let mut chunk = self.text.chunk_at_byte(offset);
        loop {
            let result = if forward {
                cursor.next_boundary(chunk.0, chunk.1)
            } else {
                cursor.prev_boundary(chunk.0, chunk.1)
            };
            match result {
                Ok(boundary) => return boundary.unwrap_or(offset),
                Err(GraphemeIncomplete::PrevChunk) => chunk = self.text.chunk_at_byte(chunk.1 - 1),
                Err(GraphemeIncomplete::NextChunk) => {
                    chunk = self.text.chunk_at_byte(chunk.1 + chunk.0.len())
                }
                Err(GraphemeIncomplete::PreContext(end)) => {
                    let (text, start, _, _) = self.text.chunk_at_byte(end - 1);
                    cursor.provide_context(&text[..end - start], start);
                }
                Err(GraphemeIncomplete::InvalidOffset) => return offset,
            }
        }
    }

    fn replace_bytes(&mut self, range: Range<usize>, text: &str) {
        let start = self.text.byte_to_char(range.start);
        let end = self.text.byte_to_char(range.end);
        self.text.remove(start..end);
        self.text.insert(start, text);
        self.revision += 1;
    }

    pub fn edit(
        &mut self,
        range: Range<usize>,
        inserted: &str,
        before: Selection,
        after: Selection,
    ) {
        let removed = self.slice(range.clone());
        if removed == inserted {
            return;
        }
        let start = range.start;
        let before_state = self.state;
        self.replace_bytes(range, inserted);
        self.state = self.revision;
        self.undo.push(Edit {
            start,
            removed,
            inserted: inserted.into(),
            before,
            after,
            before_state,
            after_state: self.state,
        });
        self.redo.clear();
    }

    /// 将视口锚点映射到撤销或重做后的原文，替换区内的锚点回到编辑起点。
    pub fn history_anchor(&self, offset: usize, redo: bool) -> usize {
        let change = if redo { self.redo.last() } else { self.undo.last() };
        let Some(change) = change else { return offset };
        let (old, new) = if redo {
            (change.removed.len(), change.inserted.len())
        } else {
            (change.inserted.len(), change.removed.len())
        };
        if offset <= change.start {
            offset
        } else if offset < change.start + old {
            change.start
        } else {
            offset - old + new
        }
    }

    /// 在执行 `undo` / `redo` 前预检将要发生的替换区间与特征（零正文拷贝）。
    pub fn peek_history(&self, redo: bool) -> Option<HistoryPreview> {
        let edit = if redo { self.redo.last()? } else { self.undo.last()? };
        let (old_len, new_text) = if redo {
            (edit.removed.len(), edit.inserted.as_str())
        } else {
            (edit.inserted.len(), edit.removed.as_str())
        };
        Some(HistoryPreview {
            range: edit.start..edit.start + old_len,
            inserted_len: new_text.len(),
            inserted_single_line: !new_text.contains('\n') && !new_text.contains('\r'),
            may_contain_picture: new_text.contains("![") || new_text.contains("<img"),
        })
    }

    pub fn undo_with_change(&mut self) -> Option<HistoryChange> {
        let edit = self.undo.pop()?;
        let range = edit.start..edit.start + edit.inserted.len();
        let inserted_len = edit.removed.len();
        let inserted_single_line = !edit.removed.contains('\n') && !edit.removed.contains('\r');
        self.replace_bytes(range.clone(), &edit.removed);
        self.state = edit.before_state;
        let selection = edit.before;
        self.redo.push(edit);
        Some(HistoryChange {
            selection,
            range,
            inserted_len,
            inserted_single_line,
        })
    }

    pub fn redo_with_change(&mut self) -> Option<HistoryChange> {
        let edit = self.redo.pop()?;
        let range = edit.start..edit.start + edit.removed.len();
        let inserted_len = edit.inserted.len();
        let inserted_single_line = !edit.inserted.contains('\n') && !edit.inserted.contains('\r');
        self.replace_bytes(range.clone(), &edit.inserted);
        self.state = edit.after_state;
        let selection = edit.after;
        self.undo.push(edit);
        Some(HistoryChange {
            selection,
            range,
            inserted_len,
            inserted_single_line,
        })
    }

    pub fn undo(&mut self) -> Option<Selection> {
        self.undo_with_change().map(|c| c.selection)
    }

    pub fn redo(&mut self) -> Option<Selection> {
        self.redo_with_change().map(|c| c.selection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_boundary_handles_ascii_cjk_punct_and_line_edges() {
        let doc = Document::new("hello_world foo  bar\n你好，世界！\nnext");
        // ASCII backward & forward
        let end_line0 = doc.line_end(0);
        assert_eq!(doc.word_boundary(end_line0, false), 17); // "bar"
        assert_eq!(doc.word_boundary(17, false), 12); // "foo  " -> "foo"
        assert_eq!(doc.word_boundary(12, false), 0); // "hello_world "
        assert_eq!(doc.word_boundary(0, true), 11); // "hello_world"
        assert_eq!(doc.word_boundary(11, true), 15); // " foo"
        assert_eq!(doc.word_boundary(15, true), end_line0); // "  bar"

        // CJK + CJK punctuation
        let l1 = doc.line_start(1);
        let l1_end = doc.line_end(1);
        let bang = l1 + "你好，世界".len();
        assert_eq!(doc.word_boundary(l1_end, false), bang); // "！"
        let world = l1 + "你好，".len();
        assert_eq!(doc.word_boundary(bang, false), world); // "世界"
        let comma = l1 + "你好".len();
        assert_eq!(doc.word_boundary(world, false), comma); // "，"
        assert_eq!(doc.word_boundary(comma, false), l1); // "你好"
        assert_eq!(doc.word_boundary(l1, true), comma);
        assert_eq!(doc.word_boundary(comma, true), world);

        // Line edges step across newline grapheme
        assert_eq!(doc.word_boundary(l1, false), end_line0);
        assert_eq!(doc.word_boundary(end_line0, true), l1);
    }

    #[test]
    fn undo_and_redo_with_change_report_exact_ranges() {
        let mut doc = Document::new("alpha\nbeta\ngamma");
        doc.edit(
            6..11,
            "",
            Selection { anchor: 6, head: 11 },
            Selection::caret(6),
        );
        assert_eq!(doc.snapshot().to_string(), "alpha\ngamma");

        let preview = doc.peek_history(false).unwrap();
        assert_eq!(preview.range, 6..6);
        assert_eq!(preview.inserted_len, 5);
        assert!(!preview.inserted_single_line);

        let undone = doc.undo_with_change().unwrap();
        assert_eq!(undone.range, 6..6);
        assert_eq!(undone.inserted_len, 5);
        assert_eq!(undone.selection, Selection { anchor: 6, head: 11 });
        assert_eq!(doc.snapshot().to_string(), "alpha\nbeta\ngamma");

        let redone = doc.redo_with_change().unwrap();
        assert_eq!(redone.range, 6..11);
        assert_eq!(redone.inserted_len, 0);
        assert!(redone.inserted_single_line);
        assert_eq!(doc.snapshot().to_string(), "alpha\ngamma");
    }

    #[test]
    fn marking_an_older_snapshot_saved_updates_the_dirty_state_after_undo() {
        let mut doc = Document::new("原文");
        let end = doc.len();
        doc.edit(
            end..end,
            "修改",
            Selection::caret(end),
            Selection::caret(end + "修改".len()),
        );
        let saved = doc.save_point();
        doc.undo().unwrap();
        assert!(!doc.is_dirty());

        doc.mark_saved_at(saved);
        assert!(doc.is_dirty());
        doc.redo().unwrap();
        assert!(!doc.is_dirty());
    }
}
