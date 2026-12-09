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
    use super::Table;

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
}
