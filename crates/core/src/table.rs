//! 表格 GFM 解析、序列化、原始单元格跨度与列宽分配。

use std::ops::Range;

pub use pulldown_cmark::Alignment;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use crate::{
    FormatCmd, Markdown, MarkdownOptions, Selection, markdown_to_html, plain_text_slice,
    plan_format, table_to_clipboard_html,
};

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
        let mut table = None;
        let mut row = None;
        for (event, range) in Parser::new_ext(source, Options::ENABLE_TABLES).into_offset_iter() {
            match event {
                Event::Start(Tag::Table(alignment)) if range == (0..source.len()) => {
                    table = Some(Self {
                        alignment,
                        rows: Vec::new(),
                    });
                }
                Event::Start(Tag::TableHead | Tag::TableRow) => row = Some(Vec::new()),
                Event::Start(Tag::TableCell) => {
                    row.as_mut()?.push(source.get(range)?.trim().to_string());
                }
                Event::End(TagEnd::TableHead | TagEnd::TableRow) => {
                    let table = table.as_mut()?;
                    let mut row = row.take()?;
                    row.resize(table.alignment.len(), String::new());
                    table.rows.push(row);
                }
                _ => {}
            }
        }
        let table = table?;
        // 屏蔽重新序列化可能丢弃超出列数的内容的表格。
        if physical_rows_fit(source, table.alignment.len()) {
            Some(table)
        } else {
            None
        }
    }

    pub fn encode(&self, newline: &str) -> String {
        let mut text = String::new();
        for (index, row) in self.rows.iter().enumerate() {
            append_row(&mut text, row.iter().map(String::as_str), newline);
            if index == 0 {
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
        let mut rows = Vec::new();
        let mut row: Option<Vec<std::ops::Range<usize>>> = None;
        let mut cols = 0;
        for (event, range) in Parser::new_ext(source, Options::ENABLE_TABLES).into_offset_iter() {
            match event {
                Event::Start(Tag::Table(alignment)) if range == (0..source.len()) => {
                    cols = alignment.len();
                }
                Event::Start(Tag::TableHead | Tag::TableRow) => row = Some(Vec::new()),
                Event::Start(Tag::TableCell) => {
                    if let Some(current) = row.as_mut() {
                        let raw = source.get(range.clone()).unwrap_or("");
                        let lead = raw.len() - raw.trim_start().len();
                        let trail = raw.len() - raw.trim_end().len();
                        let start = range.start + lead;
                        let end = range.end.saturating_sub(trail).max(start);
                        current.push(start..end);
                    }
                }
                Event::End(TagEnd::TableHead | TagEnd::TableRow) => {
                    if let Some(mut current) = row.take() {
                        let fallback = current.last().map_or(0, |r| r.end);
                        current.resize(cols, fallback..fallback);
                        rows.push(current);
                    }
                }
                _ => {}
            }
        }
        rows
    }

    /// 解析每个单元格内容在 `source` 中的编辑期字节范围（与 `rows` 行列下标一一对应）。
    ///
    /// 与 [`Table::cell_spans`] 不同，本函数仅剥离管道符两侧各 1 个标准填充空格，
    /// 保留用户正在键入的前导/尾随空格，避免输入空格后光标掉出单元格区间。
    pub fn raw_cell_spans(source: &str) -> Vec<Vec<std::ops::Range<usize>>> {
        let mut rows = Vec::new();
        let mut cols = 0;
        let bytes = source.as_bytes();
        let mut line_start = 0;
        let mut row_idx = 0usize;

        while line_start < bytes.len() {
            let rel_end = bytes[line_start..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len() - line_start, |p| p);
            let mut line_end = line_start + rel_end;
            if line_end > line_start && bytes[line_end - 1] == b'\r' {
                line_end -= 1;
            }
            let line = &source[line_start..line_end];
            // 跳过 GFM 分隔行（第 1 物理行）。
            if row_idx == 1 {
                line_start += rel_end + usize::from(line_start + rel_end < bytes.len());
                row_idx += 1;
                continue;
            }

            let mut pipes = Vec::new();
            let mut escaped = false;
            for (rel, ch) in line.char_indices() {
                if ch == '|' && !escaped {
                    pipes.push(line_start + rel);
                }
                escaped = ch == '\\';
            }
            let trim_rel_start = line.len() - line.trim_start().len();
            let leading_pipe = line[trim_rel_start..].starts_with('|');
            let trim_rel_end = line.trim_end().len();
            let trailing_pipe = pipes
                .last()
                .is_some_and(|&pipe| pipe + 1 == line_start + trim_rel_end);

            let mut seg_bounds = Vec::new();
            if leading_pipe {
                let first_pipe = pipes[0];
                let mut prev = first_pipe + 1;
                for &pipe in &pipes[1..] {
                    seg_bounds.push((prev, pipe));
                    prev = pipe + 1;
                }
                if !trailing_pipe {
                    seg_bounds.push((prev, line_start + trim_rel_end));
                }
            } else {
                let mut prev = line_start + trim_rel_start;
                for &pipe in &pipes {
                    seg_bounds.push((prev, pipe));
                    prev = pipe + 1;
                }
                if !trailing_pipe {
                    seg_bounds.push((prev, line_start + trim_rel_end));
                }
            }

            let mut current = Vec::with_capacity(seg_bounds.len());
            for (mut s, mut e) in seg_bounds {
                if s < e && bytes[s] == b' ' {
                    s += 1;
                }
                if e > s && bytes[e - 1] == b' ' {
                    e -= 1;
                }
                current.push(s..e);
            }

            if row_idx == 0 {
                cols = current.len();
            } else if current.len() < cols {
                let fallback = current.last().map_or(line_start + trim_rel_end, |r| r.end);
                current.resize(cols, fallback..fallback);
            } else if current.len() > cols {
                current.truncate(cols);
            }
            rows.push(current);

            line_start += rel_end + usize::from(line_start + rel_end < bytes.len());
            row_idx += 1;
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
        if sel.is_empty() {
            return Vec::new();
        }
        let spans = Self::raw_cell_spans(source);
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
        let table_end = table_start + source.len();
        if sel.is_empty() || sel.start < table_start || sel.end > table_end {
            return None;
        }
        let slices = Self::selection_slices(source, table_start, sel);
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
                let joined_backslash =
                    escaped.ends_with('\\') || (escaped.is_empty() && prefix.ends_with('\\'));
                let escaped_pipe = original[..end].ends_with('\\');
                // GFM 将反斜杠紧邻的管道符视为格内文字，即使前面已有反斜杠。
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
            // 清空首尾格后补上缺失的外侧管道符，保留其余行原有的写法。
            let original_content = original.trim();
            let updated_content = line.trim();
            let add_left = !original_content.starts_with('|')
                && (updated_content.is_empty() || updated_content.starts_with('|'));
            let add_right = (!original_content.ends_with('|') || original_content.ends_with("\\|"))
                && (updated_content.is_empty()
                    || (updated_content.ends_with('|') && !updated_content.ends_with("\\|")));
            if add_left {
                let indent = original.len() - original.trim_start().len();
                line.insert_str(indent, "| ");
                if first_in_row.row == first.row {
                    caret += 2;
                }
            }
            if add_right {
                line.push_str(" |");
            }
            next.replace_range(line_start..line_end, &line);
        }
        if Self::parse(&next).is_none() {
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
        let slices: Vec<TableCellSelectionSlice> = Self::selection_slices(source, table_start, sel)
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
            let plan = plan_format(
                cell_str,
                Selection {
                    anchor: local_s,
                    head: local_e,
                },
                &md,
                cmd,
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
        if Self::parse(&next).is_none() {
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
        let slices = Self::selection_slices(source, table_start, sel);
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

        let parsed = Self::parse(source)?;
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

fn physical_rows_fit(source: &str, columns: usize) -> bool {
    source.lines().all(|line| {
        let line = line.trim();
        let mut n: usize = 1;
        let mut escaped = false;
        for ch in line.chars() {
            if ch == '|' && !escaped {
                n += 1;
            }
            escaped = ch == '\\';
        }
        let edges = usize::from(line.starts_with('|'))
            + usize::from(line.ends_with('|') && !line.ends_with("\\|"));
        n.saturating_sub(edges) <= columns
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
}
