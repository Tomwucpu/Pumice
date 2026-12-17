use std::ops::Range;

use ropey::Rope;
use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};

/// Unicode 定义的行终止符，`ropey` 的行切片会把它们带在末尾。
fn is_line_ending(ch: char) -> bool {
    matches!(
        ch,
        '\r' | '\n' | '\u{0085}' | '\u{2028}' | '\u{2029}' | '\u{000b}' | '\u{000c}'
    )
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

struct Edit {
    start: usize,
    removed: String,
    inserted: String,
    before: Selection,
    after: Selection,
    before_state: u64,
    after_state: u64,
}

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
        self.saved_state = Some(self.state);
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

    pub fn undo(&mut self) -> Option<Selection> {
        let edit = self.undo.pop()?;
        self.replace_bytes(edit.start..edit.start + edit.inserted.len(), &edit.removed);
        self.state = edit.before_state;
        let selection = edit.before;
        self.redo.push(edit);
        Some(selection)
    }

    pub fn redo(&mut self) -> Option<Selection> {
        let edit = self.redo.pop()?;
        self.replace_bytes(edit.start..edit.start + edit.removed.len(), &edit.inserted);
        self.state = edit.after_state;
        let selection = edit.after;
        self.undo.push(edit);
        Some(selection)
    }
}
