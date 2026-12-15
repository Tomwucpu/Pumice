use pumice_core::{BlockTree, Markdown, MarkdownOptions, MathKind, Style, TopBlockKind};

fn with_inline() -> MarkdownOptions {
    MarkdownOptions {
        inline_math: true,
        ..MarkdownOptions::default()
    }
}

#[test]
fn formulas_keep_byte_ranges_and_display_blocks_when_inline_is_disabled() {
    let source =
        "中文 $E = mc^2$ 和 $$A = \\pi r^2$$\r\n$$\r\n\\ce{2H2 + O2 ->[点燃] 2H2O}\r\n$$\r\n尾段";
    let md = Markdown::parse_with(source, with_inline());
    let formulas: Vec<_> = md
        .math
        .iter()
        .map(|f| (f.kind, &source[f.content.clone()]))
        .collect();
    assert_eq!(
        formulas,
        vec![
            (MathKind::Inline, "E = mc^2"),
            (MathKind::Inline, "A = \\pi r^2"),
            (MathKind::Display, "\\ce{2H2 + O2 ->[点燃] 2H2O}\r\n"),
        ]
    );
    assert_eq!(Markdown::parse(source).math.len(), 1);
    let tree = BlockTree::build(source, &md);
    assert_eq!(
        tree.items
            .iter()
            .filter(|block| block.kind == TopBlockKind::Math)
            .count(),
        1
    );
}

#[test]
fn checks_escapes_currency_markdown_and_code() {
    let source = "\\$x\\$、$ 1$、$2 $、$3$9、\x60$y$\x60、$a\\$b$\n\n```text\n$$\n\\pi\n$$\n```\n\n$$\n未闭合";
    let formulas = Markdown::parse_with(source, with_inline()).math;
    assert_eq!(
        formulas
            .iter()
            .map(|f| &source[f.range.clone()])
            .collect::<Vec<_>>(),
        vec!["$a\\$b$"]
    );
    let source = "$*保留普通强调*$";
    let off = Markdown::parse(source);
    assert!(
        off.styles
            .iter()
            .any(|style| style.style == Style::Emphasis)
    );
    assert!(
        !Markdown::parse_with(source, with_inline())
            .styles
            .iter()
            .any(|style| style.style == Style::Emphasis)
    );
}
