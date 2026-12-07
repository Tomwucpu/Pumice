use pulldown_cmark::{Alignment, Event, Options, Parser, Tag, TagEnd};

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
