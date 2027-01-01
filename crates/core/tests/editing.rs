use pumice_core::{Alignment, Document, Markdown, Selection, Table};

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
    let text = "# 标题 **加粗**\r\n\r\n- [x] 任务\r\n\r\n![中文](./assets/cover.png)\n";
    let syntax = Markdown::parse(text);
    let tokens: Vec<_> = syntax
        .markers
        .iter()
        .map(|mark| &text[mark.token.clone()])
        .collect();
    assert_eq!(syntax.headings[0].title, "标题 加粗");
    // 列表标记（含尾随空白）现在也是可隐藏标记，由固定宽度的标记槽接管。
    assert_eq!(tokens, ["# ", "**", "**", "- ", "![中文](./assets/cover.png)"]);
    assert_eq!(&text[syntax.tasks[0].range.clone()], "[x]");
    assert_eq!(syntax.pictures[0].target, "./assets/cover.png");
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
    // 对标 Typora 1.14.9：超列行按表头列数截断显示，不再拒绝整表解析。
    let overflow = Table::parse("| a |\n| --- |\n| b | 丢失 |\n").expect("超列行应按表头列数解析");
    assert_eq!(overflow.alignment.len(), 1);
    assert_eq!(overflow.rows, vec![vec!["a"], vec!["b"]]);
}

#[test]
fn table_structural_commands_preserve_gfm_round_trip() {
    let source = "| H1 | H2 |\n| :--- | ---: |\n| A1 | A2 |\n| B1 | B2 |\n";
    let mut table = Table::parse(source).expect("表格应可解析");

    assert!(table.set_alignment(0, Alignment::Center));
    assert!(!table.set_alignment(0, Alignment::Center));
    assert_eq!(table.alignment, vec![Alignment::Center, Alignment::Right]);

    assert_eq!(table.insert_row(2), 2);
    table.rows[2] = vec!["M1".into(), "M2".into()];
    assert!(table.move_row(0, 3));
    assert_eq!(table.rows[0], ["A1", "A2"]);
    assert_eq!(table.rows[3], ["H1", "H2"]);

    assert_eq!(table.insert_column(1), 1);
    table.rows[0][1] = "MID".into();
    assert!(table.move_column(1, 2));
    assert_eq!(table.alignment, vec![Alignment::Center, Alignment::Right, Alignment::None]);
    assert_eq!(table.rows[0], ["A1", "A2", "MID"]);

    assert!(table.remove_row(1));
    assert!(table.remove_column(2));
    assert_eq!(Table::parse(&table.encode("\n")), Some(table.clone()));

    while table.rows.len() > 1 {
        assert!(table.remove_row(table.rows.len() - 1));
    }
    assert!(!table.remove_row(0));
    while table.alignment.len() > 1 {
        assert!(table.remove_column(table.alignment.len() - 1));
    }
    assert!(!table.remove_column(0));
}

#[test]
fn history_preserves_viewport_anchor_across_edits() {
    use pumice_core::{Document, Selection};
    let mut doc = Document::new("标题\n正文");
    let top = "标题\n".len();
    doc.edit(0..0, "前言\n", Selection::caret(0), Selection::caret(top));
    // 在视口上方插入多字节文本，来回切换历史后仍应指向同一段。
    let shifted = top + "前言\n".len();
    assert_eq!(doc.history_anchor(shifted, false), top);
    doc.undo().unwrap();
    assert_eq!(doc.history_anchor(top, true), shifted);
    doc.redo().unwrap();
    doc.edit(shifted..doc.len(), "新正文", Selection::caret(shifted), Selection::caret(shifted));
    assert_eq!(doc.history_anchor(shifted, false), shifted);
    assert_eq!(doc.history_anchor(shifted + "新".len(), false), shifted);
}
