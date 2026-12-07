use pumice_core::{Document, Markdown, Selection, Table};

#[test]
fn unicode_history_tracks_saved_text() {
    let text = format!("{}a\u{301}👩‍💻\r\n中", "段".repeat(380));
    let mut document = Document::new(&text);
    let offset = "段".len() * 380;
    let accent = document.grapheme(offset, true);
    let emoji = document.grapheme(accent, true);
    assert_eq!(document.slice(offset..accent), "a\u{301}");
    assert_eq!(document.slice(accent..emoji), "👩‍💻");
    assert_eq!(document.from_utf16(document.to_utf16(emoji)), emoji);
    let before = Selection::caret(emoji);
    let after = Selection::caret(accent);
    document.edit(accent..emoji, "", before, after);
    assert!(document.is_dirty());
    assert_eq!(document.undo(), Some(before));
    assert!(!document.is_dirty());
    assert_eq!(document.redo(), Some(after));
}

#[test]
fn discovers_exact_markers_and_interactive_ranges() {
    let text = "# 标题 **加粗**\r\n\r\n- [x] 任务\r\n\r\n![中文](pumice-pending:a)\n";
    let syntax = Markdown::parse(text);
    let tokens: Vec<_> = syntax
        .markers
        .iter()
        .map(|mark| &text[mark.token.clone()])
        .collect();
    assert_eq!(syntax.headings[0].title, "标题 加粗");
    assert_eq!(tokens, ["# ", "**", "**", "![中文](pumice-pending:a)"]);
    assert_eq!(&text[syntax.tasks[0].range.clone()], "[x]");
    assert_eq!(syntax.pictures[0].target, "pumice-pending:a");
}

#[test]
fn table_round_trips_pipes_empty_cells_and_alignment() {
    let text = "| 甲 | 乙 |\r\n| :--- | ---: |\r\n| x\\|y | |\r\n";
    let syntax = Markdown::parse(text);
    let range = syntax.tables[0].clone();
    let mut table = Table::parse(&text[range]).expect("表格范围应该可独立解析");
    assert_eq!(table.rows[1], ["x\\|y", ""]);
    table.grow(3, 3);
    table.rows[2][2] = Table::cell_text("a|中");
    assert_eq!(Table::parse(&table.encode("\r\n")), Some(table));
    assert!(Table::parse("| a |\n| --- |\n| b | 丢失 |\n").is_none());
}
