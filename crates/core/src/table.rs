pub use pulldown_cmark::Alignment;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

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
            escaped = ch == '\\' && !escaped;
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
}
