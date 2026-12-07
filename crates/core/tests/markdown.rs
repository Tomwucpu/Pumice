use pumice_core::Markdown;

const SAMPLE: &str = "# 标题\n\n> 引用一\n> 引用二\n\n- 甲\n- 乙\n\n```rust\nlet x = 1;\n```\n";

#[test]
fn fenced_code_block_reports_language_and_full_range() {
    let parsed = Markdown::parse(SAMPLE);
    assert_eq!(parsed.code_blocks.len(), 1);
    let block = &parsed.code_blocks[0];
    assert_eq!(block.language.as_deref(), Some("rust"));
    let source = &SAMPLE[block.range.clone()];
    assert!(source.starts_with("```rust"));
    assert!(source.trim_end().ends_with("```"));
    // 代码块依然保留 Code 样式，行内样式逻辑不受影响。
    assert!(
        parsed
            .styles
            .iter()
            .any(|style| matches!(style.style, pumice_core::Style::Code))
    );
}

#[test]
fn code_block_without_info_string_has_no_language() {
    let text = "```\nplain\n```\n";
    let parsed = Markdown::parse(text);
    assert_eq!(parsed.code_blocks.len(), 1);
    assert!(parsed.code_blocks[0].language.is_none());
}

#[test]
fn block_quote_covers_every_quoted_line() {
    let parsed = Markdown::parse(SAMPLE);
    assert_eq!(parsed.quotes.len(), 1);
    let source = &SAMPLE[parsed.quotes[0].clone()];
    assert!(source.starts_with("> 引用一"));
    assert!(source.contains("> 引用二"));
}

#[test]
fn list_items_are_reported_individually() {
    let parsed = Markdown::parse(SAMPLE);
    assert_eq!(parsed.items.len(), 2);
    assert!(SAMPLE[parsed.items[0].clone()].starts_with("- 甲"));
    assert!(SAMPLE[parsed.items[1].clone()].starts_with("- 乙"));
}

#[test]
fn nested_blocks_keep_outer_first_order() {
    let text = "> - 甲\n> - 乙\n";
    let parsed = Markdown::parse(text);
    assert_eq!(parsed.quotes.len(), 1);
    assert_eq!(parsed.items.len(), 2);
    assert!(parsed.quotes[0].start <= parsed.items[0].start);
    assert!(parsed.quotes[0].end >= parsed.items[1].end);
}

#[test]
fn headings_and_tasks_are_unaffected() {
    let text = "# 标题\n\n- [x] 完成\n- [ ] 未完成\n";
    let parsed = Markdown::parse(text);
    assert_eq!(parsed.headings.len(), 1);
    assert_eq!(parsed.tasks.len(), 2);
    assert!(parsed.tasks[0].checked);
    assert!(!parsed.tasks[1].checked);
    assert_eq!(parsed.items.len(), 2);
}
