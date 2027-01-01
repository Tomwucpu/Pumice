use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub use ropey::Rope;
use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};

/// 连续输入/删除合并为单条撤销记录的最大时间间隔。
const UNDO_COALESCE_WINDOW: Duration = Duration::from_millis(800);
/// 单次可参与合并的纯插入字符上限（覆盖单键输入与常见中文 IME 词组上屏，大段粘贴独立成步）。
const MAX_COALESCE_INSERT_CHARS: usize = 16;
/// 单次可参与合并的纯删除字符上限（覆盖单字素/短 Emoji 删除）。
const MAX_COALESCE_DELETE_CHARS: usize = 4;
/// 撤销栈上限，防止超长编辑会话内存无限增长。
const MAX_UNDO_ENTRIES: usize = 1000;

fn is_undo_break_punct(ch: char) -> bool {
    matches!(ch, '，' | '。' | '；' | '：' | '！' | '？' | '、')
}

fn is_single_line_chunk(s: &str, max_chars: usize) -> bool {
    !s.is_empty() && !s.contains(['\r', '\n']) && s.chars().count() <= max_chars
}

/// 判断相邻两次纯插入是否应合并为同一撤销组（遇空白/中文句读后的新词开新组）。
fn should_break_insert_group(prev_inserted: &str, next_inserted: &str) -> bool {
    let Some(prev_last) = prev_inserted.chars().next_back() else {
        return false;
    };
    let Some(next_first) = next_inserted.chars().next() else {
        return false;
    };
    (prev_last.is_whitespace() && !next_first.is_whitespace())
        || (is_undo_break_punct(prev_last)
            && !next_first.is_whitespace()
            && !is_undo_break_punct(next_first))
}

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
    timestamp: Instant,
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
    saved_barrier: AtomicU64,
    undo_sealed: bool,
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
            saved_barrier: AtomicU64::new(u64::MAX),
            undo_sealed: false,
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
        self.saved_barrier.store(self.state, Ordering::Relaxed);
        DocumentSavePoint(self.state)
    }
    pub fn mark_saved_at(&mut self, point: DocumentSavePoint) {
        self.saved_state = Some(point.0);
        if self.state == point.0 {
            self.undo_sealed = true;
        }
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
        self.edit_at(range, inserted, before, after, Instant::now());
    }

    fn edit_at(
        &mut self,
        range: Range<usize>,
        inserted: &str,
        before: Selection,
        after: Selection,
        now: Instant,
    ) {
        let removed = self.slice(range.clone());
        if removed == inserted {
            return;
        }
        let start = range.start;
        let before_state = self.state;
        self.replace_bytes(range, inserted);
        self.state = self.revision;
        let barrier = self.saved_barrier.load(Ordering::Relaxed);
        let merged = !self.undo_sealed
            && self.redo.is_empty()
            && self.undo.last_mut().is_some_and(|prev| {
                if prev.after != before
                    || prev.before.anchor != prev.before.head
                    || now.saturating_duration_since(prev.timestamp) > UNDO_COALESCE_WINDOW
                    || self.saved_state == Some(prev.after_state)
                    || prev.after_state == barrier
                {
                    return false;
                }
                // 1. 两次插入后光标都须紧跟插入末尾，自动配对括号单独撤销。
                if prev.removed.is_empty()
                    && removed.is_empty()
                    && is_single_line_chunk(&prev.inserted, usize::MAX)
                    && is_single_line_chunk(inserted, MAX_COALESCE_INSERT_CHARS)
                    && prev.start + prev.inserted.len() == start
                    && prev.after == Selection::caret(start)
                    && after == Selection::caret(start + inserted.len())
                    && !should_break_insert_group(&prev.inserted, inserted)
                {
                    prev.inserted.push_str(inserted);
                    prev.after = after;
                    prev.after_state = self.state;
                    prev.timestamp = now;
                    return true;
                }
                // 2. 连续纯删除合并（退格向前吞并与 Delete 原地向后吞并严格区分）。
                if prev.inserted.is_empty()
                    && inserted.is_empty()
                    && !prev.removed.is_empty()
                    && is_single_line_chunk(removed.as_str(), MAX_COALESCE_DELETE_CHARS)
                    && is_single_line_chunk(&prev.removed, usize::MAX)
                    && after == Selection::caret(start)
                {
                    if prev.before == Selection::caret(prev.start + prev.removed.len())
                        && before == Selection::caret(start + removed.len())
                        && start + removed.len() == prev.start
                    {
                        let mut combined = removed.clone();
                        combined.push_str(&prev.removed);
                        prev.start = start;
                        prev.removed = combined;
                        prev.after = after;
                        prev.after_state = self.state;
                        prev.timestamp = now;
                        return true;
                    }
                    if prev.before == Selection::caret(prev.start)
                        && before == Selection::caret(start)
                        && start == prev.start
                    {
                        prev.removed.push_str(&removed);
                        prev.after = after;
                        prev.after_state = self.state;
                        prev.timestamp = now;
                        return true;
                    }
                }
                false
            });
        if !merged {
            if self.undo.len() >= MAX_UNDO_ENTRIES {
                self.undo.remove(0);
            }
            self.undo.push(Edit {
                start,
                removed,
                inserted: inserted.into(),
                before,
                after,
                before_state,
                after_state: self.state,
                timestamp: now,
            });
        }
        self.undo_sealed = false;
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
        self.undo_sealed = true;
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
        self.undo_sealed = true;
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

    #[test]
    fn typing_coalesces_within_window_and_breaks_on_word_punctuation_or_pause() {
        let t0 = Instant::now();
        let mut doc = Document::new("");
        let mut pos = 0usize;
        for (i, ch) in "hello world".chars().enumerate() {
            let s = ch.to_string();
            let next = pos + s.len();
            doc.edit_at(
                pos..pos,
                &s,
                Selection::caret(pos),
                Selection::caret(next),
                t0 + Duration::from_millis((i as u64) * 50),
            );
            pos = next;
        }
        assert_eq!(doc.undo().unwrap(), Selection::caret("hello ".len()));
        assert_eq!(doc.snapshot().to_string(), "hello ");
        assert_eq!(doc.undo().unwrap(), Selection::caret(0));
        assert_eq!(doc.snapshot().to_string(), "");

        // 中文 IME 分词上屏：句中连续词合并，中文逗号后开新组。
        let t1 = t0 + Duration::from_secs(2);
        doc.edit_at(0..0, "你好", Selection::caret(0), Selection::caret(6), t1);
        doc.edit_at(6..6, "，", Selection::caret(6), Selection::caret(9), t1 + Duration::from_millis(80));
        doc.edit_at(9..9, "世界", Selection::caret(9), Selection::caret(15), t1 + Duration::from_millis(160));
        // 超过时间窗后即使同词也拆成独立撤销步。
        doc.edit_at(15..15, "啊", Selection::caret(15), Selection::caret(18), t1 + Duration::from_millis(1200));
        assert_eq!(doc.undo().unwrap(), Selection::caret(15));
        assert_eq!(doc.snapshot().to_string(), "你好，世界");
        assert_eq!(doc.undo().unwrap(), Selection::caret(9));
        assert_eq!(doc.snapshot().to_string(), "你好，");
        assert_eq!(doc.undo().unwrap(), Selection::caret(0));
        assert_eq!(doc.snapshot().to_string(), "");
    }

    #[test]
    fn auto_pair_is_a_separate_undo_step_from_typing_on_each_side() {
        let mut doc = Document::new("");
        let now = Instant::now();
        doc.edit_at(0..0, "x", Selection::caret(0), Selection::caret(1), now);
        doc.edit_at(1..1, "()", Selection::caret(1), Selection::caret(2), now);
        doc.edit_at(2..2, "y", Selection::caret(2), Selection::caret(3), now);

        assert_eq!(doc.undo(), Some(Selection::caret(2)));
        assert_eq!(doc.snapshot().to_string(), "x()");
        assert_eq!(doc.undo(), Some(Selection::caret(1)));
        assert_eq!(doc.snapshot().to_string(), "x");
        assert_eq!(doc.undo(), Some(Selection::caret(0)));
        assert_eq!(doc.snapshot().to_string(), "");
    }

    #[test]
    fn backspace_and_forward_delete_coalesce_separately() {
        let t0 = Instant::now();
        let mut doc = Document::new("abcd");
        doc.edit_at(3..4, "", Selection::caret(4), Selection::caret(3), t0);
        doc.edit_at(2..3, "", Selection::caret(3), Selection::caret(2), t0 + Duration::from_millis(60));
        assert_eq!(doc.snapshot().to_string(), "ab");
        assert_eq!(doc.undo().unwrap(), Selection::caret(4));
        assert_eq!(doc.snapshot().to_string(), "abcd");
        assert_eq!(doc.redo().unwrap(), Selection::caret(2));
        assert_eq!(doc.snapshot().to_string(), "ab");

        let t1 = t0 + Duration::from_secs(2);
        let mut doc2 = Document::new("abcd");
        doc2.edit_at(0..1, "", Selection::caret(0), Selection::caret(0), t1);
        doc2.edit_at(0..1, "", Selection::caret(0), Selection::caret(0), t1 + Duration::from_millis(60));
        assert_eq!(doc2.snapshot().to_string(), "cd");
        assert_eq!(doc2.undo().unwrap(), Selection::caret(0));
        assert_eq!(doc2.snapshot().to_string(), "abcd");
        assert_eq!(doc2.redo().unwrap(), Selection::caret(0));
        assert_eq!(doc2.snapshot().to_string(), "cd");

        // 退格与前向 Delete 混用不合并。
        let t2 = t0 + Duration::from_secs(4);
        let mut doc3 = Document::new("abcd");
        doc3.edit_at(1..2, "", Selection::caret(2), Selection::caret(1), t2);
        doc3.edit_at(1..2, "", Selection::caret(1), Selection::caret(1), t2 + Duration::from_millis(40));
        assert_eq!(doc3.snapshot().to_string(), "ad");
        assert_eq!(doc3.undo().unwrap(), Selection::caret(1));
        assert_eq!(doc3.snapshot().to_string(), "acd");
        assert_eq!(doc3.undo().unwrap(), Selection::caret(2));
        assert_eq!(doc3.snapshot().to_string(), "abcd");
    }

    #[test]
    fn coalescing_respects_save_points_cursor_moves_newlines_and_auto_pairs() {
        let t0 = Instant::now();
        let mut doc = Document::new("");
        doc.edit_at(0..0, "a", Selection::caret(0), Selection::caret(1), t0);
        let saved = doc.save_point();
        doc.edit_at(1..1, "b", Selection::caret(1), Selection::caret(2), t0 + Duration::from_millis(50));
        doc.mark_saved_at(saved);
        assert!(doc.is_dirty());
        assert_eq!(doc.undo().unwrap(), Selection::caret(1));
        assert_eq!(doc.snapshot().to_string(), "a");
        assert!(!doc.is_dirty());

        // 换行与自动配对括号不与后续输入合并。
        let t1 = t0 + Duration::from_secs(2);
        let mut doc2 = Document::new("");
        doc2.edit_at(0..0, "x", Selection::caret(0), Selection::caret(1), t1);
        doc2.edit_at(1..1, "\n", Selection::caret(1), Selection::caret(2), t1 + Duration::from_millis(40));
        doc2.edit_at(2..2, "()", Selection::caret(2), Selection::caret(3), t1 + Duration::from_millis(80));
        doc2.edit_at(3..3, "y", Selection::caret(3), Selection::caret(4), t1 + Duration::from_millis(120));
        assert_eq!(doc2.snapshot().to_string(), "x\n(y)");
        assert_eq!(doc2.undo().unwrap(), Selection::caret(3));
        assert_eq!(doc2.snapshot().to_string(), "x\n()");
        assert_eq!(doc2.undo().unwrap(), Selection::caret(2));
        assert_eq!(doc2.snapshot().to_string(), "x\n");
        assert_eq!(doc2.undo().unwrap(), Selection::caret(1));
        assert_eq!(doc2.snapshot().to_string(), "x");

        // 光标跳转打断合并。
        let t2 = t0 + Duration::from_secs(4);
        let mut doc3 = Document::new("ab");
        doc3.edit_at(0..0, "1", Selection::caret(0), Selection::caret(1), t2);
        doc3.edit_at(3..3, "2", Selection::caret(3), Selection::caret(4), t2 + Duration::from_millis(40));
        assert_eq!(doc3.undo().unwrap(), Selection::caret(3));
        assert_eq!(doc3.snapshot().to_string(), "1ab");
        assert_eq!(doc3.undo().unwrap(), Selection::caret(0));
        assert_eq!(doc3.snapshot().to_string(), "ab");
    }
}
