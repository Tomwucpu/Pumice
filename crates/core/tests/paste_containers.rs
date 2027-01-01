//! 全容器与字面块粘贴/复制对称性、围栏自动升级、单行结构保护、剪贴板清洗与选区覆写测试矩阵。

use pumice_core::{
    EditOptions, EditPlan, LineEnding, Markdown, MarkdownOptions, PasteMode, Selection,
    plan_convert_indented_code_to_fenced, plan_enter_with, plan_paste_with_context,
    plan_selection_erase, prefix_multiline_for_container, sanitize_clipboard_text,
    strip_container_prefixes_in_range,
};

fn live(text: &str, _at: usize) -> Markdown {
    Markdown::parse_live(text, MarkdownOptions::all(), None)
}

fn apply_paste(
    src: &str,
    sel: Selection,
    clip: &str,
    mode: PasteMode,
    opts: EditOptions,
) -> (String, Selection, Markdown) {
    let md = live(src, sel.head);
    let plan: EditPlan = plan_paste_with_context(src, sel, &md, clip, mode, opts);
    let mut out = src.to_owned();
    out.replace_range(plan.range, &plan.replacement);
    assert!(out.is_char_boundary(plan.selection.anchor), "{out:?}");
    assert!(out.is_char_boundary(plan.selection.head), "{out:?}");
    let after_md = live(&out, plan.selection.head);
    assert!(
        after_md.pending_fences.is_empty(),
        "粘贴后产生未闭合围栏: src={src:?}, clip={clip:?}, out={out:?}"
    );
    (out, plan.selection, after_md)
}

#[test]
fn tsv_paste_preserves_carriage_returns_at_the_caret() {
    let paragraph = "段落";
    for ending in ["\r", "\r\n"] {
        let source = format!("{paragraph}{ending}");
        let tsv = "名称\t值\n甲\t乙";
        let options = EditOptions::default();
        let caret = Selection::caret(paragraph.len() + 1);
        let (pasted, _, parsed) = apply_paste(&source, caret, tsv, PasteMode::Rich, options);
        assert!(pasted.starts_with(paragraph));
        assert!(pasted.ends_with(ending));
        assert_eq!(parsed.tables.len(), 1, "{pasted:?}");
    }
}

#[test]
fn sanitize_clipboard_text_matches_typora_rules() {
    assert_eq!(
        sanitize_clipboard_text("\r\n\n  a\u{00A0}b\u{200B}c\x01\x07\td\r\n  e\n\r\n", true),
        "  a bc\td\n  e"
    );
    assert_eq!(
        sanitize_clipboard_text("\n\n  code\n", true),
        "  code",
        "只裁首尾纯换行，绝不剥离首行代码缩进"
    );
    assert_eq!(sanitize_clipboard_text("\r\n\n\r", true), "");
    assert_eq!(sanitize_clipboard_text("\n\na\n\n", false), "\n\na\n\n");
}

#[test]
fn paste_multiline_prose_across_all_container_and_mixed_nesting() {
    let opts = EditOptions::default();
    let cases = [
        ("> ", "> ", "a\nb\n\nc", "> a\n> b\n>\n> c"),
        ("> > ", "> > ", "a\nb\n\nc", "> > a\n> > b\n> >\n> > c"),
        (">>", ">>", "a\nb\n\nc", ">>a\n>> b\n>>\n>> c"),
        ("- ", "- ", "a\nb\n\nc", "- a\n  b\n\n  c"),
        ("1. ", "1. ", "a\nb\n\nc", "1. a\n   b\n\n   c"),
        ("10. ", "10. ", "a\nb\n\nc", "10. a\n    b\n\n    c"),
        ("- [ ] ", "- [ ] ", "a\nb\n\nc", "- [ ] a\n  b\n\n  c"),
        ("- outer\n  - ", "  - ", "a\nb\n\nc", "- outer\n  - a\n    b\n\n    c"),
        ("> - ", "> - ", "a\nb\n\nc", "> - a\n>   b\n>\n>   c"),
        ("- > ", "- > ", "a\nb\n\nc", "- > a\n  > b\n  >\n  > c"),
        ("- > - ", "- > - ", "a\nb\n\nc", "- > - a\n  >   b\n  >\n  >   c"),
        ("> - > ", "> - > ", "a\nb\n\nc", "> - > a\n>   > b\n>   >\n>   > c"),
        ("10. > ", "10. > ", "a\nb\n\nc", "10. > a\n    > b\n    >\n    > c"),
    ];

    for (src, _marker, clip, expected) in cases {
        let (out, caret, _md) = apply_paste(src, Selection::caret(src.len()), clip, PasteMode::Rich, opts.clone());
        assert_eq!(out, expected, "src={src:?} clip={clip:?}");
        assert_eq!(caret, Selection::caret(expected.len()), "src={src:?}");
    }
}

#[test]
fn paste_into_nested_fenced_code_blocks_keeps_prefixes_and_upgrades_fences() {
    let opts = EditOptions::default();

    // 1. 各层容器嵌套围栏代码块内粘贴普通多行代码（含空行与首尾空行裁剪）。
    let containers = [
        ("", ""),
        ("> ", "> "),
        ("> > ", "> > "),
        ("- ", "  "),
        ("10. ", "    "),
        ("> - ", ">   "),
        ("- > ", "  > "),
        ("10. > ", "    > "),
    ];
    for (open_pre, cont_pre) in containers {
        let blank_pre = cont_pre.rfind('>').map_or("", |i| &cont_pre[..=i]);
        let src = format!("{open_pre}```rs\n{cont_pre}\n{cont_pre}```");
        let at = format!("{open_pre}```rs\n{cont_pre}").len();
        let clip = "\n\nfn main() {\n\n    println!(\"hi\");\n}\n\n";
        let (out, _caret, md) = apply_paste(&src, Selection::caret(at), clip, PasteMode::Rich, opts.clone());
        let expected = format!(
            "{open_pre}```rs\n{cont_pre}fn main() {{\n{blank_pre}\n{cont_pre}    println!(\"hi\");\n{cont_pre}}}\n{cont_pre}```"
        );
        assert_eq!(out, expected, "open={open_pre:?}");
        assert_eq!(md.code_blocks.len(), 1, "open={open_pre:?} out={out:?}");
        assert!(md.code_blocks[0].close_line.is_some(), "open={open_pre:?} out={out:?}");

        // 2. 复制侧剥离隐藏容器前缀：复制代码块正文后再重贴应完全无前缀残留。
        let cb = &md.code_blocks[0];
        let body_end = cb.editable_content_end(&out);
        let copied = strip_container_prefixes_in_range(&out, &md, cb.content.start..body_end);
        assert_eq!(
            copied,
            "fn main() {\n\n    println!(\"hi\");\n}",
            "open={open_pre:?} copied={copied:?}"
        );
    }

    // 3. 空嵌套围栏代码块（无中间空行）粘贴多行代码不粘连闭围栏。
    for (open_pre, cont_pre) in [("> ", "> "), ("- ", "  "), ("- > ", "  > "), ("10. > ", "    > ")] {
        let src = format!("{open_pre}```py\n{cont_pre}```");
        let at = format!("{open_pre}```py\n").len();
        let (out, _caret, md) = apply_paste(&src, Selection::caret(at), "a = 1\nb = 2", PasteMode::Rich, opts.clone());
        let expected = format!("{open_pre}```py\n{cont_pre}a = 1\n{cont_pre}b = 2\n{cont_pre}```");
        assert_eq!(out, expected, "empty fence open={open_pre:?}");
        assert_eq!(md.code_blocks.len(), 1, "out={out:?}");
        assert!(md.code_blocks[0].close_line.is_some(), "out={out:?}");
    }

    // 4. 自动升级外层围栏长度（顶层与嵌套），单次原子 EditPlan。
    for (open_pre, cont_pre) in [("", ""), ("> ", "> "), ("- ", "  "), ("> - ", ">   "), ("- > ", "  > ")] {
        let src = format!("{open_pre}```md\n{cont_pre}\n{cont_pre}```");
        let at = format!("{open_pre}```md\n{cont_pre}").len();
        let clip = "示例：\n```js\nconsole.log(1)\n```";
        let (out, _caret, md) = apply_paste(&src, Selection::caret(at), clip, PasteMode::Rich, opts.clone());
        let expected = format!(
            "{open_pre}````md\n{cont_pre}示例：\n{cont_pre}```js\n{cont_pre}console.log(1)\n{cont_pre}```\n{cont_pre}````"
        );
        assert_eq!(out, expected, "upgrade open={open_pre:?}");
        assert_eq!(md.code_blocks.len(), 1, "upgrade open={open_pre:?} out={out:?}");
        assert!(md.code_blocks[0].close_line.is_some(), "upgrade out={out:?}");
    }

    // 5. 内含 ```` 4 个反引号时升级到 5 个反引号。
    let src5 = "```md\n\n```";
    let clip5 = "````\ninner\n````";
    let (out5, _, md5) = apply_paste(src5, Selection::caret(6), clip5, PasteMode::Rich, opts.clone());
    assert_eq!(out5, "`````md\n````\ninner\n````\n`````");
    assert_eq!(md5.code_blocks.len(), 1);
}

#[test]
fn paste_into_nested_math_html_and_front_matter_preserves_containers() {
    let opts = EditOptions::default();

    // 1. 嵌套 `$$` 块级公式。
    for (open_pre, cont_pre) in [("> ", "> "), ("- ", "  "), ("- > ", "  > ")] {
        let src = format!("{open_pre}$$\n{cont_pre}\n{cont_pre}$$");
        let at = format!("{open_pre}$$\n{cont_pre}").len();
        let (out, _, md) = apply_paste(
            &src,
            Selection::caret(at),
            "\\begin{aligned}\na &= b\n\\end{aligned}",
            PasteMode::Rich,
            opts.clone(),
        );
        let expected = format!(
            "{open_pre}$$\n{cont_pre}\\begin{{aligned}}\n{cont_pre}a &= b\n{cont_pre}\\end{{aligned}}\n{cont_pre}$$"
        );
        assert_eq!(out, expected, "math open={open_pre:?}");
        assert!(md.math.iter().any(|m| m.kind == pumice_core::MathKind::Display));

        // 空闭合公式块。
        let empty_src = format!("{open_pre}$$\n{cont_pre}$$");
        let empty_at = format!("{open_pre}$$\n").len();
        let (empty_out, _, empty_md) = apply_paste(
            &empty_src,
            Selection::caret(empty_at),
            "x = 1\ny = 2",
            PasteMode::Rich,
            opts.clone(),
        );
        assert_eq!(
            empty_out,
            format!("{open_pre}$$\n{cont_pre}x = 1\n{cont_pre}y = 2\n{cont_pre}$$"),
            "empty math open={open_pre:?}"
        );
        assert!(empty_md.math.iter().any(|m| m.kind == pumice_core::MathKind::Display));
    }

    // 2. 嵌套 HTML 块。
    for (open_pre, cont_pre) in [("> ", "> "), ("- ", "  ")] {
        let src = format!("{open_pre}<div>\n{cont_pre}a\n{cont_pre}</div>");
        let at = format!("{open_pre}<div>\n{cont_pre}a").len();
        let (out, _, md) = apply_paste(
            &src,
            Selection::caret(at),
            "<p>1</p>\n<p>2</p>",
            PasteMode::Rich,
            opts.clone(),
        );
        let expected = format!("{open_pre}<div>\n{cont_pre}a<p>1</p>\n{cont_pre}<p>2</p>\n{cont_pre}</div>");
        assert_eq!(out, expected, "html open={open_pre:?}");
        assert_eq!(md.html_blocks.len(), 1, "html open={open_pre:?}");
    }

    // 3. 空 Front Matter 保护闭合 `---`。
    let fm = "---\n---";
    let (fm_out, fm_caret, fm_md) =
        apply_paste(fm, Selection::caret(4), "title: A\nauthor: B", PasteMode::Rich, opts);
    assert_eq!(fm_out, "---\ntitle: A\nauthor: B\n---");
    assert_eq!(fm_caret, Selection::caret("---\ntitle: A\nauthor: B".len()));
    assert!(fm_md.front_matter.is_some());
}

#[test]
fn single_line_inline_heading_alert_and_footnote_paste_rules() {
    let opts = EditOptions::default();

    // 1. 行内代码（含转义反引号与双反引号）折叠换行且不触发 URL 建链。
    let ic = "``a ` b``";
    let (ic_out, _, _) = apply_paste(ic, Selection::caret(5), "x\ny", PasteMode::Rich, opts.clone());
    assert_eq!(ic_out, "``a `x y b``");

    let ic_url = "`selected`";
    let (ic_url_out, _, _) = apply_paste(
        ic_url,
        Selection { anchor: 1, head: 9 },
        "https://example.com",
        PasteMode::Rich,
        opts.clone(),
    );
    assert_eq!(ic_url_out, "`https://example.com`");

    // 2. 行内公式禁用 URL 建链并折叠换行。
    let im = "$a+b$";
    let (im_out, _, _) = apply_paste(im, Selection::caret(2), "x\ny", PasteMode::Rich, opts.clone());
    assert_eq!(im_out, "$ax y+b$");
    let (im_url_out, _, _) = apply_paste(
        im,
        Selection { anchor: 1, head: 4 },
        "https://example.com",
        PasteMode::Rich,
        opts.clone(),
    );
    assert_eq!(im_url_out, "$https://example.com$");

    // 3. 链接定义折叠换行并禁用 URL 建链。
    let ld = "[ref]: https://old";
    let (ld_out, _, _) = apply_paste(ld, Selection::caret(ld.len()), "a\nb", PasteMode::Rich, opts.clone());
    assert_eq!(ld_out, "[ref]: https://olda b");

    // 4. ATX 标题后续行按外层容器前缀换行且不复制 `# `。
    let qh = "> # Title";
    let (qh_out, _, _) = apply_paste(qh, Selection::caret(qh.len()), "L1\nL2", PasteMode::Rich, opts.clone());
    assert_eq!(qh_out, "> # TitleL1\n> L2");
    let lh = "- # Title";
    let (lh_out, _, _) = apply_paste(lh, Selection::caret(lh.len()), "L1\nL2", PasteMode::Rich, opts.clone());
    assert_eq!(lh_out, "- # TitleL1\n  L2");

    // 5. GFM Alert 标题行保住 `[!NOTE]` 并换行补 `> `。
    let alert = "> [!NOTE]";
    let (alert_out, _, md_alert) =
        apply_paste(alert, Selection::caret(alert.len()), "line1\nline2", PasteMode::Rich, opts.clone());
    assert_eq!(alert_out, "> [!NOTE]\n> line1\n> line2");
    assert!(!md_alert.alerts.is_empty());

    // 6. 脚注定义后续行补 4 空格续行缩进。
    let fn_def = "[^1]: first";
    let (fn_out, _, _) =
        apply_paste(fn_def, Selection::caret(fn_def.len()), "a\nb", PasteMode::Rich, opts.clone());
    assert_eq!(fn_out, "[^1]: firsta\n    b");

    // 7. 代码块内选区粘贴 URL 不包裹为 Markdown 链接。
    let cb = "```rs\nhello\n```";
    let (cb_out, _, _) = apply_paste(
        cb,
        Selection { anchor: 6, head: 11 },
        "https://example.com",
        PasteMode::Rich,
        opts.clone(),
    );
    assert_eq!(cb_out, "```rs\nhttps://example.com\n```");

    // 8. 正文/引用散文内选区粘贴 URL 正常建链。
    let q = "> hello";
    let (q_out, _, _) = apply_paste(
        q,
        Selection { anchor: 2, head: 7 },
        "https://example.com",
        PasteMode::Rich,
        opts,
    );
    assert_eq!(q_out, "> [hello](https://example.com)");
}

#[test]
fn tsv_paste_plain_mode_list_tree_merge_selection_overwrite_and_crlf() {
    let opts = EditOptions::default();

    // 1. 容器内 TSV 自动转表全部行带容器前缀。
    let q_tsv = "> ";
    let (tsv_q_out, _, _) = apply_paste(
        q_tsv,
        Selection::caret(2),
        "H1\tH2\nV1\tV2",
        PasteMode::Rich,
        opts.clone(),
    );
    assert_eq!(tsv_q_out, "> | H1 | H2 |\n> | --- | --- |\n> | V1 | V2 |");

    let l_tsv = "- ";
    let (tsv_l_out, _, _) = apply_paste(
        l_tsv,
        Selection::caret(2),
        "H1\tH2\nV1\tV2",
        PasteMode::Rich,
        opts.clone(),
    );
    assert_eq!(tsv_l_out, "- | H1 | H2 |\n  | --- | --- |\n  | V1 | V2 |");

    // 2. Plain 模式（Ctrl+Shift+V）：跳过 TSV 与 URL 建链，但仍保留容器前缀。
    let (plain_tsv, _, _) = apply_paste(
        "> ",
        Selection::caret(2),
        "H1\tH2\nV1\tV2",
        PasteMode::Plain,
        opts.clone(),
    );
    assert_eq!(plain_tsv, "> H1\tH2\n> V1\tV2");

    // 3. 带续行与子项的多行同族列表合并（不误变成 `- - a`）。
    let list_clip = "- a\n  detail\n  - sub\n- b";
    let (merged_ul, _, _) = apply_paste("- ", Selection::caret(2), list_clip, PasteMode::Rich, opts.clone());
    assert_eq!(merged_ul, "- a\n  detail\n  - sub\n- b");

    let (merged_wide, _, _) = apply_paste("10. ", Selection::caret(4), "1. a\n   detail\n2. b", PasteMode::Rich, opts.clone());
    assert_eq!(merged_wide, "10. a\n    detail\n11. b");

    // 4. 跨行选区覆写粘贴：保留容器前缀并剥离尾行前缀。
    let cross_q = "> p1a\n>\n> p2b";
    let md_q = live(cross_q, 0);
    let sel_q = Selection {
        anchor: cross_q.find('a').unwrap(),
        head: cross_q.find('b').unwrap(),
    };
    let plan_q = plan_selection_erase(cross_q, sel_q, &md_q, opts.clone(), "X\nY").unwrap();
    let mut out_cross_q = cross_q.to_owned();
    out_cross_q.replace_range(plan_q.range, &plan_q.replacement);
    assert_eq!(out_cross_q, "> p1X\n> Yb");

    // 5. 多图片/多文件 PrefixedSnippet 前缀补齐。
    let q_img = "> text";
    let md_img = live(q_img, 0);
    let snippet = prefix_multiline_for_container(q_img, &md_img, q_img.len(), "\n\n![a](a.png)\n\n![b](b.png)", &opts);
    assert_eq!(snippet, "\n>\n> ![a](a.png)\n>\n> ![b](b.png)");

    // 6. 光标落在嵌套代码块隐藏前缀内时自动钳制到正文起点。
    let nested_cb = "> ```rs\n> let x = 1;\n> ```";
    let bad_at = nested_cb.find("> let").unwrap();
    let (clamped_out, _, clamped_md) = apply_paste(
        nested_cb,
        Selection::caret(bad_at),
        "let y = 0;\n",
        PasteMode::Rich,
        opts.clone(),
    );
    // 首尾换行会被裁剪，插入在 `let x = 1;` 之前，且不破坏行首 `> `。
    assert_eq!(clamped_out, "> ```rs\n> let y = 0;let x = 1;\n> ```");
    assert_eq!(clamped_md.code_blocks.len(), 1);

    // 7. CRLF 文档换行保持一致。
    let crlf_opts = EditOptions {
        default_line_ending: LineEnding::Crlf,
        ..opts
    };
    let crlf_src = "> ```rs\r\n> \r\n> ```";
    let (crlf_out, _, _) = apply_paste(
        crlf_src,
        Selection::caret("> ```rs\r\n> ".len()),
        "a\nb",
        PasteMode::Rich,
        crlf_opts,
    );
    assert_eq!(crlf_out, "> ```rs\r\n> a\r\n> b\r\n> ```");
}

#[test]
fn indented_code_block_paste_copy_and_nesting_preserve_prefixes() {
    let opts = EditOptions::default();
    let sample = "    这是前导 4 空格的缩进代码块\n    第二行缩进代码块";

    // 1. 顶层缩进代码块：code_line_content_start 必须跳过隐藏的 4 空格，行首/选区粘贴不溢出。
    let md_top = live(sample, 0);
    assert_eq!(md_top.code_blocks.len(), 1);
    let cb_top = &md_top.code_blocks[0];
    assert!(!cb_top.fenced);
    let line1_end = sample.find('\n').unwrap();
    let line2_start = line1_end + 1;
    assert_eq!(md_top.code_line_content_start(cb_top, 0, line1_end), 4);
    assert_eq!(
        md_top.code_line_content_start(cb_top, line2_start, sample.len()),
        line2_start + 4
    );

    // 行首字节 0（位于隐藏前缀内）粘贴多行文本（含空行），自动钳制到 byte 4 且保持单块。
    let (at0_out, _, at0_md) = apply_paste(
        sample,
        Selection::caret(0),
        "A\n\nB",
        PasteMode::Rich,
        opts.clone(),
    );
    assert_eq!(
        at0_out,
        "    A\n\n    B这是前导 4 空格的缩进代码块\n    第二行缩进代码块"
    );
    assert_eq!(at0_md.code_blocks.len(), 1);

    // 选区覆盖行首隐藏 4 空格时，粘贴仍保留前导 4 空格。
    let (sel_out, _, sel_md) = apply_paste(
        sample,
        Selection {
            anchor: 0,
            head: line1_end,
        },
        "X\nY",
        PasteMode::Rich,
        opts.clone(),
    );
    assert_eq!(sel_out, "    X\n    Y\n    第二行缩进代码块");
    assert_eq!(sel_md.code_blocks.len(), 1);

    // 粘贴已带 4 空格的源码文本时保留字面缩进（同时补语法前缀）。
    let (lit_out, _, lit_md) = apply_paste(
        sample,
        Selection::caret(4),
        "    lit1\n    lit2",
        PasteMode::Rich,
        opts.clone(),
    );
    assert_eq!(
        lit_out,
        "        lit1\n        lit2这是前导 4 空格的缩进代码块\n    第二行缩进代码块"
    );
    assert_eq!(lit_md.code_blocks.len(), 1);

    // Live 模式复制顶层缩进代码块剥离 4 空格语法前缀，往返粘回零多缩进。
    let copied_top = strip_container_prefixes_in_range(sample, &md_top, 0..sample.len());
    assert_eq!(copied_top, "这是前导 4 空格的缩进代码块\n第二行缩进代码块");
    let (rt_out, _, rt_md) = apply_paste(
        sample,
        Selection::caret(line2_start + 4),
        &copied_top,
        PasteMode::Rich,
        opts.clone(),
    );
    assert_eq!(
        rt_out,
        "    这是前导 4 空格的缩进代码块\n    这是前导 4 空格的缩进代码块\n    第二行缩进代码块第二行缩进代码块"
    );
    assert_eq!(rt_md.code_blocks.len(), 1);

    // 2. 顶层 Tab 缩进代码块保留 Tab 风格。
    let tab_src = "\tfirst\n\tsecond";
    let (tab_out, _, tab_md) = apply_paste(
        tab_src,
        Selection::caret(0),
        "a\nb",
        PasteMode::Rich,
        opts.clone(),
    );
    assert_eq!(tab_out, "\ta\n\tbfirst\n\tsecond");
    assert_eq!(tab_md.code_blocks.len(), 1);

    // 3. 嵌套缩进代码块：隐藏容器前缀 + 4 空格、支持空引用行、光标钳制、复制剥离与粘贴续行。
    let nested_cases = [
        (
            ">     line1\n>     line2",
            ">     ",
            ">     line1\n>     A\n>\n>     Bline2",
        ),
        (
            "-     line1\n      line2",
            "      ",
            "-     line1\n      A\n\n      Bline2",
        ),
        (
            "- item\n\n      line1\n      line2",
            "      ",
            "- item\n\n      line1\n      A\n\n      Bline2",
        ),
        (
            "10. >     line1\n    >     line2",
            "    >     ",
            "10. >     line1\n    >     A\n    >\n    >     Bline2",
        ),
    ];
    for (src, cont_pre, expected_paste) in nested_cases {
        let md = live(src, 0);
        assert_eq!(md.code_blocks.len(), 1, "src={src:?}");
        let cb = &md.code_blocks[0];
        assert!(!cb.fenced, "src={src:?}");

        // 第 2 行必须隐藏容器前缀 + 4 空格。
        let line2_ls = src.rfind('\n').unwrap() + 1;
        let line2_body_start = md.code_line_content_start(cb, line2_ls, src.len());
        assert_eq!(
            &src[line2_ls..line2_body_start],
            cont_pre,
            "src={src:?} line2_body_start={line2_body_start}"
        );

        // 复制整个嵌套缩进代码块正文应剥离第 2 行的容器前缀与 4 空格。
        let copied = strip_container_prefixes_in_range(src, &md, cb.range.start..cb.range.end);
        assert_eq!(copied, "line1\nline2", "src={src:?} copied={copied:?}");

        // 在第 2 行行首（隐藏前缀内）粘贴含空行的多行文本，应钳制并保持单一缩进代码块。
        let (out, _, after_md) = apply_paste(
            src,
            Selection::caret(line2_ls),
            "A\n\nB",
            PasteMode::Rich,
            opts.clone(),
        );
        assert_eq!(out, expected_paste, "src={src:?}");
        assert_eq!(after_md.code_blocks.len(), 1, "src={src:?} out={out:?}");
    }

    // 单行 `-     code` 粘贴多行内容也应按 CommonMark §5.2 补 `      `（2 列表 + 4 代码）。
    let single_ul_ind = "-     code";
    let (sul_out, _, sul_md) = apply_paste(
        single_ul_ind,
        Selection::caret(single_ul_ind.len()),
        "a\nb",
        PasteMode::Rich,
        opts.clone(),
    );
    assert_eq!(sul_out, "-     codea\n      b");
    assert_eq!(sul_md.code_blocks.len(), 1);

    // 引用缩进代码块中存在纯引用空行 `>` 时，在空行上粘贴仍保留 `>     ` 而非误缩为 `>`。
    let quote_ind_blank = ">     line1\n>\n>     line2";
    let blank_pos = quote_ind_blank.find("\n>\n").unwrap() + 1;
    let (qib_out, _, qib_md) = apply_paste(
        quote_ind_blank,
        Selection::caret(blank_pos),
        "X\nY",
        PasteMode::Rich,
        opts.clone(),
    );
    assert_eq!(qib_out, ">     line1\n>     X\n>     Y\n>     line2");
    assert_eq!(qib_md.code_blocks.len(), 1);

    // 4. 在引用缩进代码块首行的 4 空格内（`> |    line1`）粘贴不溢出。
    let quote_ind = ">     line1\n>     line2";
    let (qi_out, _, qi_md) = apply_paste(
        quote_ind,
        Selection::caret(2),
        "X\nY",
        PasteMode::Rich,
        opts.clone(),
    );
    assert_eq!(qi_out, ">     X\n>     Yline1\n>     line2");
    assert_eq!(qi_md.code_blocks.len(), 1);

    // 5. 将 4 空格缩进代码块源码粘贴进空容器，自然形成（嵌套）缩进代码块；在空引用行内粘贴也保留前缀。
    for (container, expected) in [
        ("", "    这是前导 4 空格的缩进代码块\n    第二行缩进代码块"),
        ("> ", ">     这是前导 4 空格的缩进代码块\n>     第二行缩进代码块"),
        ("- ", "-     这是前导 4 空格的缩进代码块\n      第二行缩进代码块"),
        ("- > ", "- >     这是前导 4 空格的缩进代码块\n  >     第二行缩进代码块"),
        ("10. > ", "10. >     这是前导 4 空格的缩进代码块\n    >     第二行缩进代码块"),
    ] {
        let (out, _, md) = apply_paste(
            container,
            Selection::caret(container.len()),
            sample,
            PasteMode::Rich,
            opts.clone(),
        );
        assert_eq!(out, expected, "container={container:?}");
        assert_eq!(md.code_blocks.len(), 1, "container={container:?} out={out:?}");
        assert!(!md.code_blocks[0].fenced, "container={container:?}");
    }

    // 6. 在非空引用正文行末尾粘贴 4 空格源码：不自动插空行升级，仅按普通多行文本补容器前缀。
    let prose_q = "> 正文";
    let (pq_out, _, pq_md) = apply_paste(
        prose_q,
        Selection::caret(prose_q.len()),
        sample,
        PasteMode::Rich,
        opts,
    );
    assert_eq!(
        pq_out,
        "> 正文    这是前导 4 空格的缩进代码块\n>     第二行缩进代码块"
    );
    assert!(pq_md.code_blocks.is_empty());
}

#[test]
fn indented_code_block_language_conversion_and_enter_stay_inside() {
    let opts = EditOptions::default();

    // 1. 顶层与嵌套缩进代码块按语言原子升级为围栏代码块（保留容器前缀与内部字面缩进）。
    let cases = [
        (
            "    let x = 1;\n        let y = 2;",
            "rust",
            "```rust\nlet x = 1;\n    let y = 2;\n```",
        ),
        (
            ">     let x = 1;\n>     let y = 2;",
            "rust",
            "> ```rust\n> let x = 1;\n> let y = 2;\n> ```",
        ),
        (
            "-     let x = 1;\n      let y = 2;",
            "rust",
            "- ```rust\n  let x = 1;\n  let y = 2;\n  ```",
        ),
        (
            "- item\n\n      let x = 1;\n      let y = 2;",
            "rust",
            "- item\n\n  ```rust\n  let x = 1;\n  let y = 2;\n  ```",
        ),
        (
            "10. >     let x = 1;\n    >     let y = 2;",
            "rust",
            "10. > ```rust\n    > let x = 1;\n    > let y = 2;\n    > ```",
        ),
        (
            "    ```js\n    console.log(1)\n    ```",
            "md",
            "````md\n```js\nconsole.log(1)\n```\n````",
        ),
    ];
    for (src, lang, expected) in cases {
        let md = live(src, 0);
        assert_eq!(md.code_blocks.len(), 1, "src={src:?}");
        let start = md.code_blocks[0].range.start;
        let plan =
            plan_convert_indented_code_to_fenced(src, &md, start, lang, opts.clone()).unwrap();
        let mut out = src.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        assert_eq!(out, expected, "src={src:?} lang={lang:?}");
        let after_md = live(&out, plan.selection.head);
        assert_eq!(after_md.code_blocks.len(), 1, "out={out:?}");
        assert!(after_md.code_blocks[0].fenced, "out={out:?}");
        assert_eq!(
            after_md.code_blocks[0].language.as_deref(),
            Some(lang),
            "out={out:?}"
        );
        assert!(after_md.code_blocks[0].close_line.is_some(), "out={out:?}");
    }

    // 2. 选择 plain 返回 None（保持缩进代码块不变）。
    let top = "    let x = 1;";
    let md_top = live(top, 0);
    assert!(plan_convert_indented_code_to_fenced(top, &md_top, 0, "plain", opts.clone()).is_none());

    // 3. 缩进代码块末尾 Enter：插入 `    ` 后在编辑行守护下仍属于同一代码块，再次 Enter 仍在内部换行。
    let enter_cases = [
        (
            "    line1\n    line2",
            "    line1\n    line2\n    ",
            "    line1\n    line2\n    \n    ",
            2usize,
            3usize,
        ),
        (
            ">     line1\n>     line2",
            ">     line1\n>     line2\n>     ",
            ">     line1\n>     line2\n>     \n>     ",
            2usize,
            3usize,
        ),
        (
            "- item\n\n      line1\n      line2",
            "- item\n\n      line1\n      line2\n      ",
            "- item\n\n      line1\n      line2\n      \n      ",
            4usize,
            5usize,
        ),
    ];
    for (src, after1_exp, after2_exp, line1_idx, line2_idx) in enter_cases {
        let md0 = live(src, 0);
        let p1 = plan_enter_with(src, Selection::caret(src.len()), &md0, false, opts.clone());
        let mut after1 = src.to_owned();
        after1.replace_range(p1.range, &p1.replacement);
        assert_eq!(after1, after1_exp, "first enter src={src:?}");
        let md1 = Markdown::parse_live(&after1, MarkdownOptions::all(), Some(line1_idx));
        assert_eq!(md1.code_blocks.len(), 1, "after1={after1:?}");
        assert_eq!(md1.code_blocks[0].range.end, after1.len(), "after1={after1:?}");

        let p2 = plan_enter_with(&after1, p1.selection, &md1, false, opts.clone());
        let mut after2 = after1.clone();
        after2.replace_range(p2.range, &p2.replacement);
        assert_eq!(after2, after2_exp, "second enter after1={after1:?}");
        let md2 = Markdown::parse_live(&after2, MarkdownOptions::all(), Some(line2_idx));
        assert_eq!(md2.code_blocks.len(), 1, "after2={after2:?}");
        assert_eq!(md2.code_blocks[0].range.end, after2.len(), "after2={after2:?}");
    }

    // 4. 嵌套缩进代码块首行末尾 Enter 必须补完整容器前缀 + 4 空格（不得退化为空 `\n`）。
    for (src, expected) in [
        (">     line1\n>     line2", ">     line1\n>     \n>     line2"),
        ("-     line1\n      line2", "-     line1\n      \n      line2"),
    ] {
        let md = live(src, 0);
        let eol1 = src.find('\n').unwrap();
        let p = plan_enter_with(src, Selection::caret(eol1), &md, false, opts.clone());
        let mut out = src.to_owned();
        out.replace_range(p.range, &p.replacement);
        assert_eq!(out, expected, "line1 enter src={src:?}");
    }
}

#[test]
fn paste_over_multibyte_selection_never_panics_on_char_boundary() {
    let opts = EditOptions::default();
    let src = "前文 围栏 测试\n第二行";
    let start = src.find("围栏").unwrap();
    let end = start + "围栏".len();

    // 普通多行覆写粘贴（选区末尾为 3 字节中文字符 '栏'）。
    let (out, _, _) = apply_paste(
        src,
        Selection { anchor: start, head: end },
        "新内容",
        PasteMode::Rich,
        opts.clone(),
    );
    assert_eq!(out, "前文 新内容 测试\n第二行");

    // 选中中文字符后粘贴 URL（触发 is_url_paste_allowed 尾端探测）。
    let (url_out, _, _) = apply_paste(
        src,
        Selection { anchor: start, head: end },
        "https://example.com",
        PasteMode::Rich,
        opts,
    );
    assert_eq!(url_out, "前文 [围栏](https://example.com) 测试\n第二行");
}
