//! 表格 GFM 解析、序列化、原始单元格跨度与列宽分配。

use std::ops::Range;

pub use pulldown_cmark::Alignment;

use crate::{
    EditOptions, EditPlan, FormatCmd, Markdown, MarkdownOptions, Selection, markdown_to_html,
    plain_text_slice, plan_wrapped_block_selection_edit, table_to_clipboard_html,
};

/// 单单元格安全编辑补丁（支持最简表格最小改动保活、欠列行补齐与格尾反斜杠防护）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableCellEdit {
    /// 需要替换的文档绝对字节区间。
    pub patch_range: Range<usize>,
    /// 替换文本。
    pub replacement: String,
    /// 编辑完成后光标应停留的绝对字节偏移。
    pub next_caret: usize,
    /// 本次编辑造成的整张表格字节长度增量。
    pub table_delta: isize,
}

/// 单元格内容最小宽度（对齐 Typora 1.14.9 `base.css`: `table.md-table td { min-width: 32px }`）。
pub const TABLE_MIN_COL_WIDTH: f32 = 32.0;

/// 文档选区落入表格单个单元格内的有效文本片段（绝对字节偏移）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableCellSelectionSlice {
    pub row: usize,
    pub col: usize,
    /// 单元格完整编辑跨度（绝对字节偏移）。
    pub cell_span: Range<usize>,
    /// 选区与该单元格的交集区间（绝对字节偏移）。
    pub selected: Range<usize>,
}

/// 表格连续文本选区的多格式剪贴板提取结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableSelectionCopy {
    /// 默认文本（单格为选中原文，跨格为制表符/换行分隔的原文矩阵）。
    pub default_text: String,
    /// Markdown 文本（单格为选中 Markdown，跨格为规范 GFM 子表源码）。
    pub markdown: String,
    /// HTML 片段（单格为行内 HTML，跨格为 `<table>` HTML）。
    pub html: String,
    /// 纯文本（剥离行内 Markdown 语法，跨格以 `\t` 和 `\n` 分隔）。
    pub plain: String,
    /// 是否跨越了多个单元格。
    pub multi_cell: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    pub alignment: Vec<Alignment>,
    pub rows: Vec<Vec<String>>,
}

impl Table {
    pub fn parse(source: &str) -> Option<Self> {
        Self::parse_with(source, false)
    }

    /// 对标 Typora 1.14.9 解析 GFM 表格：
    /// - 自动剥离引用块（`> ` / `> > `）与列表缩进等续行容器前缀；
    /// - 拆列前保护行内代码（`` `...` ``）与可选行内公式（`$...$`）；
    /// - 按先 `\\` 后 `\|` 的规则处理转义管道符（`\\|` 拆列，`\|` 保留在格内）；
    /// - 超列行按表头列数截断显示、欠列行补空，不再因超列拒绝解析。
    pub fn parse_with(source: &str, inline_math: bool) -> Option<Self> {
        let parsed = parse_table_layout(source, inline_math)?;
        let cols = parsed.alignment.len();
        let mut rows = Vec::with_capacity(parsed.rows.len());
        for segs in parsed.rows {
            let mut row = Vec::with_capacity(cols);
            for (s, e) in segs.into_iter().take(cols) {
                row.push(source.get(s..e)?.trim().to_string());
            }
            row.resize(cols, String::new());
            rows.push(row);
        }
        Some(Self {
            alignment: parsed.alignment,
            rows,
        })
    }

    /// 提取表格首行与续行（分隔行及数据行）的容器前缀（如 `""` / `"> "` / `"> > "` / `"  "` / `"    > "`）。
    pub fn container_prefixes(source: &str) -> (&str, &str) {
        let lines = split_line_bounds(source);
        if lines.len() < 2 {
            return ("", "");
        }
        let (l0_s, l0_e) = lines[0];
        let (l1_s, l1_e) = lines[1];
        let line0 = &source[l0_s..l0_e];
        let line1 = &source[l1_s..l1_e];
        let (cont_len, quote_depth) = scan_known_table_container_prefix(line1);
        let first_len = if quote_depth > 0 {
            strip_leading_quote_markers_wide(line0, quote_depth)
        } else {
            0
        };
        (&line0[..first_len], &line1[..cont_len])
    }

    pub fn encode(&self, newline: &str) -> String {
        self.encode_with_prefixes("", "", newline)
    }

    /// 结合原表格切片的容器前缀编码，保留嵌套在引用块或列表中的行首前缀与末尾换行习惯。
    pub fn encode_for_source(&self, original_source: &str, newline: &str) -> String {
        let (first_prefix, cont_prefix) = Self::container_prefixes(original_source);
        let mut encoded = self.encode_with_prefixes(first_prefix, cont_prefix, newline);
        if !original_source.ends_with('\n') && encoded.ends_with(newline) {
            encoded.truncate(encoded.len() - newline.len());
        }
        encoded
    }

    fn encode_with_prefixes(&self, first_prefix: &str, cont_prefix: &str, newline: &str) -> String {
        let mut text = String::new();
        for (index, row) in self.rows.iter().enumerate() {
            text.push_str(if index == 0 { first_prefix } else { cont_prefix });
            append_row(&mut text, row.iter().map(String::as_str), newline);
            if index == 0 {
                text.push_str(cont_prefix);
                append_row(
                    &mut text,
                    self.alignment.iter().map(|value| match value {
                        Alignment::None => "---",
                        Alignment::Left => ":---",
                        Alignment::Center => ":---:",
                        Alignment::Right => "---:",
                    }),
                    newline,
                );
            }
        }
        text
    }

    /// 按东亚字符显示列宽美化表格源码，使所有列的 `|` 竖线垂直对齐。
    pub fn encode_pretty(&self, newline: &str) -> String {
        self.encode_pretty_with_prefixes("", "", newline)
    }

    /// 结合原表格切片的容器前缀美化源码，保留引用块/列表前缀与末尾换行习惯。
    pub fn encode_pretty_for_source(&self, original_source: &str, newline: &str) -> String {
        let (first_prefix, cont_prefix) = Self::container_prefixes(original_source);
        let mut pretty = self.encode_pretty_with_prefixes(first_prefix, cont_prefix, newline);
        if !original_source.ends_with('\n') && pretty.ends_with(newline) {
            pretty.truncate(pretty.len() - newline.len());
        }
        pretty
    }

    fn encode_pretty_with_prefixes(
        &self,
        first_prefix: &str,
        cont_prefix: &str,
        newline: &str,
    ) -> String {
        let cols = self.alignment.len();
        if cols == 0 {
            return String::new();
        }
        let mut col_widths = Vec::with_capacity(cols);
        for (c, align) in self.alignment.iter().enumerate() {
            let min_w = match align {
                Alignment::None => 3,
                Alignment::Left | Alignment::Right => 4,
                Alignment::Center => 5,
            };
            let max_cell = self
                .rows
                .iter()
                .filter_map(|row| row.get(c))
                .map(|cell| table_display_width(cell))
                .max()
                .unwrap_or(0);
            col_widths.push(max_cell.max(min_w));
        }

        let mut text = String::new();
        for (index, row) in self.rows.iter().enumerate() {
            text.push_str(if index == 0 { first_prefix } else { cont_prefix });
            text.push('|');
            for (c, &width) in col_widths.iter().enumerate() {
                let cell = row.get(c).map(String::as_str).unwrap_or("");
                let w = table_display_width(cell);
                let pad = width.saturating_sub(w);
                text.push(' ');
                text.push_str(cell);
                for _ in 0..pad {
                    text.push(' ');
                }
                text.push_str(" |");
            }
            text.push_str(newline);
            if index == 0 {
                text.push_str(cont_prefix);
                text.push('|');
                for (c, &width) in col_widths.iter().enumerate() {
                    text.push(' ');
                    match self.alignment[c] {
                        Alignment::None => {
                            for _ in 0..width {
                                text.push('-');
                            }
                        }
                        Alignment::Left => {
                            text.push(':');
                            for _ in 0..width.saturating_sub(1) {
                                text.push('-');
                            }
                        }
                        Alignment::Right => {
                            for _ in 0..width.saturating_sub(1) {
                                text.push('-');
                            }
                            text.push(':');
                        }
                        Alignment::Center => {
                            text.push(':');
                            for _ in 0..width.saturating_sub(2) {
                                text.push('-');
                            }
                            text.push(':');
                        }
                    }
                    text.push_str(" |");
                }
                text.push_str(newline);
            }
        }
        text
    }

    /// 判断表格所有行、所有单元格是否均为空白内容（对标 Typora `isTableEmpty`）。
    pub fn is_empty(&self) -> bool {
        self.rows
            .iter()
            .all(|row| row.iter().all(|cell| cell.trim().is_empty()))
    }

    /// 表格单单元格安全编辑（覆盖键入、IME、退格/删除、词删、`Shift+Enter`、粘贴、剪切）：
    /// - 欠列行编辑不存在的列时，先在行末补齐缺失的列分隔符再写入目标列；
    /// - 格尾写入奇数个反斜杠且紧邻列分隔 `|` 时自动补 1 个保护空格（光标停在保护空格之前）；
    /// - 最简无外竖线表格仅在清空首/末单元格会破坏列数或产生孤立 `|` 时，才最小改动为该行补齐外侧 `|`。
    pub fn edit_cell_in_source(
        source: &str,
        table_start: usize,
        row: usize,
        col: usize,
        edit_range: Range<usize>,
        replacement: &str,
        inline_math: bool,
    ) -> Option<TableCellEdit> {
        let parsed = parse_table_layout(source, inline_math)?;
        let cols = parsed.alignment.len();
        if row >= parsed.rows.len() || col >= cols || edit_range.start > edit_range.end {
            return None;
        }
        let lines = split_line_bounds(source);
        let phys_line = if row == 0 { 0 } else { row + 1 };
        let &(l_start, l_end) = lines.get(phys_line)?;
        let line_abs_start = table_start + l_start;
        let line_abs_end = table_start + l_end;
        if edit_range.start < line_abs_start || edit_range.end > line_abs_end {
            return None;
        }

        let original_line = source.get(l_start..l_end)?;
        let quote_depth = table_quote_depth(source);
        let prefix_len = strip_row_container_prefix(original_line, quote_depth);
        let raw_segs = &parsed.rows[row];

        // 1. 欠列行物化：目标列超出该行现有物理分段数时，先在行末补齐缺失槽位再写入。
        if col >= raw_segs.len() {
            if edit_range.is_empty() && replacement.is_empty() {
                return Some(TableCellEdit {
                    patch_range: edit_range.clone(),
                    replacement: String::new(),
                    next_caret: edit_range.start,
                    table_delta: 0,
                });
            }
            let trimmed_end = original_line.trim_end_matches([' ', '\t']).len();
            let mut line = original_line[..trimmed_end].to_owned();
            let content = line.get(prefix_len..).unwrap_or("").trim();
            let ends_pipe = content.ends_with('|') && !ends_with_escaped_pipe(content);
            if !ends_pipe {
                if !line.ends_with(' ') {
                    line.push(' ');
                }
                line.push('|');
            }
            for _ in raw_segs.len()..col {
                line.push_str("  |");
            }
            line.push(' ');
            let caret_local = line.len() + replacement.len();
            line.push_str(replacement);
            line.push_str(" |");

            let mut next_source = source.to_owned();
            next_source.replace_range(l_start..l_end, &line);
            let next_table = Self::parse_with(&next_source, inline_math)?;
            if next_table.rows.len() != parsed.rows.len() || next_table.alignment.len() != cols {
                return None;
            }
            let table_delta = line.len() as isize - (l_end - l_start) as isize;
            return Some(TableCellEdit {
                patch_range: line_abs_start..line_abs_end,
                replacement: line,
                next_caret: line_abs_start + caret_local,
                table_delta,
            });
        }

        // 2. 常规单格编辑：反斜杠防转义 + 最简表格外竖线最小改动保活。
        let local_s = edit_range.start - line_abs_start;
        let local_e = edit_range.end - line_abs_start;
        let prefix = original_line.get(..local_s)?;
        let suffix = original_line.get(local_e..)?;

        let mut repl = replacement.to_owned();
        let caret_advance = repl.len();
        let joined_bs = trailing_backslashes(prefix, &repl);
        let joined_backslash = joined_bs % 2 == 1;
        let prev_escaped_pipe = trailing_backslashes(original_line.get(..local_e)?, "") % 2 == 1;
        if suffix.starts_with('|') && prev_escaped_pipe && !joined_backslash {
            repl.push('\\');
        }
        if suffix.starts_with('|') && !prev_escaped_pipe && joined_backslash {
            repl.push(' ');
        }

        let mut line = original_line.to_owned();
        line.replace_range(local_s..local_e, &repl);
        let mut next_caret = edit_range.start + caret_advance;

        let original_content = original_line.get(prefix_len..).unwrap_or("").trim();
        let updated_content = line.get(prefix_len..).unwrap_or("").trim();
        let orig_starts_pipe = original_content.starts_with('|');
        let orig_ends_pipe =
            original_content.ends_with('|') && !ends_with_escaped_pipe(original_content);
        let upd_ends_pipe =
            updated_content.ends_with('|') && !ends_with_escaped_pipe(updated_content);

        let new_segs_len = split_row_segments(
            line.get(prefix_len..).unwrap_or(""),
            0,
            inline_math,
            Some(cols),
        )
        .map_or(0, |s| s.len());
        let expected_segs = raw_segs.len().min(cols);

        let mut add_left = !orig_starts_pipe
            && (updated_content.is_empty()
                || updated_content.starts_with('|')
                || (col == 0 && new_segs_len < expected_segs));
        let mut add_right = !orig_ends_pipe
            && (updated_content.is_empty()
                || upd_ends_pipe
                || (col + 1 == expected_segs && new_segs_len < expected_segs));

        // 若单边补齐前该行已无有效管道符（如 1 列表清空唯一单元格），补齐两侧外竖线保活。
        if !add_left && !add_right && !line_has_table_pipe(line.get(prefix_len..).unwrap_or(""), inline_math) {
            if !orig_starts_pipe {
                add_left = true;
            }
            if !orig_ends_pipe {
                add_right = true;
            }
        }

        let needs_whole_line = add_left || add_right;
        if add_left {
            line.insert_str(prefix_len, "| ");
            next_caret += 2;
        }
        if add_right {
            let trimmed_tail = line.trim_end_matches([' ', '\t']);
            let ends_directly_with_pipe =
                trimmed_tail.ends_with('|') && !ends_with_escaped_pipe(trimmed_tail);
            if ends_directly_with_pipe && line.len() == trimmed_tail.len() {
                // 如 `a|b` 清空 `b` 得到 `a|`，补 `"  |"` 保证编辑期 span 居中且光标落在格内。
                line.push_str("  |");
            } else {
                line.push_str(" |");
            }
        }

        let mut next_source = source.to_owned();
        if needs_whole_line {
            next_source.replace_range(l_start..l_end, &line);
        } else {
            let rel_s = l_start + local_s;
            let rel_e = l_start + local_e;
            next_source.replace_range(rel_s..rel_e, &repl);
        }
        let next_table = Self::parse_with(&next_source, inline_math)?;
        if next_table.rows.len() != parsed.rows.len() || next_table.alignment.len() != cols {
            return None;
        }
        if needs_whole_line {
            let next_spans = Self::raw_cell_spans_with(&next_source, inline_math);
            if let Some(rel) = next_spans.get(row).and_then(|r| r.get(col)) {
                let abs_s = table_start + rel.start;
                let abs_e = table_start + rel.end;
                next_caret = next_caret.clamp(abs_s, abs_e);
            }
            let table_delta = line.len() as isize - (l_end - l_start) as isize;
            Some(TableCellEdit {
                patch_range: line_abs_start..line_abs_end,
                replacement: line,
                next_caret,
                table_delta,
            })
        } else {
            let table_delta = repl.len() as isize - edit_range.len() as isize;
            Some(TableCellEdit {
                patch_range: edit_range,
                replacement: repl,
                next_caret,
                table_delta,
            })
        }
    }

    /// 将表后段落文本（支持多行软折行与含 `|` 内容）合并追加至表格最后一个单元格末尾：
    /// - 自动转义 `\n` → `<br>`、未转义 `|` → `\|`；
    /// - 自动兼容欠列末行、最简无外竖线表格与格尾反斜杠防护；
    /// - 返回 `(更新后的完整表格源码, 插入点绝对字节偏移)`，光标精准停在原末格末尾与新并入文本之间。
    pub fn append_to_last_cell_in_source(
        source: &str,
        table_start: usize,
        appended_text: &str,
        inline_math: bool,
    ) -> Option<(String, usize)> {
        let parsed = parse_table_layout(source, inline_math)?;
        let cols = parsed.alignment.len();
        let last_row = parsed.rows.len().checked_sub(1)?;
        let last_col = cols.checked_sub(1)?;
        let spans = Self::raw_cell_spans_with(source, inline_math);
        let last_span = spans.get(last_row)?.get(last_col)?.clone();
        let prev_cell_text = source.get(last_span.clone()).unwrap_or("");
        let escaped = Self::escape_cell_input(appended_text, prev_cell_text, true);
        let ins_abs = table_start + last_span.end;
        let cell_edit = Self::edit_cell_in_source(
            source,
            table_start,
            last_row,
            last_col,
            ins_abs..ins_abs,
            &escaped,
            inline_math,
        )?;
        let rel_s = cell_edit.patch_range.start.checked_sub(table_start)?;
        let rel_e = cell_edit.patch_range.end.checked_sub(table_start)?;
        let mut next_source = source.to_owned();
        next_source.replace_range(rel_s..rel_e, &cell_edit.replacement);
        // 光标停在原末格内容末尾与新并入文本之间（对标 Typora `2|hello`）。
        let caret = cell_edit.next_caret.saturating_sub(escaped.len());
        Some((next_source, caret))
    }

    pub fn grow(&mut self, rows: usize, columns: usize) {
        let columns = columns.max(self.alignment.len());
        self.alignment.resize(columns, Alignment::None);
        self.rows.resize_with(rows.max(self.rows.len()), Vec::new);
        for row in &mut self.rows {
            row.resize(columns, String::new());
        }
    }

    /// 设置指定列的对齐方式。
    pub fn set_alignment(&mut self, column: usize, alignment: Alignment) -> bool {
        let Some(slot) = self.alignment.get_mut(column) else {
            return false;
        };
        if *slot == alignment {
            return false;
        }
        *slot = alignment;
        true
    }

    /// 在 `index` 处插入空白行，超界时夹到末尾。
    pub fn insert_row(&mut self, index: usize) -> usize {
        let pos = index.min(self.rows.len());
        self.rows.insert(pos, vec![String::new(); self.alignment.len()]);
        pos
    }

    /// 删除指定行；保证表格至少保留 1 行。
    pub fn remove_row(&mut self, index: usize) -> bool {
        if self.rows.len() <= 1 || index >= self.rows.len() {
            return false;
        }
        self.rows.remove(index);
        true
    }

    /// 在 `index` 处插入空白列（默认无显式对齐），超界时夹到末尾。
    pub fn insert_column(&mut self, index: usize) -> usize {
        let pos = index.min(self.alignment.len());
        self.alignment.insert(pos, Alignment::None);
        for row in &mut self.rows {
            row.insert(pos, String::new());
        }
        pos
    }

    /// 删除指定列；保证表格至少保留 1 列。
    pub fn remove_column(&mut self, index: usize) -> bool {
        if self.alignment.len() <= 1 || index >= self.alignment.len() {
            return false;
        }
        self.alignment.remove(index);
        for row in &mut self.rows {
            if index < row.len() {
                row.remove(index);
            }
        }
        true
    }

    /// 移动任意行（含表头第 0 行）到目标下标。
    pub fn move_row(&mut self, from: usize, to: usize) -> bool {
        if from >= self.rows.len() || to >= self.rows.len() || from == to {
            return false;
        }
        let row = self.rows.remove(from);
        self.rows.insert(to, row);
        true
    }

    /// 移动任意列到目标下标，同步更新列对齐与每行单元格顺序。
    pub fn move_column(&mut self, from: usize, to: usize) -> bool {
        if from >= self.alignment.len() || to >= self.alignment.len() || from == to {
            return false;
        }
        let alignment = self.alignment.remove(from);
        self.alignment.insert(to, alignment);
        for row in &mut self.rows {
            if from < row.len() {
                let cell = row.remove(from);
                row.insert(to.min(row.len()), cell);
            }
        }
        true
    }

    /// 解析每个单元格内容在 `source` 中的相对字节范围（与 `rows` 行列下标一一对应）。
    pub fn cell_spans(source: &str) -> Vec<Vec<std::ops::Range<usize>>> {
        Self::cell_spans_with(source, false)
    }

    /// 结合行内公式开关解析每个单元格内容在 `source` 中的裁剪后字节范围。
    pub fn cell_spans_with(source: &str, inline_math: bool) -> Vec<Vec<std::ops::Range<usize>>> {
        let Some(parsed) = parse_table_layout(source, inline_math) else {
            return Vec::new();
        };
        let cols = parsed.alignment.len();
        let mut rows = Vec::with_capacity(parsed.rows.len());
        for (row_idx, segs) in parsed.rows.into_iter().enumerate() {
            let line_end = parsed.row_line_ends[row_idx];
            let mut current = Vec::with_capacity(cols);
            for (s, e) in segs.into_iter().take(cols) {
                let raw = source.get(s..e).unwrap_or("");
                let lead = raw.len() - raw.trim_start().len();
                let trail = raw.len() - raw.trim_end().len();
                let start = s + lead;
                let end = e.saturating_sub(trail).max(start);
                current.push(start..end);
            }
            if current.len() < cols {
                let fallback = current.last().map_or(line_end, |r| r.end);
                current.resize(cols, fallback..fallback);
            }
            rows.push(current);
        }
        rows
    }

    /// 解析每个单元格内容在 `source` 中的编辑期字节范围（与 `rows` 行列下标一一对应）。
    ///
    /// 与 [`Table::cell_spans`] 不同，本函数仅剥离管道符两侧各 1 个标准填充空格，
    /// 保留用户正在键入的前导/尾随空格，避免输入空格后光标掉出单元格区间。
    pub fn raw_cell_spans(source: &str) -> Vec<Vec<std::ops::Range<usize>>> {
        Self::raw_cell_spans_with(source, false)
    }

    /// 结合行内公式开关解析每个单元格在 `source` 中的编辑期字节范围（支持容器嵌套与 Typora 拆列）。
    pub fn raw_cell_spans_with(
        source: &str,
        inline_math: bool,
    ) -> Vec<Vec<std::ops::Range<usize>>> {
        let Some(parsed) = parse_table_layout(source, inline_math) else {
            return Vec::new();
        };
        let cols = parsed.alignment.len();
        let bytes = source.as_bytes();
        let mut rows = Vec::with_capacity(parsed.rows.len());
        for (row_idx, segs) in parsed.rows.into_iter().enumerate() {
            let line_end = parsed.row_line_ends[row_idx];
            let mut current = Vec::with_capacity(cols);
            for (mut s, mut e) in segs.into_iter().take(cols) {
                if s < e && bytes[s] == b' ' {
                    s += 1;
                }
                if e > s && bytes[e - 1] == b' ' {
                    e -= 1;
                }
                current.push(s..e);
            }
            if current.len() < cols {
                let fallback = current.last().map_or(line_end, |r| r.end);
                current.resize(cols, fallback..fallback);
            }
            rows.push(current);
        }
        rows
    }

    /// 对直接键入或粘贴到单元格光标处的文本做安全转义，避免破坏 GFM 表格结构。
    ///
    /// - 忽略 `\r`；
    /// - 将未转义的 `|` 转义为 `\|`（考虑前面已有反斜杠的数量及 `prev_text` 末尾的连续 `\`）；
    /// - `\n` 按 `newline_as_br` 替换为 `<br>` 或单个空格。
    pub fn escape_cell_input(text: &str, prev_text: &str, newline_as_br: bool) -> String {
        let mut out = String::with_capacity(text.len());
        let mut backslashes = prev_text
            .bytes()
            .rev()
            .take_while(|&b| b == b'\\')
            .count();
        for ch in text.chars() {
            match ch {
                '\r' => continue,
                '\n' => {
                    out.push_str(if newline_as_br { "<br>" } else { " " });
                    backslashes = 0;
                }
                '|' => {
                    if backslashes % 2 == 0 {
                        out.push_str("\\|");
                    } else {
                        out.push('|');
                    }
                    backslashes = 0;
                }
                '\\' => {
                    out.push('\\');
                    backslashes += 1;
                }
                _ => {
                    out.push(ch);
                    backslashes = 0;
                }
            }
        }
        out
    }

    pub fn cell_text(value: &str) -> String {
        let mut encoded = String::new();
        let mut escaped = false;
        for ch in value.trim().chars() {
            match ch {
                '\r' => continue,
                '\n' => encoded.push(' '),
                '|' if !escaped => encoded.push_str("\\|"),
                ch => encoded.push(ch),
            }
            escaped = ch == '\\' && !escaped;
        }
        encoded
    }

    /// 将制表符分隔的多行文本转换为 GFM 表格源码（首行作为表头）；不满足表格特征时返回 `None`。
    ///
    /// 要求至少 2 行、至少 2 列、每行列数一致且表头不含空白单元格（排除缩进代码片段）。
    pub fn from_tsv(text: &str, newline: &str) -> Option<String> {
        let trimmed = text.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return None;
        }
        let rows: Vec<Vec<&str>> = trimmed
            .lines()
            .map(|line| line.trim_end_matches('\r').split('\t').collect())
            .collect();
        let cols = rows.first()?.len();
        if rows.len() < 2 || cols < 2 || rows.iter().any(|row| row.len() != cols) {
            return None;
        }
        if rows[0].iter().any(|cell| cell.trim().is_empty()) {
            return None;
        }
        let table = Self {
            alignment: vec![Alignment::None; cols],
            rows: rows
                .into_iter()
                .map(|row| row.into_iter().map(Self::cell_text).collect())
                .collect(),
        };
        let mut encoded = table.encode(newline);
        if encoded.ends_with(newline) {
            encoded.truncate(encoded.len() - newline.len());
        }
        Some(encoded)
    }

    /// 按阅读顺序（逐行、从左到右）返回文档选区 `sel` 落入表格各单元格的有效切片。
    pub fn selection_slices(
        source: &str,
        table_start: usize,
        sel: Range<usize>,
    ) -> Vec<TableCellSelectionSlice> {
        Self::selection_slices_with(source, table_start, sel, false)
    }

    /// 结合行内公式开关按阅读顺序返回选区落入表格各单元格的有效切片。
    pub fn selection_slices_with(
        source: &str,
        table_start: usize,
        sel: Range<usize>,
        inline_math: bool,
    ) -> Vec<TableCellSelectionSlice> {
        if sel.is_empty() {
            return Vec::new();
        }
        let spans = Self::raw_cell_spans_with(source, inline_math);
        let mut out = Vec::new();
        for (row, cells) in spans.into_iter().enumerate() {
            for (col, rel) in cells.into_iter().enumerate() {
                let abs = (table_start + rel.start)..(table_start + rel.end);
                if abs.is_empty() {
                    if sel.contains(&abs.start) {
                        out.push(TableCellSelectionSlice {
                            row,
                            col,
                            cell_span: abs.clone(),
                            selected: abs,
                        });
                    }
                } else if sel.start < abs.end && abs.start < sel.end {
                    let s = sel.start.max(abs.start);
                    let e = sel.end.min(abs.end);
                    if s < e {
                        out.push(TableCellSelectionSlice {
                            row,
                            col,
                            cell_span: abs,
                            selected: s..e,
                        });
                    }
                }
            }
        }
        out
    }

    /// 在不破坏 GFM 表格管道符与分隔行结构的前提下，替换表内跨格或单格选区文本。
    ///
    /// - 将首个受触及单元格的选中片段替换为经安全转义的 `replacement`；
    /// - 其余受触及单元格仅清空各自被选中的文字片段；
    /// - 返回 `(更新后的完整表格源码, 新光标绝对字节偏移)`。
    pub fn replace_selection_in_table(
        source: &str,
        table_start: usize,
        sel: Range<usize>,
        replacement: &str,
    ) -> Option<(String, usize)> {
        Self::replace_selection_in_table_with(source, table_start, sel, replacement, false)
    }

    /// 结合行内公式开关替换表内跨格或单格选区文本，自动保留引用/列表容器前缀。
    pub fn replace_selection_in_table_with(
        source: &str,
        table_start: usize,
        sel: Range<usize>,
        replacement: &str,
        inline_math: bool,
    ) -> Option<(String, usize)> {
        let table_end = table_start + source.len();
        if sel.is_empty() || sel.start < table_start || sel.end > table_end {
            return None;
        }
        let quote_depth = table_quote_depth(source);
        let slices = Self::selection_slices_with(source, table_start, sel, inline_math);
        let first = slices.first()?;
        let mut caret = first.selected.start;
        let mut next = source.to_owned();
        for row in slices.chunk_by(|a, b| a.row == b.row).rev() {
            let first_in_row = row.first()?;
            let last_in_row = row.last()?;
            let first_offset = first_in_row.selected.start - table_start;
            let last_offset = last_in_row.selected.end - table_start;
            let line_start = source.get(..first_offset)?.rfind('\n').map_or(0, |i| i + 1);
            let line_len = source
                .get(last_offset..)?
                .find('\n')
                .unwrap_or(source.len() - last_offset);
            let mut line_end = last_offset + line_len;
            if line_end > line_start && source.as_bytes()[line_end - 1] == b'\r' {
                line_end -= 1;
            }
            let original = source.get(line_start..line_end)?;
            let prefix_len = strip_row_container_prefix(original, quote_depth);
            let mut line = original.to_owned();
            for slice in row.iter().rev() {
                let start = slice.selected.start - table_start - line_start;
                let end = slice.selected.end - table_start - line_start;
                let is_first = (slice.row, slice.col) == (first.row, first.col);
                let input = if is_first { replacement } else { "" };
                if start == end && input.is_empty() {
                    continue;
                }
                let prefix = original.get(..start)?;
                let suffix = original.get(end..)?;
                let mut escaped = Self::escape_cell_input(input, prefix, true);
                let joined_bs = trailing_backslashes(prefix, &escaped);
                let joined_backslash = joined_bs % 2 == 1;
                let escaped_pipe = trailing_backslashes(&original[..end], "") % 2 == 1;
                // 反斜杠奇数连写后紧邻 `|` 视为转义管道符；偶数连写后 `|` 视为列分隔符。
                if suffix.starts_with('|') && escaped_pipe && !joined_backslash {
                    escaped.push('\\');
                }
                if is_first {
                    caret += escaped.len();
                }
                if suffix.starts_with('|') && !escaped_pipe && joined_backslash {
                    escaped.push(' ');
                }
                line.replace_range(start..end, &escaped);
            }
            if line == original {
                continue;
            }
            // 清空首尾格后补上缺失的外侧管道符，保留容器前缀及其余行原有的写法。
            let original_content = original.get(prefix_len..).unwrap_or("").trim();
            let updated_content = line.get(prefix_len..).unwrap_or("").trim();
            let orig_ends_pipe =
                original_content.ends_with('|') && !ends_with_escaped_pipe(original_content);
            let upd_ends_pipe =
                updated_content.ends_with('|') && !ends_with_escaped_pipe(updated_content);
            let add_left = !original_content.starts_with('|')
                && (updated_content.is_empty() || updated_content.starts_with('|'));
            let add_right = !orig_ends_pipe && (updated_content.is_empty() || upd_ends_pipe);
            if add_left {
                line.insert_str(prefix_len, "| ");
                if first_in_row.row == first.row {
                    caret += 2;
                }
            }
            if add_right {
                line.push_str(" |");
            }
            next.replace_range(line_start..line_end, &line);
        }
        if Self::parse_with(&next, inline_math).is_none() {
            return None;
        }
        Some((next, caret))
    }

    /// 对表内跨格文本选区逐格应用行内格式命令（加粗/斜体/行内代码/删除线/下划线/高亮/上下标/链接/清除格式）。
    ///
    /// 返回 `(更新后的完整表格源码, 更新后的连续选区绝对字节区间)`。
    pub fn format_selection_in_table(
        source: &str,
        table_start: usize,
        sel: Range<usize>,
        cmd: FormatCmd,
        md_opts: MarkdownOptions,
    ) -> Option<(String, Range<usize>)> {
        Self::format_selection_in_table_with(
            source,
            table_start,
            sel,
            cmd,
            md_opts,
            crate::EditOptions::default(),
        )
    }

    /// 携带编辑选项（`EditOptions`）对表内跨格文本选区逐格应用行内格式命令。
    pub fn format_selection_in_table_with(
        source: &str,
        table_start: usize,
        sel: Range<usize>,
        cmd: FormatCmd,
        md_opts: MarkdownOptions,
        edit_opts: crate::EditOptions,
    ) -> Option<(String, Range<usize>)> {
        let is_inline = matches!(
            cmd,
            FormatCmd::Bold
                | FormatCmd::Italic
                | FormatCmd::Underline
                | FormatCmd::Code
                | FormatCmd::Strike
                | FormatCmd::Highlight
                | FormatCmd::Superscript
                | FormatCmd::Subscript
                | FormatCmd::Link
                | FormatCmd::ClearFormat
        );
        if !is_inline {
            return None;
        }
        let table_end = table_start + source.len();
        if sel.is_empty() || sel.start < table_start || sel.end > table_end {
            return None;
        }
        let slices: Vec<TableCellSelectionSlice> =
            Self::selection_slices_with(source, table_start, sel, md_opts.inline_math)
                .into_iter()
                .filter(|s| !s.selected.is_empty())
                .collect();
        if slices.is_empty() {
            return None;
        }

        struct PlannedCell {
            cell_rel: Range<usize>,
            replacement: String,
            new_local_start: usize,
            new_local_end: usize,
            delta: isize,
        }

        let mut planned = Vec::with_capacity(slices.len());
        let mut any_changed = false;
        for slice in &slices {
            let cell_rel_s = slice.cell_span.start.checked_sub(table_start)?;
            let cell_rel_e = slice.cell_span.end.checked_sub(table_start)?;
            let cell_str = source.get(cell_rel_s..cell_rel_e)?;
            let local_s = slice.selected.start - slice.cell_span.start;
            let local_e = slice.selected.end - slice.cell_span.start;
            let md = Markdown::parse_with(cell_str, md_opts);
            let plan = crate::plan_format_with(
                cell_str,
                Selection {
                    anchor: local_s,
                    head: local_e,
                },
                &md,
                cmd,
                edit_opts.clone(),
            );
            let mut next_cell = cell_str.to_owned();
            if !plan.range.is_empty() || !plan.replacement.is_empty() {
                next_cell.replace_range(plan.range.clone(), &plan.replacement);
                any_changed = true;
            }
            let plan_sel = plan.selection.range();
            let delta = next_cell.len() as isize - cell_str.len() as isize;
            planned.push(PlannedCell {
                cell_rel: cell_rel_s..cell_rel_e,
                replacement: next_cell,
                new_local_start: plan_sel.start,
                new_local_end: plan_sel.end,
                delta,
            });
        }
        if !any_changed {
            return None;
        }

        let mut next = source.to_owned();
        for item in planned.iter().rev() {
            next.replace_range(item.cell_rel.clone(), &item.replacement);
        }
        if Self::parse_with(&next, md_opts.inline_math).is_none() {
            return None;
        }

        let first = planned.first()?;
        let new_start = table_start + first.cell_rel.start + first.new_local_start;
        let last = planned.last()?;
        let prior_delta: isize = planned[..planned.len() - 1].iter().map(|p| p.delta).sum();
        let new_end = ((table_start + last.cell_rel.start + last.new_local_end) as isize
            + prior_delta)
            .max(new_start as isize) as usize;
        Some((next, new_start..new_end))
    }

    /// 提取表内连续文本选区的多格式剪贴板内容（单格为行内片段，跨格为 TSV + GFM 子表 + HTML 表格）。
    pub fn extract_selection_clipboard(
        source: &str,
        table_start: usize,
        sel: Range<usize>,
        md_opts: MarkdownOptions,
    ) -> Option<TableSelectionCopy> {
        let table_end = table_start + source.len();
        if sel.is_empty() || sel.start < table_start || sel.end > table_end {
            return None;
        }
        let slices = Self::selection_slices_with(source, table_start, sel, md_opts.inline_math);
        if slices.is_empty() {
            return None;
        }
        if slices.len() == 1 {
            let s = &slices[0];
            let rel = (s.selected.start - table_start)..(s.selected.end - table_start);
            let raw = source.get(rel)?.to_owned();
            let md = Markdown::parse_with(&raw, md_opts);
            let plain = plain_text_slice(&raw, &md, 0..raw.len());
            let html = markdown_to_html(&raw, md_opts);
            return Some(TableSelectionCopy {
                default_text: raw.clone(),
                markdown: raw,
                html,
                plain,
                multi_cell: false,
            });
        }

        let parsed = Self::parse_with(source, md_opts.inline_math)?;
        let min_r = slices.iter().map(|s| s.row).min()?;
        let max_r = slices.iter().map(|s| s.row).max()?;
        let min_c = slices.iter().map(|s| s.col).min()?;
        let max_c = slices.iter().map(|s| s.col).max()?;
        let col_count = max_c - min_c + 1;
        let row_count = max_r - min_r + 1;

        let mut default_rows: Vec<Vec<String>> = Vec::new();
        let mut plain_rows: Vec<Vec<String>> = Vec::new();
        let mut sub_rows = vec![vec![String::new(); col_count]; row_count];
        let mut last_row: Option<usize> = None;

        for slice in &slices {
            let rel = (slice.selected.start - table_start)..(slice.selected.end - table_start);
            let raw = source.get(rel).unwrap_or("");
            let md = Markdown::parse_with(raw, md_opts);
            let plain = plain_text_slice(raw, &md, 0..raw.len());
            if last_row != Some(slice.row) {
                default_rows.push(Vec::new());
                plain_rows.push(Vec::new());
                last_row = Some(slice.row);
            }
            default_rows.last_mut().unwrap().push(raw.to_owned());
            plain_rows.last_mut().unwrap().push(plain);
            sub_rows[slice.row - min_r][slice.col - min_c] = Self::cell_text(raw);
        }

        let default_text = default_rows
            .into_iter()
            .map(|r| r.join("\t"))
            .collect::<Vec<_>>()
            .join("\n");
        let plain = plain_rows
            .into_iter()
            .map(|r| r.join("\t"))
            .collect::<Vec<_>>()
            .join("\n");

        let alignment = (min_c..=max_c)
            .map(|c| parsed.alignment.get(c).copied().unwrap_or(Alignment::None))
            .collect();
        let sub_table = Self {
            alignment,
            rows: sub_rows,
        };
        let markdown = sub_table.encode("\n").trim_end_matches('\n').to_owned();
        let html = table_to_clipboard_html(&sub_table, md_opts);

        Some(TableSelectionCopy {
            default_text,
            markdown,
            html,
            plain,
            multi_cell: true,
        })
    }
}

/// 从 `pos` 向前统计至多 `max_count` 个连续换行符（兼容 `\r\n` 与 `\n`），返回 `(起始偏移, 换行数量)`。
fn count_preceding_newlines(text: &str, pos: usize, max_count: usize) -> (usize, usize) {
    let bytes = text.as_bytes();
    let mut scan = pos.min(bytes.len());
    let mut count = 0usize;
    while count < max_count && scan > 0 {
        if scan >= 2 && &bytes[scan - 2..scan] == b"\r\n" {
            scan -= 2;
            count += 1;
        } else if bytes[scan - 1] == b'\n' {
            scan -= 1;
            count += 1;
        } else {
            break;
        }
    }
    (scan, count)
}

/// 从 `pos` 向后统计至多 `max_count` 个连续换行符（兼容 `\r\n` 与 `\n`），返回 `(结束偏移, 换行数量)`。
fn count_following_newlines(text: &str, pos: usize, max_count: usize) -> (usize, usize) {
    let mut scan = pos.min(text.len());
    let mut count = 0usize;
    while count < max_count && scan < text.len() {
        if text[scan..].starts_with("\r\n") {
            scan += 2;
            count += 1;
        } else if text[scan..].starts_with('\n') {
            scan += 1;
            count += 1;
        } else {
            break;
        }
    }
    (scan, count)
}

/// 跨表格边界选区编辑（支持表外→表内、表内→表外、跨双表及选区覆写）：
/// - 仅在非空选区与至少一张表部分相交（且不是单表内部选区）时生效；
/// - 若所有相交表格均被选区完整覆盖，返回 `None` 交由常规块级选区删除整体删表并拼接上下段落。
pub fn plan_cross_table_selection_edit(
    text: &str,
    sel: Selection,
    md: &Markdown,
    inline_math: bool,
    insert_text: &str,
) -> Option<EditPlan> {
    let r = sel.range();
    let (s, e) = (r.start, r.end);
    if s >= e || e > text.len() {
        return None;
    }
    let hit_tables: Vec<Range<usize>> = md
        .tables
        .iter()
        .filter(|t| t.start < e && s < t.end)
        .cloned()
        .collect();
    if hit_tables.is_empty() {
        return None;
    }
    // 单表内部选区（含单格/跨格）交由表格内部编辑处理。
    if hit_tables.len() == 1 && hit_tables[0].start <= s && e <= hit_tables[0].end {
        return None;
    }
    // 所有相交表格均被选区完整覆盖时，交由常规选区删除整体删表并拼接上下段落。
    if hit_tables.iter().all(|t| s <= t.start && t.end <= e) {
        return None;
    }

    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let first_tbl = hit_tables.first()?;
    let last_tbl = hit_tables.last()?;
    let starts_in_first = first_tbl.start < s && s < first_tbl.end;
    let ends_in_last = last_tbl.start < e && e < last_tbl.end;
    let opts = EditOptions::default();
    let edit_wrapped = |anchor, head, insertion: &str| {
        plan_wrapped_block_selection_edit(text, Selection { anchor, head }, md, &opts, insertion)
    };

    // 辅助：清理表格中某段选区（允许返回原表，如选区仅擦过外侧竖线未触及单元格）。
    let clean_table_range = |tbl: &Range<usize>, range: Range<usize>, repl: &str| -> (String, Option<usize>) {
        let src = &text[tbl.clone()];
        if let Some((next, caret)) =
            Table::replace_selection_in_table_with(src, tbl.start, range, repl, inline_math)
        {
            (next, Some(caret))
        } else {
            (src.to_owned(), None)
        }
    };

    let first_cell_offset_in = |tbl_src: &str| -> usize {
        Table::raw_cell_spans_with(tbl_src, inline_math)
            .first()
            .and_then(|r| r.first())
            .map_or(0, |span| span.start)
    };

    // 1. 表外上方 → 表内（或跨过前若干整表后落入末表内部）
    if !starts_in_first && ends_in_last {
        let t = last_tbl;
        let t_line_start = text[..t.start].rfind('\n').map_or(0, |i| i + 1);
        let t_prefix = &text[t_line_start..t.start];
        let (cleaned_tbl, _) = clean_table_range(t, t.start..e, "");

        // 表前选区可能始于隐藏围栏的正文，先重建该端，再接上清理过的表格。
        if let Some(mut plan) = edit_wrapped(s, t_line_start, insert_text)
            && plan.range.end == t_line_start
        {
            let (remaining, trailing) =
                count_preceding_newlines(&plan.replacement, plan.replacement.len(), 2);
            let (_, leading) = if remaining == 0 {
                count_preceding_newlines(text, plan.range.start, 2 - trailing)
            } else {
                (0, 0)
            };
            if !plan.replacement.is_empty() || plan.range.start != 0 {
                plan.replacement.push_str(&nl.repeat(2 - trailing - leading));
            } else {
                plan.selection = Selection::caret(t_prefix.len() + first_cell_offset_in(&cleaned_tbl));
            }
            plan.range.end = t.end;
            plan.replacement.push_str(t_prefix);
            plan.replacement.push_str(&cleaned_tbl);
            return Some(plan);
        }

        let s_at_line_start = s == 0 || text[..s].ends_with('\n');
        let keep_prefix_block = !insert_text.is_empty() || !s_at_line_start;
        if keep_prefix_block {
            // 保留表前分隔换行（至多 2 个换行），避免后续表格黏连到表前剩余行。
            let (raw_sep_start, sep_nl) = count_preceding_newlines(text, t_line_start, 2);
            let sep_start = raw_sep_start.max(s);
            let sep = if sep_nl > 0 && sep_start < t_line_start {
                &text[sep_start..t_line_start]
            } else {
                nl
            };
            let replacement = format!("{insert_text}{sep}{t_prefix}{cleaned_tbl}");
            let caret = s + insert_text.len();
            return Some(EditPlan {
                range: s..t.end,
                replacement,
                selection: Selection::caret(caret),
                expand_owner: None,
            });
        }
        // 表外从行首起完整删除且无插入文本：移除多余表前空行，光标落入目标表首格起点。
        let replacement = format!("{t_prefix}{cleaned_tbl}");
        let caret = s + t_prefix.len() + first_cell_offset_in(&cleaned_tbl);
        return Some(EditPlan {
            range: s..t.end,
            replacement,
            selection: Selection::caret(caret),
            expand_owner: None,
        });
    }

    // 2. 表内 → 表外下方（或跨过后续整表到达表外下方）
    if starts_in_first && !ends_in_last {
        let t = first_tbl;
        let (cleared_empty, _) = clean_table_range(t, s..t.end, "");
        let becomes_empty = Table::parse_with(&cleared_empty, inline_math)
            .is_some_and(|parsed| parsed.is_empty());
        if becomes_empty {
            let t_line_start = text[..t.start].rfind('\n').map_or(0, |i| i + 1);
            if let Some(plan) = edit_wrapped(t_line_start, e, insert_text) {
                return Some(plan);
            }
            let mut del_start = t_line_start;
            let mut del_end = e;
            if insert_text.is_empty() {
                if text[e..].trim().is_empty() {
                    del_end = text.len();
                    if del_start > 0 {
                        let (scan, nl_count) = count_preceding_newlines(text, del_start, 2);
                        if nl_count > 0 {
                            del_start = if text[..scan].trim().is_empty() {
                                0
                            } else {
                                scan
                            };
                        }
                    }
                } else {
                    // 表后仍有内容且选区止于行尾：折叠选区末多余的段间空行，防止前后各留一套空行形成双空段。
                    let (after_nl_end, after_nl_count) = count_following_newlines(text, e, 2);
                    if after_nl_count > 0 {
                        let (_, before_nl_count) = count_preceding_newlines(text, del_start, 2);
                        if del_start == 0 || before_nl_count >= 2 {
                            del_end = after_nl_end;
                        } else if after_nl_count == 1 {
                            del_end = after_nl_end;
                        }
                    }
                }
            }
            return Some(EditPlan {
                range: del_start..del_end,
                replacement: insert_text.to_owned(),
                selection: Selection::caret(del_start + insert_text.len()),
                expand_owner: None,
            });
        }

        let (updated_tbl, maybe_caret) = clean_table_range(t, s..t.end, insert_text);
        let next_caret = maybe_caret.unwrap_or(s);
        let table_end = text[..t.end].trim_end_matches(['\r', '\n']).len();
        // 表后选区切入包裹块时，先重建其边界，再与表格合成一次替换。
        if let Some(plan) = edit_wrapped(table_end, e, "")
            && plan.range.start == table_end
        {
            let mut replacement = updated_tbl.trim_end_matches(['\r', '\n']).to_owned();
            let (_, separator) = count_following_newlines(&plan.replacement, 0, 2);
            let (_, following) = if plan.replacement.is_empty() {
                count_following_newlines(text, plan.range.end, 2 - separator)
            } else {
                (0, 0)
            };
            if !plan.replacement.trim().is_empty() || !text[plan.range.end..].trim().is_empty() {
                replacement.push_str(&nl.repeat(2 - separator - following));
            }
            replacement.push_str(&plan.replacement);
            return Some(EditPlan {
                range: t.start..plan.range.end,
                replacement,
                selection: Selection::caret(next_caret),
                expand_owner: None,
            });
        }
        let e_line_end = text[e..].find('\n').map_or(text.len(), |i| e + i);
        let rest_on_e_line = text[e..e_line_end].trim_end_matches('\r');
        let tail = &text[t.end..e];
        let preserved_sep = |has_blank_after_tbl: bool| -> String {
            if updated_tbl.ends_with('\n') {
                if has_blank_after_tbl {
                    nl.to_owned()
                } else {
                    String::new()
                }
            } else if has_blank_after_tbl {
                format!("{nl}{nl}")
            } else {
                nl.to_owned()
            }
        };
        let tail_has_blank = if updated_tbl.ends_with('\n') {
            tail.starts_with("\r\n") || tail.starts_with('\n')
        } else {
            count_following_newlines(tail, 0, 2).1 >= 2
        };

        if !rest_on_e_line.is_empty() {
            // 保留表后分隔换行与表外该行剩余文本。
            let sep = preserved_sep(tail_has_blank);
            return Some(EditPlan {
                range: t.start..e,
                replacement: format!("{updated_tbl}{sep}"),
                selection: Selection::caret(next_caret),
                expand_owner: None,
            });
        }

        if e_line_end == text.len() {
            // 表外尾段直抵文末且已被完全选空：同步移除，不留尾随空段。
            return Some(EditPlan {
                range: t.start..text.len(),
                replacement: updated_tbl,
                selection: Selection::caret(next_caret),
                expand_owner: None,
            });
        }

        // 检查 `e` 所在行之后紧邻的下一行：
        // - 若下一行非空（如表后多行段落仅删了第 1 行，剩余续行如 `x | y`），必须保留原表后分隔空行防误吞；
        // - 若下一行为空行（说明当前表外段落已被完整选空），移除该空段并仅保留与后继块间的单空行分隔。
        let (next_line_start, _) = count_following_newlines(text, e_line_end, 1);
        let next_line_end = text[next_line_start..]
            .find('\n')
            .map_or(text.len(), |i| next_line_start + i);
        let next_line_non_empty = !text[next_line_start..next_line_end].trim().is_empty();
        if next_line_non_empty {
            let sep = preserved_sep(tail_has_blank);
            return Some(EditPlan {
                range: t.start..next_line_start,
                replacement: format!("{updated_tbl}{sep}"),
                selection: Selection::caret(next_caret),
                expand_owner: None,
            });
        }

        let del_end = if updated_tbl.ends_with('\n') {
            next_line_start
        } else {
            e
        };
        return Some(EditPlan {
            range: t.start..del_end,
            replacement: updated_tbl,
            selection: Selection::caret(next_caret),
            expand_owner: None,
        });
    }

    // 3. 跨双表（表 A 内 → 表 B 内）
    if starts_in_first && ends_in_last && first_tbl != last_tbl {
        let ta = first_tbl;
        let tb = last_tbl;
        let tb_line_start = text[..tb.start].rfind('\n').map_or(0, |i| i + 1);
        let tb_prefix = &text[tb_line_start..tb.start];
        let (cleaned_tb, _) = clean_table_range(tb, tb.start..e, "");

        let (cleared_ta, _) = clean_table_range(ta, s..ta.end, "");
        let ta_becomes_empty = Table::parse_with(&cleared_ta, inline_math)
            .is_some_and(|parsed| parsed.is_empty());
        if ta_becomes_empty {
            let ta_line_start = text[..ta.start].rfind('\n').map_or(0, |i| i + 1);
            if !insert_text.is_empty() {
                let replacement = format!("{insert_text}{nl}{nl}{tb_prefix}{cleaned_tb}");
                return Some(EditPlan {
                    range: ta_line_start..tb.end,
                    replacement,
                    selection: Selection::caret(ta_line_start + insert_text.len()),
                    expand_owner: None,
                });
            }
            let replacement = format!("{tb_prefix}{cleaned_tb}");
            let caret = ta_line_start + tb_prefix.len() + first_cell_offset_in(&cleaned_tb);
            return Some(EditPlan {
                range: ta_line_start..tb.end,
                replacement,
                selection: Selection::caret(caret),
                expand_owner: None,
            });
        }

        let (updated_ta, maybe_caret) = clean_table_range(ta, s..ta.end, insert_text);
        let next_caret = maybe_caret.unwrap_or(s);
        let sep = if updated_ta.ends_with('\n') {
            nl.to_owned()
        } else {
            format!("{nl}{nl}")
        };
        let replacement = format!("{updated_ta}{sep}{tb_prefix}{cleaned_tb}");
        return Some(EditPlan {
            range: ta.start..tb.end,
            replacement,
            selection: Selection::caret(next_caret),
            expand_owner: None,
        });
    }

    None
}

/// 规划整张表格删除（供 `(0, 0)` 且整表为空时按 `Backspace` 以及工具栏「删除表格」统一使用）：
/// - 唯一顶层块 → 清空文档，光标 `0`；
/// - 后方有块 → 删除表格及紧随其后的单个分隔空行，光标落到下一块正文起点；
/// - 仅前方有块 → 删除表格及紧邻其前的分隔空行，光标落到前一块末尾；
/// - 引用/列表嵌套表格 → 若容器内还有相邻兄弟块则连同分隔行移除表格并落位该块，容器因此变空时保留一行容器前缀（`> ` / `- `）。
pub fn plan_delete_whole_table(text: &str, table_range: Range<usize>, md: &Markdown) -> EditPlan {
    let t_start = table_range.start.min(text.len());
    let t_end = table_range.end.min(text.len());
    let first_line_start = text[..t_start].rfind('\n').map_or(0, |i| i + 1);
    let first_prefix = &text[first_line_start..t_start];

    let after_table_line = if t_end > first_line_start && text.as_bytes()[t_end - 1] == b'\n' {
        t_end
    } else {
        count_following_newlines(text, t_end, 1).0
    };

    // 嵌套在引用/列表容器中的表格：区分容器内是否仍有其他块。
    let tbl_qd = table_quote_depth(text.get(t_start..t_end).unwrap_or(""));
    let first_qd = crate::list::quote_depth_of(first_prefix);
    let effective_qd = tbl_qd.max(first_qd);
    let is_nested = !first_prefix.trim().is_empty() || effective_qd > 0;
    if is_nested {
        let mut t_trim_end = t_end;
        if t_trim_end > t_start && text.as_bytes()[t_trim_end - 1] == b'\n' {
            t_trim_end -= 1;
            if t_trim_end > t_start && text.as_bytes()[t_trim_end - 1] == b'\r' {
                t_trim_end -= 1;
            }
        }
        // 引用块内表格：检查同层引用后方或前方是否仍有非空内容。
        if effective_qd > 0 {
            if after_table_line < text.len() {
                let mut probe = after_table_line;
                let line1_end = text[probe..].find('\n').map_or(text.len(), |i| probe + i);
                let line1 = text[probe..line1_end].trim_end_matches('\r');
                if crate::list::is_pure_quote_blank_line(line1)
                    && crate::list::quote_depth_of(line1) == effective_qd
                {
                    probe = count_following_newlines(text, line1_end, 1).0;
                }
                if probe < text.len() {
                    let next_end = text[probe..].find('\n').map_or(text.len(), |i| probe + i);
                    let next_line = text[probe..next_end].trim_end_matches('\r');
                    if !next_line.trim().is_empty()
                        && !crate::list::is_pure_quote_blank_line(next_line)
                        && crate::list::quote_depth_of(next_line) >= effective_qd
                    {
                        let next_content_rel = md
                            .live_content_start(probe, next_line)
                            .saturating_sub(probe);
                        return EditPlan {
                            range: first_line_start..probe,
                            replacement: String::new(),
                            selection: Selection::caret(first_line_start + next_content_rel),
                            expand_owner: None,
                        };
                    }
                }
            }
            if first_line_start > 0 {
                let (prev_nl_start, _) = count_preceding_newlines(text, first_line_start, 1);
                let prev_ls = text[..prev_nl_start].rfind('\n').map_or(0, |i| i + 1);
                let prev_line = text[prev_ls..prev_nl_start].trim_end_matches('\r');
                let mut cut_from = None;
                if crate::list::is_pure_quote_blank_line(prev_line)
                    && crate::list::quote_depth_of(prev_line) == effective_qd
                    && prev_ls > 0
                {
                    let (prev2_end, _) = count_preceding_newlines(text, prev_ls, 1);
                    let prev2_ls = text[..prev2_end].rfind('\n').map_or(0, |i| i + 1);
                    let prev2_line = text[prev2_ls..prev2_end].trim_end_matches('\r');
                    if !prev2_line.trim().is_empty()
                        && !crate::list::is_pure_quote_blank_line(prev2_line)
                        && crate::list::quote_depth_of(prev2_line) >= effective_qd
                    {
                        cut_from = Some(prev2_end);
                    }
                } else if !prev_line.trim().is_empty()
                    && !crate::list::is_pure_quote_blank_line(prev_line)
                    && crate::list::quote_depth_of(prev_line) >= effective_qd
                {
                    cut_from = Some(prev_nl_start);
                }
                if let Some(cut) = cut_from {
                    return EditPlan {
                        range: cut..t_trim_end,
                        replacement: String::new(),
                        selection: Selection::caret(cut),
                        expand_owner: None,
                    };
                }
            }
        }
        // 列表项/引用容器因此变空：保留首行容器前缀（如 `> ` 或 `- `），仅移除表格本体。
        return EditPlan {
            range: t_start..t_trim_end,
            replacement: String::new(),
            selection: Selection::caret(t_start),
            expand_owner: None,
        };
    }

    // 顶层表格：归一化表体结束后的行起点。
    let del_start = first_line_start;
    let before_text = &text[..del_start];
    let after_text = &text[after_table_line..];

    // 1. 唯一顶层块 → 清空文档，光标 `0`。
    if before_text.trim().is_empty() && after_text.trim().is_empty() {
        return EditPlan {
            range: 0..text.len(),
            replacement: String::new(),
            selection: Selection::caret(0),
            expand_owner: None,
        };
    }

    // 2. 后方有块 → 删除表格及紧随其后的单个分隔空行，光标落到下一块正文起点。
    if !after_text.trim().is_empty() {
        let (del_end, _) = count_following_newlines(text, after_table_line, 1);
        let next_line_end = text[del_end..]
            .find('\n')
            .map_or(text.len(), |i| del_end + i);
        let next_line = text[del_end..next_line_end].trim_end_matches('\r');
        let next_content_rel = md
            .live_content_start(del_end, next_line)
            .saturating_sub(del_end);
        return EditPlan {
            range: del_start..del_end,
            replacement: String::new(),
            selection: Selection::caret(del_start + next_content_rel),
            expand_owner: None,
        };
    }

    // 3. 仅前方有块 → 删除表格及紧邻其前的分隔空行，光标落到前一块末尾。
    let (scan, nl_count) = count_preceding_newlines(text, del_start, 3);
    let cut_start = if nl_count >= 3 {
        // 保留上方既有的可见空段，仅移除表格前 1 个分隔换行。
        count_preceding_newlines(text, del_start, 1).0
    } else {
        scan
    };
    EditPlan {
        range: cut_start..text.len(),
        replacement: String::new(),
        selection: Selection::caret(cut_start),
        expand_owner: None,
    }
}

/// 表格处于文档末尾（下方无可见块）且用户在末行按 `Enter` 时，在表后自动新建可见空段并退出表格态。
pub fn plan_exit_table_below(text: &str, table_range: Range<usize>, nl: &str) -> EditPlan {
    let end = text.len();
    let tbl_src = text
        .get(table_range.start.min(end)..table_range.end.min(end))
        .unwrap_or("");
    let quote_depth = table_quote_depth(tbl_src);
    if quote_depth > 0 {
        let quote_marker = std::iter::repeat_n(">", quote_depth)
            .collect::<Vec<_>>()
            .join(" ");
        let ends_nl = text.ends_with('\n');
        let insert = if ends_nl {
            format!("{quote_marker}{nl}{quote_marker} ")
        } else {
            format!("{nl}{quote_marker}{nl}{quote_marker} ")
        };
        let caret = end + insert.len();
        return EditPlan {
            range: end..end,
            replacement: insert,
            selection: Selection::caret(caret),
            expand_owner: None,
        };
    }

    let (_, trailing_nl) = count_preceding_newlines(text, end, 2);
    let insert = match trailing_nl {
        0 => format!("{nl}{nl}"),
        1 => nl.to_owned(),
        _ => String::new(),
    };
    let caret = end + insert.len();
    EditPlan {
        range: end..end,
        replacement: insert,
        selection: Selection::caret(caret),
        expand_owner: None,
    }
}

/// 根据各列最小折行宽度 `min` 与自然单行宽度 `max`，在可用容器宽度 `available` 内分配列宽。
///
/// - 窄表（`sum(max) <= available`）：按 `max` 比例分配多余空间以撑满 `available`；
/// - 中等表格（`sum(min) < available < sum(max)`）：先保底 `min`，剩余空间按水桶分配，已达 `max` 的列停止增长；
/// - 宽表（`sum(min) >= available`）：保留 `min` 宽度，由外层容器提供横向滚动。
pub fn allocate_column_widths(min: &[f32], max: &[f32], available: f32) -> Vec<f32> {
    let cols = min.len().min(max.len());
    if cols == 0 {
        return Vec::new();
    }
    let available = available.max(0.0);
    let lows: Vec<f32> = min[..cols].iter().map(|v| v.max(0.0)).collect();
    let highs: Vec<f32> = lows
        .iter()
        .zip(&max[..cols])
        .map(|(lo, hi)| hi.max(*lo))
        .collect();

    let sum_max: f32 = highs.iter().sum();
    if sum_max <= available {
        let extra = available - sum_max;
        if extra <= 0.0 {
            return highs;
        }
        if sum_max > 0.0 {
            return highs
                .iter()
                .map(|hi| hi + extra * (*hi / sum_max))
                .collect();
        }
        let even = available / cols as f32;
        return vec![even; cols];
    }

    let sum_min: f32 = lows.iter().sum();
    if sum_min >= available {
        return lows;
    }

    let mut room = available - sum_min;
    let mut grow: Vec<f32> = lows.iter().zip(&highs).map(|(lo, hi)| hi - lo).collect();
    grow.sort_unstable_by(f32::total_cmp);
    let mut share = 0.0;
    for (i, &extra) in grow.iter().enumerate() {
        share = room / (grow.len() - i) as f32;
        if share <= extra {
            break;
        }
        room -= extra;
    }
    lows.iter()
        .zip(&highs)
        .map(|(lo, hi)| (lo + share).min(*hi))
        .collect()
}

fn table_display_width(text: &str) -> usize {
    text.chars()
        .map(|ch| {
            let cp = ch as u32;
            let wide = matches!(
                cp,
                0x1100..=0x115F
                    | 0x2E80..=0xA4CF
                    | 0xAC00..=0xD7A3
                    | 0xF900..=0xFAFF
                    | 0xFE10..=0xFE19
                    | 0xFE30..=0xFE6F
                    | 0xFF00..=0xFF60
                    | 0xFFE0..=0xFFE6
                    | 0x20000..=0x2FFFD
                    | 0x30000..=0x3FFFD
            );
            if wide { 2 } else { 1 }
        })
        .sum()
}

fn append_row<'a>(text: &mut String, cells: impl Iterator<Item = &'a str>, newline: &str) {
    text.push('|');
    for value in cells {
        text.push(' ');
        text.push_str(value);
        text.push_str(" |");
    }
    text.push_str(newline);
}

struct ParsedTableLayout {
    alignment: Vec<Alignment>,
    /// 每行（表头行 + 各数据行）按管道符切分后的原始分段 `(start, end)`（相对于 `source`）。
    rows: Vec<Vec<(usize, usize)>>,
    /// 每行去除尾部空白后的行末偏移（供欠列补空定位）。
    row_line_ends: Vec<usize>,
}

pub(crate) fn split_line_bounds(source: &str) -> Vec<(usize, usize)> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    while start < bytes.len() {
        let rel_end = bytes[start..]
            .iter()
            .position(|&b| b == b'\n')
            .unwrap_or(bytes.len() - start);
        let mut end = start + rel_end;
        if end > start && bytes[end - 1] == b'\r' {
            end -= 1;
        }
        out.push((start, end));
        start += rel_end + usize::from(start + rel_end < bytes.len());
    }
    out
}

/// 剥离行首最多 `max_quotes` 层引用前缀（`[ ]{0,3}>[ \t]?`）。
fn strip_leading_quote_markers(line: &str, max_quotes: usize) -> usize {
    let bytes = line.as_bytes();
    let mut i = 0;
    for _ in 0..max_quotes {
        let mut spaces = 0;
        let mut j = i;
        while j < bytes.len() && bytes[j] == b' ' && spaces < 3 {
            j += 1;
            spaces += 1;
        }
        if bytes.get(j) != Some(&b'>') {
            break;
        }
        j += 1;
        if matches!(bytes.get(j), Some(b' ' | b'\t')) {
            j += 1;
        }
        i = j;
    }
    i
}

/// 扫描分隔行的容器前缀（引用标记序列 + 列表/缩进空白），返回 `(前缀字节长度, 引用层数)`。
pub(crate) fn scan_delimiter_container_prefix(line: &str) -> (usize, usize) {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut quotes = 0;
    loop {
        let mut spaces = 0;
        let mut j = i;
        while j < bytes.len() && bytes[j] == b' ' && spaces < 3 {
            j += 1;
            spaces += 1;
        }
        if bytes.get(j) != Some(&b'>') {
            break;
        }
        j += 1;
        if matches!(bytes.get(j), Some(b' ' | b'\t')) {
            j += 1;
        }
        i = j;
        quotes += 1;
    }
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    (i, quotes)
}

/// 已确认属于表格源码的续行容器前缀扫描（允许宽列表标记后的 `>` 缩进，如 `10. > | --- |`）。
fn scan_known_table_container_prefix(line: &str) -> (usize, usize) {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut quotes = 0;
    loop {
        let mut j = i;
        while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
            j += 1;
        }
        if bytes.get(j) != Some(&b'>') {
            break;
        }
        j += 1;
        if matches!(bytes.get(j), Some(b' ' | b'\t')) {
            j += 1;
        }
        i = j;
        quotes += 1;
    }
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    (i, quotes)
}

fn strip_leading_quote_markers_wide(line: &str, max_quotes: usize) -> usize {
    let bytes = line.as_bytes();
    let mut i = 0;
    for _ in 0..max_quotes {
        let mut j = i;
        while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
            j += 1;
        }
        if bytes.get(j) != Some(&b'>') {
            break;
        }
        j += 1;
        if matches!(bytes.get(j), Some(b' ' | b'\t')) {
            j += 1;
        }
        i = j;
    }
    i
}

fn table_quote_depth(source: &str) -> usize {
    let lines = split_line_bounds(source);
    if lines.len() < 2 {
        return 0;
    }
    let (l1_s, l1_e) = lines[1];
    scan_delimiter_container_prefix(&source[l1_s..l1_e]).1
}

/// 剥离表格单行的容器前缀（最多 `max_quotes` 层 `>` 与前导缩进空白）。
pub(crate) fn strip_row_container_prefix(line: &str, max_quotes: usize) -> usize {
    let mut i = strip_leading_quote_markers(line, max_quotes);
    let bytes = line.as_bytes();
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    i
}

fn parse_delimiter_row(stripped: &str) -> Option<Vec<Alignment>> {
    let trimmed = stripped.trim_matches([' ', '\t']);
    if trimmed.is_empty() || !trimmed.contains('|') {
        return None;
    }
    let inner = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed)
        .strip_suffix('|')
        .unwrap_or(trimmed.strip_prefix('|').unwrap_or(trimmed));
    let mut alignment = Vec::new();
    for raw in inner.split('|') {
        let cell = raw.trim_matches([' ', '\t']);
        if cell.is_empty() {
            return None;
        }
        let left = cell.starts_with(':');
        let right = cell.ends_with(':') && cell.len() > usize::from(left);
        let core_start = usize::from(left);
        let core_end = cell.len() - usize::from(right);
        if core_start >= core_end {
            return None;
        }
        if !cell.as_bytes()[core_start..core_end]
            .iter()
            .all(|&b| b == b'-')
        {
            return None;
        }
        alignment.push(match (left, right) {
            (true, true) => Alignment::Center,
            (true, false) => Alignment::Left,
            (false, true) => Alignment::Right,
            (false, false) => Alignment::None,
        });
    }
    (!alignment.is_empty()).then_some(alignment)
}

fn trailing_backslashes(prefix: &str, extra: &str) -> usize {
    let extra_bs = extra.bytes().rev().take_while(|&b| b == b'\\').count();
    if extra_bs == extra.len() {
        extra_bs + prefix.bytes().rev().take_while(|&b| b == b'\\').count()
    } else {
        extra_bs
    }
}

fn ends_with_escaped_pipe(s: &str) -> bool {
    let Some(before) = s.strip_suffix('|') else {
        return false;
    };
    trailing_backslashes(before, "") % 2 == 1
}

/// 扫描行内代码跨度（对齐 Typora `/(^|[^\\])((`+)([\s\S]*?[^`])\3(?!`))/g`）。
fn find_inline_code_spans(line: &str) -> Vec<Range<usize>> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'`' {
            i += 1;
            continue;
        }
        let bs = bytes[..i].iter().rev().take_while(|&&b| b == b'\\').count();
        if bs % 2 == 1 {
            i += 1;
            continue;
        }
        let mut ticks = 1;
        while i + ticks < bytes.len() && bytes[i + ticks] == b'`' {
            ticks += 1;
        }
        let mut j = i + ticks;
        let mut found = None;
        while j < bytes.len() {
            if bytes[j] == b'`' {
                let mut close_ticks = 1;
                while j + close_ticks < bytes.len() && bytes[j + close_ticks] == b'`' {
                    close_ticks += 1;
                }
                if close_ticks == ticks && j > i + ticks {
                    found = Some(j + close_ticks);
                    break;
                }
                j += close_ticks;
            } else {
                j += 1;
            }
        }
        if let Some(end) = found {
            spans.push(i..end);
            i = end;
        } else {
            i += ticks;
        }
    }
    spans
}

/// 扫描行内公式跨度（跳过行内代码与 `\$`）：
/// - `strict == false`：对齐 Typora 拆列保护，用于表内单元格拆列；
/// - `strict == true`：附加标准边界（首 `$` 后无空白、尾 `$` 前无空白、单 `$` 闭合后不接数字），
///   避免把 `$1 | $2` 误判为行内公式，同时正确保护单独一行的 `$a | b$`。
fn find_inline_math_spans_with(
    line: &str,
    code_spans: &[Range<usize>],
    strict: bool,
) -> Vec<Range<usize>> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    let mut code_idx = 0;
    while i < bytes.len() {
        while code_idx < code_spans.len() && code_spans[code_idx].end <= i {
            code_idx += 1;
        }
        if code_idx < code_spans.len() && code_spans[code_idx].start <= i {
            i = code_spans[code_idx].end;
            continue;
        }
        if bytes[i] != b'$' {
            i += 1;
            continue;
        }
        let bs = bytes[..i].iter().rev().take_while(|&&b| b == b'\\').count();
        if bs % 2 == 1 {
            i += 1;
            continue;
        }
        let mut dollars = 1;
        while i + dollars < bytes.len() && bytes[i + dollars] == b'$' {
            dollars += 1;
        }
        if strict
            && (dollars > 2
                || i + dollars >= bytes.len()
                || line[i + dollars..]
                    .chars()
                    .next()
                    .is_none_or(char::is_whitespace))
        {
            i += dollars;
            continue;
        }
        let mut j = i + dollars;
        let mut c_idx = code_idx;
        let mut found = None;
        while j < bytes.len() {
            while c_idx < code_spans.len() && code_spans[c_idx].end <= j {
                c_idx += 1;
            }
            if c_idx < code_spans.len() && code_spans[c_idx].start <= j {
                j = code_spans[c_idx].end;
                continue;
            }
            if bytes[j] == b'$' {
                let cbs = bytes[..j].iter().rev().take_while(|&&b| b == b'\\').count();
                if cbs % 2 == 1 {
                    j += 1;
                    continue;
                }
                let mut close_dollars = 1;
                while j + close_dollars < bytes.len() && bytes[j + close_dollars] == b'$' {
                    close_dollars += 1;
                }
                if close_dollars == dollars {
                    if strict {
                        let prev_ok = line[i + dollars..j]
                            .chars()
                            .next_back()
                            .is_some_and(|ch| !ch.is_whitespace());
                        let next_ok = dollars == 2
                            || !bytes
                                .get(j + close_dollars)
                                .is_some_and(u8::is_ascii_digit);
                        if prev_ok && next_ok {
                            found = Some(j + close_dollars);
                        }
                        break;
                    } else if j > i + dollars {
                        found = Some(j + close_dollars);
                        break;
                    }
                }
                j += close_dollars;
            } else {
                j += 1;
            }
        }
        if let Some(end) = found {
            spans.push(i..end);
            i = end;
        } else {
            i += dollars;
        }
    }
    spans
}

fn find_inline_math_spans(line: &str, code_spans: &[Range<usize>]) -> Vec<Range<usize>> {
    find_inline_math_spans_with(line, code_spans, false)
}

fn split_row_segments_with_protected(
    line: &str,
    content_offset: usize,
    protected: &[Range<usize>],
) -> Option<Vec<(usize, usize)>> {
    let trim_rel_start = line.len() - line.trim_start_matches([' ', '\t']).len();
    let trim_rel_end = line.trim_end_matches([' ', '\t']).len();
    if trim_rel_start >= trim_rel_end {
        return None;
    }
    if &line[trim_rel_start..trim_rel_end] == "|" {
        return None;
    }

    let bytes = line.as_bytes();
    let mut pipes = Vec::new();
    let mut backslashes = 0usize;
    let mut i = 0usize;
    let mut prot_idx = 0usize;
    while i < bytes.len() {
        while prot_idx < protected.len() && protected[prot_idx].end <= i {
            prot_idx += 1;
        }
        if prot_idx < protected.len() && protected[prot_idx].start <= i {
            i = protected[prot_idx].end;
            backslashes = 0;
            continue;
        }
        match bytes[i] {
            b'\\' => backslashes += 1,
            b'|' => {
                if backslashes % 2 == 0 {
                    pipes.push(content_offset + i);
                }
                backslashes = 0;
            }
            _ => backslashes = 0,
        }
        i += 1;
    }

    let leading_pipe = pipes.first() == Some(&(content_offset + trim_rel_start));
    let trailing_pipe = pipes.last() == Some(&(content_offset + trim_rel_end - 1));

    let mut seg_bounds = Vec::new();
    if leading_pipe {
        let mut prev = pipes[0] + 1;
        for &pipe in &pipes[1..] {
            seg_bounds.push((prev, pipe));
            prev = pipe + 1;
        }
        if !trailing_pipe {
            seg_bounds.push((prev, content_offset + trim_rel_end));
        }
    } else {
        let mut prev = content_offset + trim_rel_start;
        for &pipe in &pipes {
            seg_bounds.push((prev, pipe));
            prev = pipe + 1;
        }
        if !trailing_pipe {
            seg_bounds.push((prev, content_offset + trim_rel_end));
        }
    }
    Some(seg_bounds)
}

fn split_row_segments(
    line: &str,
    content_offset: usize,
    inline_math: bool,
    expected_cols: Option<usize>,
) -> Option<Vec<(usize, usize)>> {
    let code_spans = find_inline_code_spans(line);
    if !inline_math || !line.contains('$') {
        return split_row_segments_with_protected(line, content_offset, &code_spans);
    }
    let math_spans = find_inline_math_spans(line, &code_spans);
    if math_spans.is_empty() {
        return split_row_segments_with_protected(line, content_offset, &code_spans);
    }
    let mut combined = Vec::with_capacity(code_spans.len() + math_spans.len());
    combined.extend(code_spans.iter().cloned());
    combined.extend(math_spans);
    combined.sort_unstable_by_key(|r| r.start);
    let segs = split_row_segments_with_protected(line, content_offset, &combined)?;
    // 对齐 Typora：开启行内公式时若保护 `$...$` 导致列数不足，且放开 `$...$` 后恰好等于表头列数，则回退为仅保护行内代码。
    if let Some(cols) = expected_cols
        && segs.len() < cols
        && let Some(fallback) = split_row_segments_with_protected(line, content_offset, &code_spans)
        && fallback.len() == cols
    {
        return Some(fallback);
    }
    Some(segs)
}

/// 快速判断单行（可含列表缩进与引用前缀）是否为合法的 GFM 表格分隔行。
pub(crate) fn is_table_delimiter_line(line: &str) -> bool {
    let trimmed_lead = line.trim_start_matches([' ', '\t']);
    let (prefix_len, _) = scan_delimiter_container_prefix(trimmed_lead);
    parse_delimiter_row(&trimmed_lead[prefix_len..]).is_some()
}

/// 判断已剥离容器前缀的数据行在行内代码与行内公式之外是否至少包含一个未转义管道符 `|`。
pub(crate) fn line_has_table_pipe(stripped_line: &str, inline_math: bool) -> bool {
    let trimmed = stripped_line.trim_matches([' ', '\t']);
    if trimmed.is_empty() || trimmed == "|" {
        return false;
    }
    let code_spans = find_inline_code_spans(stripped_line);
    let protected: Vec<Range<usize>> = if inline_math && stripped_line.contains('$') {
        let math_spans = find_inline_math_spans_with(stripped_line, &code_spans, true);
        if math_spans.is_empty() {
            code_spans
        } else {
            let mut combined = Vec::with_capacity(code_spans.len() + math_spans.len());
            combined.extend(code_spans);
            combined.extend(math_spans);
            combined.sort_unstable_by_key(|r| r.start);
            combined
        }
    } else {
        code_spans
    };

    let bytes = stripped_line.as_bytes();
    let mut backslashes = 0usize;
    let mut i = 0usize;
    let mut prot_idx = 0usize;
    while i < bytes.len() {
        while prot_idx < protected.len() && protected[prot_idx].end <= i {
            prot_idx += 1;
        }
        if prot_idx < protected.len() && protected[prot_idx].start <= i {
            i = protected[prot_idx].end;
            backslashes = 0;
            continue;
        }
        match bytes[i] {
            b'\\' => backslashes += 1,
            b'|' => {
                if backslashes % 2 == 0 {
                    return true;
                }
                backslashes = 0;
            }
            _ => backslashes = 0,
        }
        i += 1;
    }
    false
}

fn parse_table_layout(source: &str, inline_math: bool) -> Option<ParsedTableLayout> {
    let lines = split_line_bounds(source);
    if lines.len() < 2 {
        return None;
    }
    let (l1_s, l1_e) = lines[1];
    let line1 = &source[l1_s..l1_e];
    let (delim_prefix_len, quote_depth) = scan_delimiter_container_prefix(line1);
    let alignment = parse_delimiter_row(&line1[delim_prefix_len..])?;
    let cols = alignment.len();

    let (l0_s, l0_e) = lines[0];
    let line0 = &source[l0_s..l0_e];
    let header_prefix_len = strip_row_container_prefix(line0, quote_depth);
    let header_segs = split_row_segments(
        &line0[header_prefix_len..],
        l0_s + header_prefix_len,
        inline_math,
        None,
    )?;
    if header_segs.len() != cols {
        return None;
    }

    let mut rows = Vec::with_capacity(lines.len() - 1);
    let mut row_line_ends = Vec::with_capacity(lines.len() - 1);
    rows.push(header_segs);
    row_line_ends.push(l0_s + line0.trim_end_matches([' ', '\t']).len());

    for &(ls, le) in &lines[2..] {
        let line = &source[ls..le];
        let prefix_len = strip_row_container_prefix(line, quote_depth);
        let stripped = &line[prefix_len..];
        if !line_has_table_pipe(stripped, inline_math) {
            return None;
        }
        let segs = split_row_segments(stripped, ls + prefix_len, inline_math, Some(cols))?;
        rows.push(segs);
        row_line_ends.push(ls + line.trim_end_matches([' ', '\t']).len());
    }

    Some(ParsedTableLayout {
        alignment,
        rows,
        row_line_ends,
    })
}

#[cfg(test)]
mod tests {
    use super::{Table, allocate_column_widths};

    #[test]
    fn cell_spans_match_trimmed_cells_and_pad_missing_columns() {
        let src = "| **P1** | 源码模式 |\n| --- | --- |\n| P2 |\n";
        let table = Table::parse(src).unwrap();
        let spans = Table::cell_spans(src);
        assert_eq!(spans.len(), table.rows.len());
        assert_eq!(&src[spans[0][0].clone()], "**P1**");
        assert_eq!(&src[spans[0][1].clone()], "源码模式");
        assert_eq!(&src[spans[1][0].clone()], "P2");
        assert_eq!(&src[spans[1][1].clone()], "");
    }

    #[test]
    fn allocate_column_widths_handles_narrow_medium_and_wide_tables() {
        // 窄表：按 max 比例撑满 available。
        let narrow = allocate_column_widths(&[40.0, 40.0], &[60.0, 140.0], 400.0);
        assert!((narrow[0] - 120.0).abs() < 0.01);
        assert!((narrow[1] - 280.0).abs() < 0.01);
        assert!((narrow.iter().sum::<f32>() - 400.0).abs() < 0.01);

        // 中等表格：先保底 min，余量按水桶分配；达 max 的列不继续增长。
        let mid = allocate_column_widths(&[80.0, 80.0], &[100.0, 300.0], 260.0);
        assert!((mid[0] - 100.0).abs() < 0.01);
        assert!((mid[1] - 160.0).abs() < 0.01);

        // 超宽表格：保留 min 宽度，由容器横向滚动。
        let wide = allocate_column_widths(&[180.0, 180.0], &[220.0, 260.0], 300.0);
        assert_eq!(wide, vec![180.0, 180.0]);
    }

    #[test]
    fn from_tsv_converts_valid_table_and_rejects_invalid_inputs() {
        let tsv = "姓名\t年龄\r\n张三\t18|20\r\n";
        let md = Table::from_tsv(tsv, "\n").unwrap();
        assert_eq!(md, "| 姓名 | 年龄 |\n| --- | --- |\n| 张三 | 18\\|20 |");

        // 单行、单列、列数不等、表头含空单元格均不转为表格。
        assert!(Table::from_tsv("A\tB", "\n").is_none());
        assert!(Table::from_tsv("A\nB", "\n").is_none());
        assert!(Table::from_tsv("A\tB\n1", "\n").is_none());
        assert!(Table::from_tsv("\tB\n1\t2", "\n").is_none());
    }

    #[test]
    fn raw_cell_spans_preserve_editing_spaces_and_br() {
        let src = "| **P1** | hello  |\n| --- | --- |\n| a<br>b |  |\n| P2 |\n";
        let spans = Table::raw_cell_spans(src);
        assert_eq!(spans.len(), 3);
        assert_eq!(&src[spans[0][0].clone()], "**P1**");
        assert_eq!(&src[spans[0][1].clone()], "hello ");
        assert_eq!(&src[spans[1][0].clone()], "a<br>b");
        assert_eq!(&src[spans[1][1].clone()], "");
        assert_eq!(&src[spans[2][0].clone()], "P2");
        assert_eq!(&src[spans[2][1].clone()], "");

        let compact = "|a|b|\n|-|-|\n|c||";
        let compact_spans = Table::raw_cell_spans(compact);
        assert_eq!(&compact[compact_spans[0][0].clone()], "a");
        assert_eq!(&compact[compact_spans[0][1].clone()], "b");
        assert_eq!(&compact[compact_spans[1][0].clone()], "c");
        assert_eq!(&compact[compact_spans[1][1].clone()], "");
    }

    #[test]
    fn escape_cell_input_escapes_unescaped_pipes_and_newlines() {
        assert_eq!(Table::escape_cell_input("a|b", "", false), "a\\|b");
        assert_eq!(Table::escape_cell_input("|", "\\", false), "|");
        assert_eq!(Table::escape_cell_input("|", "\\\\", false), "\\|");
        assert_eq!(Table::escape_cell_input("a\r\nb", "", true), "a<br>b");
        assert_eq!(Table::escape_cell_input("a\r\nb", "", false), "a b");
        assert_eq!(Table::escape_cell_input("||", "", false), "\\|\\|");
    }

    #[test]
    fn encode_pretty_aligns_columns_with_cjk_and_alignment_markers() {
        let src = "| 姓名 | Age | 分数 |\n| :--- | :---: | ---: |\n| 张三丰 | 18 | 100 |\n";
        let table = Table::parse(src).unwrap();
        let pretty = table.encode_pretty("\n");
        let lines: Vec<&str> = pretty.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "| 姓名   | Age   | 分数 |");
        assert_eq!(lines[1], "| :----- | :---: | ---: |");
        assert_eq!(lines[2], "| 张三丰 | 18    | 100  |");
        // 重新解析语义完全等价。
        assert_eq!(Table::parse(&pretty).unwrap(), table);
    }

    #[test]
    fn selection_slices_tracks_reading_order_partial_and_empty_cells() {
        let src = "| Hello |  | 世界 |\n| --- | --- | --- |\n| Foo | Bar | Baz |";
        let base = 100usize;
        let start = base + src.find("llo").unwrap();
        let end = base + src.find("Fo").unwrap() + 2;
        let slices = Table::selection_slices(src, base, start..end);
        assert_eq!(slices.len(), 4);
        assert_eq!((slices[0].row, slices[0].col), (0, 0));
        assert_eq!(&src[(slices[0].selected.start - base)..(slices[0].selected.end - base)], "llo");
        assert_eq!((slices[1].row, slices[1].col), (0, 1));
        assert!(slices[1].selected.is_empty());
        assert_eq!((slices[2].row, slices[2].col), (0, 2));
        assert_eq!(&src[(slices[2].selected.start - base)..(slices[2].selected.end - base)], "世界");
        assert_eq!((slices[3].row, slices[3].col), (1, 0));
        assert_eq!(&src[(slices[3].selected.start - base)..(slices[3].selected.end - base)], "Fo");
    }

    #[test]
    fn replace_selection_in_table_preserves_structure_and_escapes_pipes() {
        let src = "| Hello | World |\n| --- | --- |\n| Foo | Bar |";
        let base = 10usize;
        let start = base + src.find("llo").unwrap();
        let end = base + src.find("Fo").unwrap() + 2;

        let (deleted, caret) = Table::replace_selection_in_table(src, base, start..end, "").unwrap();
        assert_eq!(deleted, "| He |  |\n| --- | --- |\n| o | Bar |");
        assert_eq!(caret, start);
        assert!(Table::parse(&deleted).is_some());

        let (replaced, caret2) =
            Table::replace_selection_in_table(src, base, start..end, "a|b\nc").unwrap();
        assert_eq!(replaced, "| Hea\\|b<br>c |  |\n| --- | --- |\n| o | Bar |");
        assert_eq!(caret2, start + "a\\|b<br>c".len());
        assert!(Table::parse(&replaced).is_some());
    }

    #[test]
    fn replacing_table_text_keeps_optional_edges_and_separator_escapes() {
        let src = "a | b\r\n--- | ---\r\nc | d\r\n";
        let (updated, caret) = Table::replace_selection_in_table(src, 0, 0..5, "").unwrap();
        assert_eq!(Table::parse(&updated).unwrap().rows[0], ["", ""]);
        assert_eq!(caret, 2);
        assert!(updated.ends_with("\r\n--- | ---\r\nc | d\r\n"));
        let src = "left | right\n---- | -----";
        let (updated, _) = Table::replace_selection_in_table(src, 0, 3..9, "X").unwrap();
        assert!(updated.starts_with("lefX | ght\n"));

        let src = "|h1|h2|\n|---|---|\n|a|bc|\n";
        let start = src.find("|a|").unwrap() + 1;
        let end = src.find("bc").unwrap() + 1;
        let (updated, caret) = Table::replace_selection_in_table(src, 0, start..end, "\\").unwrap();
        assert_eq!(Table::parse(&updated).unwrap().rows[1], ["\\", "c"]);
        assert_eq!(caret, start + 1);

        let separator = src.find("a|b").unwrap() + 1;
        assert!(Table::replace_selection_in_table(src, 0, separator..separator + 1, "").is_none());
    }

    #[test]
    fn copying_one_cell_excludes_padding_at_the_selection_end() {
        let src = "| a | b | c |\n| --- | --- | --- |\n| 文本 |";
        let start = src.find("文本").unwrap();
        let copy = Table::extract_selection_clipboard(
            src,
            0,
            start..start + "文本".len(),
            crate::MarkdownOptions::default(),
        )
        .unwrap();
        assert!(!copy.multi_cell);
        assert_eq!(copy.plain, "文本");
    }

    #[test]
    fn format_selection_in_table_formats_each_touched_cell_preserving_pipes() {
        let src = "| Hello | World |\n| --- | --- |\n| Foo | Bar |";
        let base = 0usize;
        let start = src.find("llo").unwrap();
        let end = src.find("Wor").unwrap() + 3;
        let (formatted, next_sel) = Table::format_selection_in_table(
            src,
            base,
            start..end,
            crate::FormatCmd::Bold,
            crate::MarkdownOptions::default(),
        )
        .unwrap();
        assert_eq!(formatted, "| He**llo** | **Wor**ld |\n| --- | --- |\n| Foo | Bar |");
        assert!(Table::parse(&formatted).is_some());
        assert!(next_sel.start < next_sel.end);
    }

    #[test]
    fn extract_selection_clipboard_handles_single_and_multi_cell_selections() {
        let src = "| **甲** | 乙 |\n| --- | --- |\n| 丙 | 丁 |";
        let opts = crate::MarkdownOptions::default();

        // 单格选区
        let s0 = src.find("**甲**").unwrap();
        let single =
            Table::extract_selection_clipboard(src, 0, s0..(s0 + "**甲**".len()), opts).unwrap();
        assert!(!single.multi_cell);
        assert_eq!(single.default_text, "**甲**");
        assert_eq!(single.plain, "甲");
        assert!(single.html.contains("<strong>甲</strong>"));

        // 跨格跨行选区
        let e1 = src.find("丙").unwrap() + "丙".len();
        let multi = Table::extract_selection_clipboard(src, 0, s0..e1, opts).unwrap();
        assert!(multi.multi_cell);
        assert_eq!(multi.default_text, "**甲**\t乙\n丙");
        assert_eq!(multi.plain, "甲\t乙\n丙");
        assert!(multi.markdown.starts_with("| **甲** | 乙 |"));
        assert!(multi.html.contains("<table"));
        assert!(multi.html.contains("<strong>甲</strong>"));
    }

    #[test]
    fn parses_and_roundtrips_tables_nested_in_blockquotes_and_lists() {
        let doc = "> | 列1 | 列2 |\n> | --- | --- |\n> | 引用表 | OK |\n";
        let md = crate::Markdown::parse(doc);
        assert_eq!(md.tables.len(), 1);
        let range = md.tables[0].clone();
        let slice = &doc[range.clone()];
        let mut table = Table::parse(slice).expect("引用块内表格应可解析");
        assert_eq!(table.rows, vec![vec!["列1", "列2"], vec!["引用表", "OK"]]);

        let raw_spans = Table::raw_cell_spans(slice);
        assert_eq!(&slice[raw_spans[0][0].clone()], "列1");
        assert_eq!(&slice[raw_spans[0][1].clone()], "列2");
        assert_eq!(&slice[raw_spans[1][0].clone()], "引用表");
        assert_eq!(&slice[raw_spans[1][1].clone()], "OK");

        // 结构化增行并按原容器前缀写回，必须保留续行 `> `。
        table.insert_row(2);
        table.rows[2] = vec!["新增".into(), "行".into()];
        let encoded = table.encode_for_source(slice, "\n");
        assert_eq!(
            encoded,
            "| 列1 | 列2 |\n> | --- | --- |\n> | 引用表 | OK |\n> | 新增 | 行 |\n"
        );
        assert_eq!(Table::parse(&encoded), Some(table.clone()));

        // 美化写回同样保留续行 `> `。
        let pretty = table.encode_pretty_for_source(slice, "\n");
        assert!(pretty.lines().skip(1).all(|l| l.starts_with("> |")));
        assert_eq!(Table::parse(&pretty), Some(table));

        // 跨格选区替换保留引用前缀。
        let s = range.start + slice.find("引用表").unwrap();
        let e = range.start + slice.find("OK").unwrap() + 2;
        let (replaced, _) =
            Table::replace_selection_in_table(slice, range.start, s..e, "改写").unwrap();
        assert!(replaced.contains("\n> | 改写 |  |"));
        assert!(Table::parse(&replaced).is_some());

        // 多级引用与列表嵌套表格。
        let deep_quote = "> > | A | B |\n> > | --- | --- |\n> > | 1 | 2 |\n";
        let deep_md = crate::Markdown::parse(deep_quote);
        let deep_slice = &deep_quote[deep_md.tables[0].clone()];
        let mut deep_tbl = Table::parse(deep_slice).expect("多级引用表格应可解析");
        assert_eq!(deep_tbl.rows, vec![vec!["A", "B"], vec!["1", "2"]]);
        deep_tbl.insert_row(2);
        let deep_enc = deep_tbl.encode_for_source(deep_slice, "\n");
        assert!(deep_enc.lines().skip(1).all(|l| l.starts_with("> > |")));

        let list_doc = "- | A | B |\n  | --- | --- |\n  | 1 | 2 |\n";
        let list_md = crate::Markdown::parse(list_doc);
        let list_slice = &list_doc[list_md.tables[0].clone()];
        let mut list_tbl = Table::parse(list_slice).expect("列表内表格应可解析");
        assert_eq!(list_tbl.rows, vec![vec!["A", "B"], vec!["1", "2"]]);
        list_tbl.insert_row(2);
        let list_enc = list_tbl.encode_for_source(list_slice, "\n");
        assert!(list_enc.lines().skip(1).all(|l| l.starts_with("  |")));
    }

    #[test]
    fn matches_typora_1_14_9_on_asymmetric_header_only_minimal_and_edge_tables() {
        // 1. 最简无外竖线表格 + 无空行普通续行（不含有效 `|` 时收束表格并另起独立段落）。
        let minimal = "a | b\n- | -\n1 | 2\n紧跟表格无空行的段落。\n";
        let md_min = crate::Markdown::parse(minimal);
        assert_eq!(md_min.tables.len(), 1);
        let t_min = Table::parse(&minimal[md_min.tables[0].clone()]).unwrap();
        assert_eq!(t_min.rows, vec![vec!["a", "b"], vec!["1", "2"]]);
        let para_pos = minimal.find("紧跟表格无空行的段落。").unwrap();
        assert!(
            md_min.blocks.iter().any(|b| {
                b.kind == crate::BlockKind::Paragraph
                    && b.range.start <= para_pos
                    && para_pos < b.range.end
            }),
            "紧跟最简表格无空行的段落应解析为独立段落块: blocks={:?}",
            md_min.blocks
        );

        // 2. 欠列与超列行：按表头 3 列渲染，不拒绝解析也不吞行；就地单格编辑不影响未触及溢出列。
        let asym = "| 表头1 | 表头2 | 表头3 |\n| --- | --- | --- |\n| 少一列 | 仅两列 |\n| 多一列 | 2 | 3 | 溢出第4列 |\n";
        let t_asym = Table::parse(asym).expect("超列行表格应按表头列数解析");
        assert_eq!(
            t_asym.rows,
            vec![
                vec!["表头1", "表头2", "表头3"],
                vec!["少一列", "仅两列", ""],
                vec!["多一列", "2", "3"],
            ]
        );
        let spans = Table::raw_cell_spans(asym);
        assert_eq!(spans[2].len(), 3);
        assert_eq!(&asym[spans[2][0].clone()], "多一列");
        assert_eq!(&asym[spans[2][2].clone()], "3");

        // 3. 仅表头无数据行。
        let header_only = "| H1 | H2 |\n| --- | --- |\n";
        let t_head = Table::parse(header_only).expect("仅表头表格应可解析");
        assert_eq!(t_head.rows, vec![vec!["H1", "H2"]]);

        // 4. 列数不匹配不是表格。
        let mismatch = "| A | B | C |\n| --- | --- |\n";
        assert!(Table::parse(mismatch).is_none());
        assert!(crate::Markdown::parse(mismatch).tables.is_empty());
    }

    #[test]
    fn matches_typora_1_14_9_pipe_splitting_for_escaped_backslash_inline_code_and_math() {
        let src = "| 列1 | 列2 |\n| --- | --- |\n| \\\\| 会拆列 |\n| `x | y` | **结束** |\n";
        let md = crate::Markdown::parse_with(src, crate::MarkdownOptions::all());
        assert_eq!(md.tables.len(), 1);
        let tbl = Table::parse_with(&src[md.tables[0].clone()], true).unwrap();
        assert_eq!(
            tbl.rows,
            vec![
                vec!["列1", "列2"],
                vec!["\\\\", "会拆列"],
                vec!["`x | y`", "**结束**"],
            ]
        );

        // 行内样式与替换同步修正：`\\` 转义为 `\`、`` `x | y` `` 拥有行内代码样式、`**结束**` 拥有加粗样式。
        let bs_pos = src.find("\\\\").unwrap();
        assert!(
            md.replacements
                .iter()
                .any(|r| r.range == (bs_pos..bs_pos + 2) && r.text == "\\"),
            "replacements={:?}",
            md.replacements
        );
        let code_pos = src.find("`x | y`").unwrap();
        assert!(
            md.styles
                .iter()
                .any(|s| s.range == (code_pos..code_pos + "`x | y`".len()) && s.style == crate::Style::Code),
            "styles={:?}",
            md.styles
        );
        let bold_pos = src.find("**结束**").unwrap();
        assert!(
            md.styles
                .iter()
                .any(|s| s.range == (bold_pos..bold_pos + "**结束**".len()) && s.style == crate::Style::Strong),
            "styles={:?}",
            md.styles
        );

        // 行内公式开启时保护 `$a | b$` 不拆列，且支持 Typora 欠列回退（`$1 | $2` 仍拆成两列）。
        let math_tbl = "| 列1 | 列2 |\n| --- | --- |\n| $a | b$ | 结束 |\n| $1 | $2 |\n";
        let parsed_math = Table::parse_with(math_tbl, true).unwrap();
        assert_eq!(
            parsed_math.rows,
            vec![
                vec!["列1", "列2"],
                vec!["$a | b$", "结束"],
                vec!["$1", "$2"],
            ]
        );
    }

    #[test]
    fn line_has_table_pipe_respects_escapes_inline_code_and_strict_inline_math() {
        use super::line_has_table_pipe;

        assert!(!line_has_table_pipe("", true));
        assert!(!line_has_table_pipe("   ", true));
        assert!(!line_has_table_pipe("|", true));
        assert!(!line_has_table_pipe("普通段落文本", true));
        assert!(!line_has_table_pipe(r"a \| b", true));
        assert!(!line_has_table_pipe("`x | y`", true));
        assert!(!line_has_table_pipe("$a | b$", true));
        assert!(!line_has_table_pipe("$$a | b$$", true));
        // 关闭行内公式时 `$a | b$` 中的 `|` 视为有效表格管道符。
        assert!(line_has_table_pipe("$a | b$", false));
        // `$1 | $2` 闭合 `$` 前有空白，不构成合法行内公式，`|` 仍为有效表格管道符。
        assert!(line_has_table_pipe("$1 | $2", true));
        assert!(line_has_table_pipe(r"a \\| b", true));
        assert!(line_has_table_pipe("$a$ | $b$", true));
        assert!(line_has_table_pipe("| |", true));
        assert!(line_has_table_pipe("1 | 2", true));
    }

    #[test]
    fn edit_cell_in_source_preserves_minimal_tables_short_rows_and_trailing_backslashes() {
        // 1. 最简表格最小改动保活：普通改字不补外竖线；逐格清空首/末/全部单元格始终保持 2×2 合法表格。
        let mut src = "a | b\n- | -\n1 | 2".to_owned();
        let edit_normal = Table::edit_cell_in_source(&src, 0, 0, 0, 0..1, "aa", false).unwrap();
        assert_eq!(edit_normal.patch_range, 0..1);
        assert_eq!(edit_normal.replacement, "aa");
        src.replace_range(edit_normal.patch_range, &edit_normal.replacement);
        assert_eq!(src, "aa | b\n- | -\n1 | 2");

        // 清空全部 4 个单元格：仅在必要时补齐外侧 `|`，全程可解析且 `is_empty()` 最终为 true。
        for (r, c) in [(0, 0), (0, 1), (1, 1), (1, 0)] {
            let spans = Table::raw_cell_spans(&src);
            let span = spans[r][c].clone();
            let edit = Table::edit_cell_in_source(&src, 0, r, c, span, "", false)
                .unwrap_or_else(|| panic!("清空 ({r},{c}) 失败: src={src:?}"));
            src.replace_range(edit.patch_range, &edit.replacement);
            let parsed = Table::parse(&src).expect("清空单格后表格不得坍塌");
            assert_eq!(parsed.rows.len(), 2);
            assert_eq!(parsed.alignment.len(), 2);
            let next_spans = Table::raw_cell_spans(&src);
            assert!(
                edit.next_caret >= next_spans[r][c].start
                    && edit.next_caret <= next_spans[r][c].end,
                "光标应落在当前格内: caret={} span={:?} src={src:?}",
                edit.next_caret,
                next_spans[r][c]
            );
        }
        assert!(Table::parse(&src).unwrap().is_empty());

        // 2. 紧凑无空格最简表格 `a|b\n-|-\n1|2` 清空末格同样保活。
        let compact = "a|b\n-|-\n1|2";
        let c_spans = Table::raw_cell_spans(compact);
        let c_edit = Table::edit_cell_in_source(compact, 0, 1, 1, c_spans[1][1].clone(), "", false)
            .unwrap();
        let mut c_out = compact.to_owned();
        c_out.replace_range(c_edit.patch_range, &c_edit.replacement);
        let c_parsed = Table::parse(&c_out).unwrap();
        assert_eq!(c_parsed.rows, vec![vec!["a", "b"], vec!["1", ""]]);

        // 3. 欠列行编辑不存在的第 3 列：先物化缺失列分隔符再写入目标列。
        let short = "| A | B | C |\n| --- | --- | --- |\n| 1 |";
        let s_spans = Table::raw_cell_spans(short);
        let s_edit =
            Table::edit_cell_in_source(short, 0, 1, 2, s_spans[1][2].clone(), "Z", false).unwrap();
        let mut s_out = short.to_owned();
        s_out.replace_range(s_edit.patch_range, &s_edit.replacement);
        let s_parsed = Table::parse(&s_out).unwrap();
        assert_eq!(
            s_parsed.rows,
            vec![vec!["A", "B", "C"], vec!["1", "", "Z"]]
        );

        // 4. 紧凑表格格尾键入单个 `\`：自动补保护空格且光标停留在 `\` 后、保护空格前。
        let tight = "|a|b|\n|-|-|\n|1|2|";
        let t_spans = Table::raw_cell_spans(tight);
        let ins_pos = t_spans[1][0].end;
        let bs_edit =
            Table::edit_cell_in_source(tight, 0, 1, 0, ins_pos..ins_pos, "\\", false).unwrap();
        let mut t_out = tight.to_owned();
        t_out.replace_range(bs_edit.patch_range, &bs_edit.replacement);
        assert_eq!(Table::parse(&t_out).unwrap().rows[1], vec!["1\\", "2"]);
        assert_eq!(bs_edit.next_caret, ins_pos + 1);
    }

    #[test]
    fn append_to_last_cell_in_source_handles_multiline_pipes_minimal_and_short_rows() {
        // 标准表格 + 多行含 `|` 段落：换行转 `<br>`，`|` 转 `\|`，光标落在原末格末尾与并入文本之间。
        let std_tbl = "| A | B |\n| --- | --- |\n| 1 | 2 |\n";
        let (next, caret) =
            Table::append_to_last_cell_in_source(std_tbl, 10, "hi|there\nline2", false).unwrap();
        assert_eq!(next, "| A | B |\n| --- | --- |\n| 1 | 2hi\\|there<br>line2 |\n");
        let rel = caret - 10;
        assert_eq!(&next[rel..rel + 2], "hi");
        assert_eq!(&next[rel - 1..rel], "2");

        // 最简表格并入末格。
        let min_tbl = "a | b\n- | -\n1 | 2";
        let (min_next, min_caret) =
            Table::append_to_last_cell_in_source(min_tbl, 0, "hello", false).unwrap();
        assert_eq!(min_next, "a | b\n- | -\n1 | 2hello");
        assert_eq!(&min_next[..min_caret], "a | b\n- | -\n1 | 2");

        // 欠列末行并入最后一列：先物化缺失列再追加。
        let short_tbl = "| A | B | C |\n| --- | --- | --- |\n| 1 |";
        let (short_next, short_caret) =
            Table::append_to_last_cell_in_source(short_tbl, 0, "tail", false).unwrap();
        assert_eq!(
            Table::parse(&short_next).unwrap().rows[1],
            vec!["1", "", "tail"]
        );
        assert_eq!(&short_next[short_caret..short_caret + 4], "tail");
    }

    #[test]
    fn cross_table_selection_delete_whole_table_and_exit_below_plans() {
        use super::{
            plan_cross_table_selection_edit, plan_delete_whole_table, plan_exit_table_below,
        };
        use crate::{Markdown, Selection};

        let apply = |src: &str, plan: crate::EditPlan| -> (String, usize) {
            let mut out = src.to_owned();
            out.replace_range(plan.range, &plan.replacement);
            (out, plan.selection.head)
        };

        // 1. 表外上方 → 表内：保留表前分隔换行与表格结构。
        let doc1 = "hello world\n\n| A | B |\n| --- | --- |\n| 1 | 2 |";
        let md1 = Markdown::parse(doc1);
        let s1 = doc1.find("world").unwrap();
        let e1 = doc1.find('A').unwrap() + 1;
        let p1 = plan_cross_table_selection_edit(
            doc1,
            Selection { anchor: s1, head: e1 },
            &md1,
            false,
            "X",
        )
        .unwrap();
        let (out1, c1) = apply(doc1, p1);
        assert_eq!(out1, "hello X\n\n|  | B |\n| --- | --- |\n| 1 | 2 |");
        assert_eq!(c1, s1 + 1);

        // 2. 表内 → 表外下方（部分保留表格与表外剩余文本）。
        let doc2 = "| A | B |\n| --- | --- |\n| 1 | 2 |\n\nafter rest";
        let md2 = Markdown::parse(doc2);
        let s2 = doc2.find('2').unwrap();
        let e2 = doc2.find("rest").unwrap();
        let p2 = plan_cross_table_selection_edit(
            doc2,
            Selection { anchor: s2, head: e2 },
            &md2,
            false,
            "",
        )
        .unwrap();
        let (out2, _) = apply(doc2, p2);
        assert_eq!(out2, "| A | B |\n| --- | --- |\n| 1 |  |\n\nrest");

        // 3. 表内 → 表外下方且整张表被清空 → 整体删除表格及表后被选部分。
        let s3 = doc2.find('A').unwrap();
        let p3 = plan_cross_table_selection_edit(
            doc2,
            Selection { anchor: s3, head: e2 },
            &md2,
            false,
            "",
        )
        .unwrap();
        let (out3, c3) = apply(doc2, p3);
        assert_eq!(out3, "rest");
        assert_eq!(c3, 0);

        // 4. 跨双表（表 A 保留，表 B 保留，中间块删除）。
        let doc4 = "| A | B |\n| --- | --- |\n| 1 | 2 |\n\nmid\n\n| C | D |\n| --- | --- |\n| 3 | 4 |";
        let md4 = Markdown::parse(doc4);
        let s4 = doc4.find('2').unwrap();
        let e4 = doc4.find('C').unwrap() + 1;
        let p4 = plan_cross_table_selection_edit(
            doc4,
            Selection { anchor: s4, head: e4 },
            &md4,
            false,
            "",
        )
        .unwrap();
        let (out4, _) = apply(doc4, p4);
        let md4_after = Markdown::parse(&out4);
        assert_eq!(md4_after.tables.len(), 2);
        assert!(!out4.contains("mid"));

        // 5. 选区完整包住整张表 → 返回 None 交由常规块级选区删除。
        assert!(
            plan_cross_table_selection_edit(
                doc1,
                Selection {
                    anchor: 0,
                    head: doc1.len()
                },
                &md1,
                false,
                "",
            )
            .is_none()
        );

        // 6. plan_delete_whole_table 四种场景：唯一块 / 后有块 / 前有块 / 引用内。
        let only = "|  |  |\n| --- | --- |\n|  |  |";
        let md_only = Markdown::parse(only);
        let (out_only, c_only) = apply(
            only,
            plan_delete_whole_table(only, md_only.tables[0].clone(), &md_only),
        );
        assert_eq!(out_only, "");
        assert_eq!(c_only, 0);

        let with_next = "|  |  |\n| --- | --- |\n|  |  |\n\n# 标题";
        let md_next = Markdown::parse(with_next);
        let (out_next, c_next) = apply(
            with_next,
            plan_delete_whole_table(with_next, md_next.tables[0].clone(), &md_next),
        );
        assert_eq!(out_next, "# 标题");
        assert_eq!(c_next, 2);

        let with_prev = "上文\n\n|  |  |\n| --- | --- |\n|  |  |";
        let md_prev = Markdown::parse(with_prev);
        let (out_prev, c_prev) = apply(
            with_prev,
            plan_delete_whole_table(with_prev, md_prev.tables[0].clone(), &md_prev),
        );
        assert_eq!(out_prev, "上文");
        assert_eq!(c_prev, "上文".len());

        let quoted = "> |  |  |\n> | --- | --- |\n> |  |  |";
        let md_q = Markdown::parse(quoted);
        let (out_q, c_q) = apply(
            quoted,
            plan_delete_whole_table(quoted, md_q.tables[0].clone(), &md_q),
        );
        assert_eq!(out_q, "> ");
        assert_eq!(c_q, 2);

        // 7. plan_exit_table_below：文末顶层表格与引用内表格自动新建可见空段。
        let eof_tbl = "| a | b |\n| --- | --- |\n| 1 | 2 |";
        let md_eof = Markdown::parse(eof_tbl);
        let (out_eof, c_eof) =
            apply(eof_tbl, plan_exit_table_below(eof_tbl, md_eof.tables[0].clone(), "\n"));
        assert_eq!(out_eof, "| a | b |\n| --- | --- |\n| 1 | 2 |\n\n");
        assert_eq!(c_eof, out_eof.len());

        let eof_q = "> | a | b |\n> | --- | --- |\n> | 1 | 2 |";
        let md_eof_q = Markdown::parse(eof_q);
        let (out_eof_q, c_eof_q) =
            apply(eof_q, plan_exit_table_below(eof_q, md_eof_q.tables[0].clone(), "\n"));
        assert_eq!(out_eof_q, "> | a | b |\n> | --- | --- |\n> | 1 | 2 |\n>\n> ");
        assert_eq!(c_eof_q, out_eof_q.len());

        // 8. 回归：表内→表外多行段首行行尾删选保留表后空行，避免下续含 `|` 行被误吞为新表格行。
        let multi_after = "| A | B |\n| --- | --- |\n| 1 | 2 |\n\nafter\nx | y";
        let md_ma = Markdown::parse(multi_after);
        let s_ma = multi_after.find('2').unwrap();
        let e_ma = multi_after.find("after").unwrap() + "after".len();
        let p_ma = plan_cross_table_selection_edit(
            multi_after,
            Selection {
                anchor: s_ma,
                head: e_ma,
            },
            &md_ma,
            false,
            "",
        )
        .unwrap();
        let (out_ma, _) = apply(multi_after, p_ma);
        assert_eq!(out_ma, "| A | B |\n| --- | --- |\n| 1 |  |\n\nx | y");
        let md_ma_after = Markdown::parse(&out_ma);
        assert_eq!(
            Table::parse(&out_ma[md_ma_after.tables[0].clone()]).unwrap().rows.len(),
            2
        );

        // 9. 回归：表内→表外清空整表且前后均有块时折叠多余空行，不残留双空段。
        let sand = "before\n\n| A | B |\n| --- | --- |\n\nafter\n\nnext";
        let md_sand = Markdown::parse(sand);
        let s_sand = sand.find('A').unwrap();
        let e_sand = sand.find("after").unwrap() + "after".len();
        let p_sand = plan_cross_table_selection_edit(
            sand,
            Selection {
                anchor: s_sand,
                head: e_sand,
            },
            &md_sand,
            false,
            "",
        )
        .unwrap();
        let (out_sand, _) = apply(sand, p_sand);
        assert_eq!(out_sand, "before\n\nnext");

        // 10. 回归：非空引用内删空表不残留多余 `> ` 空行。
        let q_with_next = "> |  |  |\n> | --- | --- |\n> |  |  |\n>\n> next";
        let md_qn = Markdown::parse(q_with_next);
        let (out_qn, c_qn) = apply(
            q_with_next,
            plan_delete_whole_table(q_with_next, md_qn.tables[0].clone(), &md_qn),
        );
        assert_eq!(out_qn, "> next");
        assert_eq!(c_qn, 2);

        let q_with_prev = "> prev\n>\n> |  |  |\n> | --- | --- |\n> |  |  |";
        let md_qp = Markdown::parse(q_with_prev);
        let (out_qp, c_qp) = apply(
            q_with_prev,
            plan_delete_whole_table(q_with_prev, md_qp.tables[0].clone(), &md_qp),
        );
        assert_eq!(out_qp, "> prev");
        assert_eq!(c_qp, "> prev".len());
    }
}
