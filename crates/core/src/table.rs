//! 表格 GFM 解析、序列化、原始单元格跨度与列宽分配。

use std::ops::Range;

pub use pulldown_cmark::Alignment;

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

    /// 提取表格首行与续行（分隔行及数据行）的容器前缀（如 `""` / `"> "` / `"> > "` / `"  "`）。
    pub fn container_prefixes(source: &str) -> (&str, &str) {
        let lines = split_line_bounds(source);
        if lines.len() < 2 {
            return ("", "");
        }
        let (l0_s, l0_e) = lines[0];
        let (l1_s, l1_e) = lines[1];
        let line0 = &source[l0_s..l0_e];
        let line1 = &source[l1_s..l1_e];
        let (cont_len, quote_depth) = scan_delimiter_container_prefix(line1);
        let first_len = if quote_depth > 0 {
            strip_leading_quote_markers(line0, quote_depth)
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

fn split_line_bounds(source: &str) -> Vec<(usize, usize)> {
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
fn scan_delimiter_container_prefix(line: &str) -> (usize, usize) {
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

fn table_quote_depth(source: &str) -> usize {
    let lines = split_line_bounds(source);
    if lines.len() < 2 {
        return 0;
    }
    let (l1_s, l1_e) = lines[1];
    scan_delimiter_container_prefix(&source[l1_s..l1_e]).1
}

/// 剥离表格单行的容器前缀（最多 `max_quotes` 层 `>` 与前导缩进空白）。
fn strip_row_container_prefix(line: &str, max_quotes: usize) -> usize {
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

/// 扫描行内公式跨度（对齐 Typora `/(^|[^\\])((\$+)([\s\S]*?[^$])\3(?!\$))/g`），跳过代码跨度与 `\$`。
fn find_inline_math_spans(line: &str, code_spans: &[Range<usize>]) -> Vec<Range<usize>> {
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
                if close_dollars == dollars && j > i + dollars {
                    found = Some(j + close_dollars);
                    break;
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
        let segs = split_row_segments(
            &line[prefix_len..],
            ls + prefix_len,
            inline_math,
            Some(cols),
        )?;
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
        // 1. 最简无外竖线表格 + 无空行普通续行（对标 Typora 1.14.9 与 GFM §4.10）。
        let minimal = "a | b\n- | -\n1 | 2\n紧跟表格无空行的段落。\n";
        let md_min = crate::Markdown::parse(minimal);
        assert_eq!(md_min.tables.len(), 1);
        let t_min = Table::parse(&minimal[md_min.tables[0].clone()]).unwrap();
        assert_eq!(
            t_min.rows,
            vec![
                vec!["a", "b"],
                vec!["1", "2"],
                vec!["紧跟表格无空行的段落。", ""],
            ]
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
}
