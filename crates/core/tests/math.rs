use pumice_core::{
    BlockTree, Markdown, MarkdownOptions, MathAutoNumbering, MathDelimiter, MathKind, Style,
    TopBlockKind, count_doc_stats, markdown_to_html, needs_editing_line_guard,
};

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
        .map(|f| (f.kind, f.delimiter, &source[f.content.clone()]))
        .collect();
    assert_eq!(
        formulas,
        vec![
            (MathKind::Inline, MathDelimiter::Dollar, "E = mc^2"),
            (MathKind::Inline, MathDelimiter::DoubleDollar, "A = \\pi r^2"),
            (
                MathKind::Display,
                MathDelimiter::DoubleDollar,
                "\\ce{2H2 + O2 ->[点燃] 2H2O}\r\n"
            ),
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

#[test]
fn latex_paren_and_bracket_delimiters_match_typora_1_14_9() {
    let source = "\
- 美元符号定界符：质能方程 $E = mc^2$，求根 $x = \\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}$。
- LaTeX 定界符：欧拉恒等式 \\(e^{i\\pi} + 1 = 0\\)，集合关系 \\(A \\cap B \\subseteq A \\cup B\\)。
- 货币符号防误触：价格从 \\$19.99 涨到 \\$29.99；转义 \\\\(not_math\\\\) 与 `$a$`、`\\(b\\)`。

\\[
\\int_{-\\infty}^{+\\infty} e^{-x^2} \\, dx = \\sqrt{\\pi}
\\]

\\[ a_1 + a_2 = b \\]
";
    let md = Markdown::parse_with(source, with_inline());
    let extracted: Vec<_> = md
        .math
        .iter()
        .map(|f| (f.kind, f.delimiter, &source[f.content.clone()]))
        .collect();
    assert_eq!(
        extracted,
        vec![
            (MathKind::Inline, MathDelimiter::Dollar, "E = mc^2"),
            (
                MathKind::Inline,
                MathDelimiter::Dollar,
                "x = \\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}"
            ),
            (MathKind::Inline, MathDelimiter::Paren, "e^{i\\pi} + 1 = 0"),
            (
                MathKind::Inline,
                MathDelimiter::Paren,
                "A \\cap B \\subseteq A \\cup B"
            ),
            (
                MathKind::Display,
                MathDelimiter::Bracket,
                "\\int_{-\\infty}^{+\\infty} e^{-x^2} \\, dx = \\sqrt{\\pi}\n"
            ),
            (MathKind::Inline, MathDelimiter::Bracket, " a_1 + a_2 = b "),
        ]
    );
    // 禁用行内 `$...$` 但保留 LaTeX 定界符时：`\(...\)` 与 `\[...\]` 仍独立解析，`$...$` 不解析。
    let off_dollar = Markdown::parse_with(source, MarkdownOptions::default());
    assert_eq!(off_dollar.math.len(), 4);
    assert!(off_dollar
        .math
        .iter()
        .all(|f| matches!(f.delimiter, MathDelimiter::Paren | MathDelimiter::Bracket)));

    // 禁用 LaTeX 定界符但开启 `$...$` 时：仅 `$...$` 解析，`\( \)` 与 `\[ \]` 不解析。
    let off_latex = Markdown::parse_with(
        source,
        MarkdownOptions {
            inline_math: true,
            latex_delimiters: false,
            ..MarkdownOptions::default()
        },
    );
    assert_eq!(off_latex.math.len(), 2);
    assert!(off_latex
        .math
        .iter()
        .all(|f| f.delimiter == MathDelimiter::Dollar));
    // 公式内的下划线不应触发 Markdown 斜体样式。
    assert!(
        !md.styles.iter().any(|s| s.style == Style::Emphasis),
        "公式内下划线不应泄露为普通强调"
    );
}

#[test]
fn standalone_brackets_use_the_same_inline_rendering_as_parentheses() {
    let tex = r"\int_{-\infty}^{+\infty} e^{-x^2}\,dx = \sqrt{\pi}";
    let bracket = format!("说明\r\n\r\n  \\[{tex}\\] \t\r\n");
    let paren = format!("说明\r\n\r\n  \\({tex}\\) \t\r\n");
    let options = MarkdownOptions::default();
    let md = Markdown::parse_live(&bracket, options, Some(2));
    let [formula] = md.math.as_slice() else {
        panic!("独立单行应解析出一个公式");
    };
    assert_eq!(formula.kind, MathKind::Inline);
    assert_eq!(formula.delimiter, MathDelimiter::Bracket);
    assert_eq!(&bracket[formula.range.clone()], format!("\\[{tex}\\]"));
    assert_eq!(&bracket[formula.content.clone()], tex);
    assert!(md.math_index.blocks.is_empty());
    assert!(
        BlockTree::build(&bracket, &md)
            .items
            .iter()
            .all(|block| block.kind != TopBlockKind::Math)
    );
    assert_eq!(markdown_to_html(&bracket, options), markdown_to_html(&paren, options));

    // 保留独立单行的识别范围，代码中的定界符仍按原文处理。
    for literal in ["正文 \\[x\\]", "\\[x\\] 正文", "    \\[x\\]", "\x60\\[x\\]\x60", "\\[\\]"] {
        assert!(Markdown::parse_with(literal, options).math.is_empty(), "{literal}");
    }
}

#[test]
fn guard_prevents_editing_open_bracket_from_hijacking_next_display_math() {
    assert!(needs_editing_line_guard(None, "\\["));
    assert!(needs_editing_line_guard(None, "  \\[  "));
    assert!(!needs_editing_line_guard(None, "\\[ x \\]"));

    let source = "\\[\n正文\n\\[\nx^2\n\\]\n";
    let guarded = Markdown::parse_live(source, with_inline(), Some(0));
    assert_eq!(guarded.math.len(), 1);
    assert_eq!(&source[guarded.math[0].content.clone()], "x^2\n");
    assert_eq!(guarded.math[0].delimiter, MathDelimiter::Bracket);
}

#[test]
fn math_code_fence_is_atomic_block_while_latex_and_tex_stay_regular_code() {
    let mut big_math = String::from("```MATH\n");
    for i in 0..160 {
        big_math.push_str(&format!("x_{i} = {i} \\\\\n"));
    }
    big_math.push_str("```\n\n```latex\n\\section{Hi}\n```\n\n```tex\n\\alpha\n```\n");

    let md = Markdown::parse_with(&big_math, with_inline());
    assert_eq!(md.code_blocks.len(), 3);
    assert!(md.code_blocks[0].is_math_fence());
    assert!(!md.code_blocks[1].is_math_fence());
    assert!(!md.code_blocks[2].is_math_fence());

    let tree = BlockTree::build(&big_math, &md);
    // 160 行 math 围栏不得拆分为 CodeChunk。
    assert_eq!(
        tree.items
            .iter()
            .filter(|b| matches!(b.kind, TopBlockKind::CodeChunk { .. }))
            .count(),
        0
    );
    assert_eq!(md.math_index.blocks.len(), 1);
    assert_eq!(md.math_index.blocks[0].delimiter, MathDelimiter::Fence);
}

#[test]
fn doc_index_tracks_manual_tags_ams_and_all_numbering_and_labels() {
    let source = "\
$$
\\sum_{n=1}^{\\infty} \\frac{1}{n^2} = \\frac{\\pi^2}{6} \\label{eq:basel} \\tag{1}
$$

\\[
\\begin{align}
a &= b \\label{eq:a} \\\\
c &= d \\nonumber \\\\
e &= f \\label{eq:e}
\\end{align}
\\]

```math
x^2 + y^2 = z^2 \\label{eq:pyth}
```
";

    // 1. None 模式：仅手动 \tag 生效
    let none = Markdown::parse_with(source, with_inline());
    assert_eq!(none.math_index.blocks.len(), 3);
    assert_eq!(none.math_index.label_entry("eq:basel").unwrap().tag, "1");
    assert!(none.math_index.label_entry("eq:a").is_none());
    assert!(none.math_index.label_entry("eq:pyth").is_none());

    // 2. AMS 模式：align 编号 1、2（跳过 \nonumber），普通 ```math 块不编号
    let ams_opts = MarkdownOptions {
        inline_math: true,
        auto_numbering: MathAutoNumbering::Ams,
        ..MarkdownOptions::default()
    };
    let ams = Markdown::parse_with(source, ams_opts);
    assert_eq!(ams.math_index.blocks[0].eq_seed, 0);
    assert_eq!(ams.math_index.blocks[1].eq_seed, 0);
    assert_eq!(ams.math_index.blocks[1].eq_count, 2);
    assert_eq!(ams.math_index.blocks[2].eq_seed, 2);
    assert_eq!(ams.math_index.blocks[2].eq_count, 0);
    assert_eq!(ams.math_index.label_entry("eq:basel").unwrap().tag, "1");
    assert_eq!(ams.math_index.label_entry("eq:a").unwrap().tag, "1");
    assert_eq!(ams.math_index.label_entry("eq:e").unwrap().tag, "2");
    assert!(ams.math_index.label_entry("eq:pyth").is_none());

    // 3. All 模式：align 消耗 1、2，后续 ```math 消耗 3
    let all_opts = MarkdownOptions {
        inline_math: true,
        auto_numbering: MathAutoNumbering::All,
        ..MarkdownOptions::default()
    };
    let all = Markdown::parse_with(source, all_opts);
    assert_eq!(all.math_index.blocks[0].eq_count, 0); // 手动 \tag 不消耗自动计数
    assert_eq!(all.math_index.blocks[1].eq_seed, 0);
    assert_eq!(all.math_index.blocks[1].eq_count, 2);
    assert_eq!(all.math_index.blocks[2].eq_seed, 2);
    assert_eq!(all.math_index.blocks[2].eq_count, 1);
    assert_eq!(all.math_index.label_entry("eq:pyth").unwrap().tag, "3");
    assert_eq!(
        all.math_index.label_entry("eq:pyth").unwrap().block_start,
        all.math_index.blocks[2].start
    );
}

#[test]
fn doc_index_collects_top_level_macros_in_order_and_skips_begingroup_and_comments() {
    let source = "\
$$
% \\newcommand{\\commented}{0}
\\newcommand{\\vecA}[1]{\\mathbf{#1}}
\\DeclareMathOperator*{\\argmax}{arg\\,max}
$$

$$
\\begingroup
\\newcommand{\\localOnly}[1]{\\boldsymbol{#1}}
\\localOnly{v}
\\endgroup
$$

\\[
\\def\\vecB#1{\\vec{#1}}
\\vecA{x} + \\vecB{y}
\\]

末尾行内 $\\vecA{z}$。
";
    let md = Markdown::parse_with(source, with_inline());
    assert_eq!(md.math_index.macro_defs.len(), 3);

    // 第一个块之前无前置宏
    let b0 = md.math_index.blocks[0].start;
    let b1 = md.math_index.blocks[1].start;
    let b2 = md.math_index.blocks[2].start;
    let inline_start = md.math.last().unwrap().range.start;

    assert!(md.math_index.preamble_before(source, b0).is_none());

    let p1 = md.math_index.preamble_before(source, b1).unwrap();
    assert!(p1.contains("\\newcommand{\\vecA}[1]{\\mathbf{#1}}"));
    assert!(p1.contains("\\DeclareMathOperator*{\\argmax}{arg\\,max}"));
    assert!(!p1.contains("commented"));
    assert!(!p1.contains("localOnly"));

    // begingroup 内定义不透传给 b2
    let p2 = md.math_index.preamble_before(source, b2).unwrap();
    assert!(!p2.contains("localOnly"));
    assert!(!p2.contains("\\def\\vecB"));

    // 行内公式可看到 b0 和 b2 的全部顶层宏，仍看不到 localOnly
    let p_end = md.math_index.preamble_before(source, inline_start).unwrap();
    assert!(p_end.contains("\\vecA"));
    assert!(p_end.contains("\\def\\vecB#1{\\vec{#1}}"));
    assert!(!p_end.contains("localOnly"));
}

#[test]
fn html_export_and_stats_handle_latex_delimiters_and_math_fence() {
    let source = "\
公式 \\(a_1 + b_1\\) 与 $x < y$。

\\[
\\int_0^1 x^2 \\, dx
\\]

```math
E = mc^2
```
";
    let html = markdown_to_html(source, with_inline());
    assert!(html.contains("$a_1 + b_1$"), "行内 \\(...\\) 应完整导出：{html}");
    assert!(html.contains("$x &lt; y$"), "行内公式内 < 应转义：{html}");
    assert!(!html.contains("<em>"), "行内公式下划线不应被导出为斜体：{html}");
    assert!(html.contains("<p>$$\\int_0^1 x^2 \\, dx$$</p>"), "块级 \\[...\\] 导出失败：{html}");
    assert!(html.contains("<p>$$E = mc^2$$</p>"), "```math 围栏应导出为块级公式：{html}");

    // 统计对比：` ```math ` 与 `$$` 应得到相同词数（不把 `math` 语言标记计入词数）。
    let fenced = "```math\nE = mc^2\n```\n";
    let dollar = "$$\nE = mc^2\n$$\n";
    assert_eq!(
        count_doc_stats(fenced, with_inline()).words,
        count_doc_stats(dollar, with_inline()).words
    );
    // 统计应正确识别 \(...\)，不遗漏或误拆分。
    let paren_stats = count_doc_stats("欧拉 \\(e^{i\\pi} + 1 = 0\\)", with_inline());
    let dollar_stats = count_doc_stats("欧拉 $e^{i\\pi} + 1 = 0$", with_inline());
    assert_eq!(paren_stats.words, dollar_stats.words);
}

#[test]
fn legacy_inline_math_code_block_math_switch_and_html_svg_hook() {
    // 1. 旧版行内公式兼容模式：允许开闭空格与闭 `$` 后接数字，排除空 `$$`。
    let legacy_src = "兼容 $ x $\n紧邻数字 $a$1\n孤立 $$ 标记";
    let normal = Markdown::parse_with(legacy_src, with_inline());
    assert!(normal.math.is_empty());
    let legacy = Markdown::parse_with(
        legacy_src,
        MarkdownOptions {
            inline_math: true,
            legacy_inline_math: true,
            ..MarkdownOptions::default()
        },
    );
    let contents: Vec<&str> = legacy
        .math
        .iter()
        .map(|f| &legacy_src[f.content.clone()])
        .collect();
    assert_eq!(contents, vec![" x ", "a"]);

    // 2. 关闭代码块公式时，```math 按普通代码块处理，不纳入 math_index 且 HTML 导出为 pre/code。
    let fence_src = "```math\nx^2 + y^2 = z^2\n```";
    let no_fence_math = MarkdownOptions {
        inline_math: true,
        code_block_math: false,
        ..MarkdownOptions::default()
    };
    let parsed = Markdown::parse_with(fence_src, no_fence_math);
    assert!(parsed.math_index.blocks.is_empty());
    assert!(!parsed.code_blocks[0].is_math_fence_with(no_fence_math.code_block_math));
    let html = markdown_to_html(fence_src, no_fence_math);
    assert!(html.contains("<pre><code class=\"language-math\">"));

    // 3. HTML SVG 钩子：命中返回内联 SVG，未命中回退 LaTeX。
    let doc = "行内 $a+b$ 与块：\n\n$$\nc^2\n$$\n\n```math\nd^2\n```";
    let svg_html = pumice_core::markdown_to_html_with_math(
        doc,
        with_inline(),
        |tex, kind, _| Some(format!("<svg data-kind=\"{kind:?}\">{tex}</svg>")),
    );
    assert!(svg_html.contains("<svg data-kind=\"Inline\">a+b</svg>"));
    assert!(svg_html.contains("<p class=\"md-math-block\"><svg data-kind=\"Display\">c^2</svg></p>"));
    assert!(svg_html.contains("<p class=\"md-math-block\"><svg data-kind=\"Display\">d^2</svg></p>"));
}
