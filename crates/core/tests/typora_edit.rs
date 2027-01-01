use pumice_core::*;
#[test]
fn selected_url_and_nested_stars() {
    let s = Selection { anchor: 0, head: 3 };
    assert_eq!(
        plan_paste("字", s, "mailto:a@b.co").replacement,
        "[字](mailto:a@b.co)"
    );
    let plan = plan_text_input("*字*", Selection { anchor: 1, head: 4 }, "*");
    assert_eq!(plan.replacement, "*字*");
    assert_eq!(plan.selection.range(), 2..5);
}
#[test]
fn empty_pairs_and_typing_markdown() {
    assert_eq!(
        plan_text_input("", Selection::caret(0), "(").replacement,
        "()"
    );
    assert_eq!(
        plan_text_input("", Selection::caret(0), "*").replacement,
        "*"
    );
}

#[test]
fn inline_boundaries_and_empty_content_erase_char_by_char() {
    for (s, pos, forward, expected, caret) in [
        ("**a👩‍💻**", "**a👩‍💻**".len(), false, "**a👩‍💻*", "**a👩‍💻*".len()),
        ("**好**", 0, true, "*好**", 0),
        ("<u>字x</u>", 0, true, "u>字x</u>", 0),
        ("[a](https://x.io)", "[a](https://x.io)".len(), false, "[a](https://x.io", "[a](https://x.io".len()),
        ("`code`", "`code`".len(), false, "`code", "`code".len()),
        ("**字**", "**字".len(), false, "****", 2),
        ("**字**", 2, true, "****", 2),
        ("<u>字</u>", "<u>字".len(), false, "<u></u>", 3),
        ("[a](https://x.io)", 2, false, "[](https://x.io)", 1),
    ] {
        let plan = plan_erase_with(
            s,
            Selection::caret(pos),
            &Markdown::parse(s),
            forward,
            EditOptions::default(),
        )
        .unwrap();
        let mut result = s.to_owned();
        result.replace_range(plan.range, &plan.replacement);
        assert_eq!(result, expected, "{s} pos={pos} fwd={forward}");
        assert_eq!(plan.selection, Selection::caret(caret), "{s} pos={pos} fwd={forward}");
        assert!(plan.expand_owner.is_none());
    }
}
#[test]
fn enter_completes_structures() {
    for (s, expected) in [
        ("---", "---\n\n---"),
        ("$$", "$$\n\n$$"),
        ("普通", "普通\n\n"),
        ("| a | b |", "| a | b |\n| --- | --- |\n|  |  |"),
    ] {
        let plan = plan_enter(s, Selection::caret(s.len()), &Markdown::parse(s), false);
        let mut result = s.to_owned();
        result.replace_range(plan.range, &plan.replacement);
        assert_eq!(result, expected);
    }
}
#[test]
fn html_math_and_alert_markers() {
    let text = "> [!TIP]\n> <kbd>K</kbd> 与 $x$";
    let md = Markdown::parse_with(text, pumice_core::MarkdownOptions::all());
    assert_eq!(md.alerts.len(), 1);
    assert_eq!(md.alerts[0].kind, AlertKind::Tip);
    assert_eq!(&text[md.alerts[0].tag.clone()], "[!TIP]");
    assert!(
        md.markers
            .iter()
            .any(|m| !m.block && &text[m.token.clone()] == "[!TIP]")
    );
    assert_eq!(md.inline_owners_at(2), vec![md.alerts[0].tag.clone()]);
    assert!(md.inline_spans.iter().any(|s| s.kind == Style::Keyboard));
    assert!(md.math.iter().any(|formula| &text[formula.content.clone()] == "x"));

    // 警告框首行按 Enter 直接续写下一行 `> `，不插空 `>` 分隔行；小写 `[!note]` 同样生效。
    let alert_line = "> [!note]";
    let enter_plan = plan_enter(
        alert_line,
        Selection::caret(alert_line.len()),
        &Markdown::parse(alert_line),
        false,
    );
    assert_eq!(enter_plan.replacement, "\n> ");
}

#[test]
fn list_numbering_is_one_edit() {
    let s = "1. A\r\n2. B\r\n3. C";
    let mut out = s.to_owned();
    let p = plan_enter(s, Selection::caret(4), &Markdown::parse(s), false);
    out.replace_range(p.range, &p.replacement);
    assert_eq!(out, "1. A\r\n2. \r\n3. B\r\n4. C");
    let p = plan_backspace(s, Selection::caret(3), &Markdown::parse(s)).unwrap();
    let mut out = s.to_owned();
    out.replace_range(p.range, &p.replacement);
    assert_eq!(out, "A\r\n\r\n1. B\r\n2. C");
}
#[test]
fn format_on_empty_line_creates_editable_prefix() {
    for (cmd, result) in [
        (FormatCmd::Heading(2), "## "),
        (FormatCmd::OrderedList, "1. "),
        (FormatCmd::Quote, "> "),
    ] {
        assert_eq!(
            plan_format("", Selection::caret(0), &Markdown::default(), cmd).replacement,
            result
        );
    }
}

#[test]
fn long_paragraph_tiles_cover_utf8_once() {
    let unit = "世界";
    let repeats = (ROW_CHUNK_BYTES * 4 * 5) / unit.len() + 1;
    let s = unit.repeat(repeats);
    let tree = BlockTree::build(&s, &Markdown::parse(&s));
    assert!(tree.items.len() >= 5);
    let mut at = 0;
    for n in tree.items {
        assert_eq!(n.range.start, at);
        assert!(n.range.len() <= ROW_CHUNK_BYTES * 4 + 3);
        assert_eq!(n.gap_before, 0.);
        assert!(s.is_char_boundary(n.range.end));
        at = n.range.end;
    }
    assert_eq!(at, s.len());
}

#[test]
fn empty_pairs_survive_focus_and_interactive_erasure() {
    for text in ["****", "====", "~~ ~~", "<u></u>", "[]()"] {
        let md = Markdown::parse_live(text, MarkdownOptions::default(), Some(0));
        assert!(md.empty_pairs.contains(&(0..text.len())));
        assert!(!md.styles.iter().any(|s| s.style == Style::Rule));
    }
    // 默认关闭 Markdown 自动配对时，在内容内部删掉最后一个字素保留空定界符。
    let md = Markdown::parse("**字**");
    let plan = plan_erase_with(
        "**字**",
        Selection::caret(5),
        &md,
        false,
        EditOptions::default(),
    )
    .unwrap();
    assert_eq!(plan.range, 2..5);
    assert_eq!(plan.replacement, "");
    assert_eq!(plan.selection, Selection::caret(2));
}
#[test]
fn block_tree_recognizes_cards_and_splits_fenced_code() {
    for (text, kind) in [
        ("[TOC]", TopBlockKind::Toc),
        ("> [!NOTE]\n> body", TopBlockKind::Alert(AlertKind::Note)),
        ("$$\nx+1\n$$", TopBlockKind::Math),
        ("[^x]: note", TopBlockKind::FootnoteDef),
        ("![a](b)", TopBlockKind::ImageBlock),
    ] {
        let t = BlockTree::build(text, &Markdown::parse(text));
        assert_eq!(t.items[0].kind, kind, "{text}");
    }
    let text = format!("~~~rust\n{}~~~", "x\n".repeat(129));
    let t = BlockTree::build(&text, &Markdown::parse(&text));
    assert_eq!(t.items.len(), 2);
    assert_eq!(t.items[1].first_line, 129);
    assert_eq!(t.items[1].gap_before, 0.);
}

#[test]
fn typing_in_empty_paragraph_preserves_block_spacing() {
    // 预编辑沿用原块树，提交首字后应具有相同的可见行和间距。
    let geometry = |text: &str| {
        BlockTree::build(text, &Markdown::parse(text)).items.into_iter()
            .map(|block| (block.first_line, block.gap_before)).collect::<Vec<_>>()
    };
    for (before, after) in [
        ("前\n\n", "前\n\n字"),
        ("前\n\n\n后", "前\n\n字\n\n后"),
        ("\n\n后", "字\n\n后"),
        ("\n\n", "字\n\n"),
    ] {
        // 线性 k-1 模型下 `"前\n\n\n后"` 的 L2 输字并自动补分隔换行后，行号由 3 移至 4，但所有段距保持一致。
        let g_before = geometry(before);
        let g_after = geometry(after);
        assert_eq!(g_before.len(), g_after.len(), "{before:?} -> {after:?}");
        for (a, b) in g_before.iter().zip(g_after.iter()) {
            assert_eq!(a.1, b.1, "{before:?} -> {after:?}");
        }
    }
}

#[test]
fn breaks_preserve_quote_structure_and_caret() {
    for nl in ["\n", "\r\n"] {
        for (soft, tail) in [(true, format!("{nl}> ")), (false, format!("{nl}>{nl}> "))] {
            let text = format!("前{nl}{nl}> 引用");
            let plan = plan_enter(&text, Selection::caret(text.len()), &Markdown::parse(&text), soft);
            assert_eq!(plan.replacement, tail);
            assert_eq!(plan.selection.head, text.len() + tail.len());
            if !soft {
                let mut result = text.clone() + &tail;
                let exit = plan_enter(&result, plan.selection, &Markdown::parse(&result), false);
                result.replace_range(exit.range, &exit.replacement);
                assert_eq!(result, format!("{text}{nl}{nl}"));
            }
        }
        // 文末软换行不产生多余幽灵 Empty 块；普通回车新段落保留独立的段前距。
        let text = format!("前{nl}一行");
        let hard_plan = plan_enter(&text, Selection::caret(text.len()), &Markdown::parse(&text), false);
        let hard_result = text.clone() + &hard_plan.replacement;
        let hard_tree = BlockTree::build(&hard_result, &Markdown::parse(&hard_result));
        let last = &hard_tree.items[hard_tree.item_for_offset(hard_plan.selection.head)];
        assert_eq!(last.range.start, hard_result.len());
        assert!(last.gap_before > 0.);

        let soft_plan = plan_enter(&text, Selection::caret(text.len()), &Markdown::parse(&text), true);
        let soft_result = text + &soft_plan.replacement;
        let soft_tree = BlockTree::build(&soft_result, &Markdown::parse(&soft_result));
        assert_eq!(soft_tree.items.len(), 1);
        assert_eq!(soft_plan.selection.head, soft_result.len());
    }
}

#[test]
fn yaml_creation_edit_and_removal_preserve_body() {
    // 新建块时保留原有正文；空块可用一次退格删除。
    for nl in ["\n", "\r\n"] {
        let original = format!("---{nl}正文");
        let create = plan_enter(&original, Selection::caret(3), &Markdown::parse(&original), false);
        let mut source = original.clone();
        source.replace_range(create.range, &create.replacement);
        let md = Markdown::parse(&source);
        assert_eq!(&source[md.front_matter_body().unwrap()], nl);
        let remove = plan_erase(&source, create.selection, &md, false).unwrap();
        source.replace_range(remove.range, &remove.replacement);
        assert_eq!(source, "正文");
    }
}

#[test]
fn yaml_values_are_literal_and_keep_indentation() {
    // 注释、Markdown 形状的值和空行不触发正文排版。
    let text = "---\r\n# 注释\r\n  - ==标签== https://example.org\r\n\r\n...\r\n# 正文";
    let md = Markdown::parse(text);
    assert_eq!(md.headings.len(), 1);
    assert!(md.links.is_empty());
    assert!(!md.styles.iter().any(|s| s.style == Style::Highlight));
    let at = text.find("org").unwrap() + 3;
    let plan = plan_enter(text, Selection::caret(at), &md, false);
    assert_eq!(plan.replacement, "\r\n  ");
}

#[test]
fn inline_extended_formats_toggle_clear_and_erase_nested_boundaries() {
    let md_all = MarkdownOptions::all();
    // 高亮、上标、下标格式命令包裹、取消与清除格式。
    let mut s = "H2O".to_owned();
    let p = plan_format(&s, Selection { anchor: 1, head: 2 }, &Markdown::parse_with(&s, md_all), FormatCmd::Subscript);
    s.replace_range(p.range, &p.replacement);
    assert_eq!(s, "H~2~O");
    let p = plan_format(&s, Selection::caret(2), &Markdown::parse_with(&s, md_all), FormatCmd::Subscript);
    s.replace_range(p.range, &p.replacement);
    assert_eq!(s, "H2O");

    let mut hi = "重点".to_owned();
    let p = plan_format(&hi, Selection::caret(0), &Markdown::parse_with(&hi, md_all), FormatCmd::Highlight);
    hi.replace_range(p.range, &p.replacement);
    assert_eq!(hi, "==重点==");
    let p = plan_format(&hi, Selection::caret(2), &Markdown::parse_with(&hi, md_all), FormatCmd::ClearFormat);
    hi.replace_range(p.range, &p.replacement);
    assert_eq!(hi, "重点");

    // 嵌套粗斜体末尾退格按字符流先删闭合标记 `*`。
    let mut bold_em = "***abc***".to_owned();
    let p = plan_erase(&bold_em, Selection::caret(bold_em.len()), &Markdown::parse(&bold_em), false).unwrap();
    bold_em.replace_range(p.range, &p.replacement);
    assert_eq!(bold_em, "***abc**");
}

#[test]
fn unclosed_fences_never_swallow_following_content_or_existing_blocks() {
    // 空文档、正文中间与已有代码块上方的孤立围栏均不产生 CodeBlock 与内联 Code 样式。
    for (text, fence_char) in [("```", '`'), ("```rust", '`'), ("~~~py", '~'), ("···ts", '·')] {
        let md = Markdown::parse(text);
        assert!(md.code_blocks.is_empty(), "不应生成代码块: {text}");
        assert!(!md.styles.iter().any(|s| s.style == Style::Code), "不应触发 Code 样式: {text}");
        assert_eq!(md.pending_fences.len(), 1, "应记录 pending_fence: {text}");
        assert_eq!(md.pending_fences[0].fence_char, fence_char, "fence_char 不符: {text}");
    }

    let middle = "前文\n\n```rust\n后文段落\n";
    let md = Markdown::parse(middle);
    assert!(md.code_blocks.is_empty());
    assert_eq!(md.pending_fences.len(), 1);
    assert_eq!(&middle[md.pending_fences[0].fence.clone()], "```");
    assert_eq!(&middle[md.pending_fences[0].info.clone()], "rust");

    // 在已有代码块上方新敲 ```（editing_line = Some(0)）绝不劫持下文代码块。
    let above = "```\n\n```python\nprint(1)\n```\n";
    let md = Markdown::parse_live(above, MarkdownOptions::default(), Some(0));
    assert_eq!(md.pending_fences.len(), 1);
    assert_eq!(&above[md.pending_fences[0].line.clone()], "```");
    assert_eq!(md.code_blocks.len(), 1);
    assert_eq!(md.code_blocks[0].language.as_deref(), Some("python"));
    assert_eq!(&above[md.code_blocks[0].content.clone()], "print(1)\n");

    // 行内三反引号代码 ```foo``` 不应被误判为待提交围栏。
    let inline = "```foo```";
    let md = Markdown::parse(inline);
    assert!(md.pending_fences.is_empty());
    assert!(md.styles.iter().any(|s| s.style == Style::Code));
}

#[test]
fn editing_line_guard_prevents_premature_setext_and_math_hijack() {
    // 段落下方正在输入 `-` / `--` / `---` / `===` 时不早产为 Setext 标题。
    for underline in ["-", "--", "---", "==="] {
        let text = format!("段落文字\n{underline}");
        let live = Markdown::parse_live(&text, MarkdownOptions::default(), Some(1));
        assert!(live.headings.is_empty(), "编辑期不应变 Setext: {underline}");
        assert!(needs_editing_line_guard(Some("段落文字"), underline));
    }
    // 离开该行后，`--`/`---`/`===` 正常收敛为 Setext 标题，单字符 `-`/`=` 不误触。
    assert_eq!(Markdown::parse("段落文字\n---").headings.len(), 1);
    assert_eq!(Markdown::parse("段落文字\n===").headings.len(), 1);
    assert!(Markdown::parse("段落文字\n-").headings.is_empty());
    assert!(Markdown::parse("段落文字\n=").headings.is_empty());

    // 已有公式块上方正在输入 `$$` 时不劫持下文公式。
    let text = "$$\n\n$$\nx + 1\n$$\n";
    let live = Markdown::parse_live(text, MarkdownOptions::all(), Some(0));
    assert_eq!(live.math.len(), 1);
    assert_eq!(&text[live.math[0].content.clone()], "x + 1\n");
}

#[test]
fn enter_locks_fences_math_yaml_hr_toc_and_splits_heading() {
    let apply = |s: &str, pos: usize| -> (String, usize) {
        let md = Markdown::parse_live(s, MarkdownOptions::default(), Some(0));
        let plan = plan_enter_with(s, Selection::caret(pos), &md, false, EditOptions::default());
        let mut out = s.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection.head)
    };

    // 围栏代码块锁定（含多余空格清理、~~~、中文 ··· 与下文隔行）。
    let (out, caret) = apply("``` rust", 8);
    assert_eq!(out, "```rust\n\n```");
    assert_eq!(caret, "```rust\n".len());

    let (out, caret) = apply("~~~py", 5);
    assert_eq!(out, "~~~py\n\n~~~");
    assert_eq!(caret, "~~~py\n".len());

    let (out, caret) = apply("···rs", "···rs".len());
    assert_eq!(out, "```rs\n\n```");
    assert_eq!(caret, "```rs\n".len());

    let (out, _) = apply("```rust\n下文", 7);
    assert_eq!(out, "```rust\n\n```\n\n下文");

    // 已有闭合代码块正文内回车继承缩进。
    let code = "```rust\n    let x = 1;\n```";
    let md_code = Markdown::parse(code);
    let at = code.find("1;").unwrap() + 2;
    let plan = plan_enter_with(code, Selection::caret(at), &md_code, false, EditOptions::default());
    assert_eq!(plan.replacement, "\n    ");

    // 首行中文 ——— 建 YAML，非首行 ——— / --- 变分割线并下起新段。
    let (out, _) = apply("———", "———".len());
    assert_eq!(out, "---\n\n---");
    let (out, _) = apply("上文\n\n———", "上文\n\n———".len());
    assert_eq!(out, "上文\n\n---\n\n");
    let (out, _) = apply("上文\n\n---", "上文\n\n---".len());
    assert_eq!(out, "上文\n\n---\n\n");

    // [TOC] / 【TOC】 回车锁定。
    let (out, _) = apply("[TOC]", 5);
    assert_eq!(out, "[TOC]\n\n");
    let (out, _) = apply("【TOC】", "【TOC】".len());
    assert_eq!(out, "[TOC]\n\n");

    // 标题行中回车拆分为普通正文段（不延续 `#`）。
    let h = "## 标题前半后半";
    let mid = "## 标题前半".len();
    let (out, _) = apply(h, mid);
    assert_eq!(out, "## 标题前半\n\n后半");
}

#[test]
fn context_aware_auto_pairing_and_cjk_remap() {
    let default_opts = EditOptions::default();
    let apply_in = |s: &str, pos: usize, ch: &str, opts: &EditOptions| -> (String, usize) {
        let plan = plan_text_input_with(s, Selection::caret(pos), ch, opts.clone(), false);
        let mut out = s.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection.head)
    };

    // don' 不误补右单引号；单词前 `(` 不误补 `)`。
    let (out, _) = apply_in("don", 3, "'", &default_opts);
    assert_eq!(out, "don'");
    let (out, _) = apply_in("word", 0, "(", &default_opts);
    assert_eq!(out, "(word");
    // 空白/标点前 `(` 正常配对，紧接 `)` 跳过。
    let (out, caret) = apply_in("hello ", 6, "(", &default_opts);
    assert_eq!(out, "hello ()");
    assert_eq!(caret, 7);
    let (out, caret) = apply_in("()", 1, ")", &default_opts);
    assert_eq!(out, "()");
    assert_eq!(caret, 2);

    // 默认关闭 Markdown 自动配对：输入 `*` 或 `` ` `` 仅插入单字符。
    let (out, _) = apply_in("", 0, "`", &default_opts);
    assert_eq!(out, "`");

    // 开启 Markdown 自动配对：第 3 个反引号绝不补第 4 个；`*|*` 输入 `*` 升级为 `**|**`。
    let md_opts = EditOptions {
        auto_pair_markdown: true,
        inline_math: true,
        ..default_opts.clone()
    };
    let (s1, c1) = apply_in("", 0, "`", &md_opts);
    assert_eq!((s1.as_str(), c1), ("``", 1));
    let (s2, c2) = apply_in(&s1, c1, "`", &md_opts);
    assert_eq!((s2.as_str(), c2), ("``", 2));
    let (s3, c3) = apply_in(&s2, c2, "`", &md_opts);
    assert_eq!((s3.as_str(), c3), ("```", 3));

    let (b1, bc1) = apply_in("", 0, "*", &md_opts);
    assert_eq!((b1.as_str(), bc1), ("**", 1));
    let (b2, bc2) = apply_in(&b1, bc1, "*", &md_opts);
    assert_eq!((b2.as_str(), bc2), ("****", 2));

    // 开启 Markdown 自动配对时，手打闭合 `**` 必须右跳过而非升级为 `****`；
    // 紧接已闭合的 `**a**` 再输 `**` 仍应正常升级。
    for (prefix, want_mid, want_end) in [("", "**ab**", "**ab**"), ("这是", "这是**重点**", "这是**重点**")] {
        let mut s = String::new();
        let mut c = 0usize;
        for ch in prefix.chars() {
            let mut buf = [0u8; 4];
            (s, c) = apply_in(&s, c, ch.encode_utf8(&mut buf), &md_opts);
        }
        (s, c) = apply_in(&s, c, "*", &md_opts);
        (s, c) = apply_in(&s, c, "*", &md_opts);
        let body = if prefix.is_empty() { "ab" } else { "重点" };
        for ch in body.chars() {
            let mut buf = [0u8; 4];
            (s, c) = apply_in(&s, c, ch.encode_utf8(&mut buf), &md_opts);
        }
        (s, c) = apply_in(&s, c, "*", &md_opts);
        assert_eq!(s, want_mid, "prefix={prefix:?} first closing *");
        (s, c) = apply_in(&s, c, "*", &md_opts);
        assert_eq!((s.as_str(), c), (want_end, want_end.len()), "prefix={prefix:?} second closing *");
        (s, _) = apply_in(&s, c, "c", &md_opts);
        assert_eq!(s, format!("{want_end}c"));
    }
    let (after_closed, ac_c) = apply_in("**a**这是**", "**a**这是*".len(), "*", &md_opts);
    assert_eq!((after_closed.as_str(), ac_c), ("**a**这是****", "**a**这是**".len()));

    // 中文标点空格规范化与成对退格。
    let (out, _) = apply_in("》", "》".len(), " ", &default_opts);
    assert_eq!(out, "> ");
    let (out, _) = apply_in("- 【】", "- 【】".len(), " ", &default_opts);
    assert_eq!(out, "- [ ] ");
    let (out, _) = apply_in("- 【x】", "- 【x】".len(), " ", &default_opts);
    assert_eq!(out, "- [x] ");

    for pair in ["《》", "“”", "‘’", "$$"] {
        let mid = pair.chars().next().unwrap().len_utf8();
        let plan = plan_backspace(pair, Selection::caret(mid), &Markdown::parse(pair)).unwrap();
        let mut out = pair.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        assert_eq!(out, "", "成对退格应整体删除: {pair}");
    }
}

#[test]
fn backspace_at_list_continuation_merges_into_previous_line_in_one_step() {
    let mut text = "- 父项\n  - 子项\n    续行".to_owned();
    let at = text.find("续行").unwrap();
    let md = Markdown::parse(&text);
    let plan = plan_backspace(&text, Selection::caret(at), &md).unwrap();
    text.replace_range(plan.range, &plan.replacement);
    assert_eq!(text, "- 父项\n  - 子项续行");
    assert_eq!(plan.selection.head, text.find("续行").unwrap());

    let mut quoted = "> > - 项\n> >   续行".to_owned();
    let q_at = quoted.find("续行").unwrap();
    let q_md = Markdown::parse(&quoted);
    let q_plan = plan_backspace(&quoted, Selection::caret(q_at), &q_md).unwrap();
    quoted.replace_range(q_plan.range, &q_plan.replacement);
    assert_eq!(quoted, "> > - 项续行");
    assert_eq!(q_plan.selection.head, quoted.find("续行").unwrap());
}

#[test]
fn pairing_and_erase_respect_bracket_and_markdown_switches() {
    // 关闭括号配对时，Markdown 配对开关即使为 true 也自动失效。
    let no_brackets = EditOptions {
        auto_pair_brackets: false,
        auto_pair_markdown: true,
        inline_math: true,
        ..EditOptions::default()
    };
    assert!(!no_brackets.effective_auto_pair_markdown());
    let plan_paren = plan_text_input_with("", Selection::caret(0), "(", no_brackets.clone(), false);
    assert_eq!(plan_paren.replacement, "(");
    let plan_star = plan_text_input_with("", Selection::caret(0), "*", no_brackets.clone(), false);
    assert_eq!(plan_star.replacement, "*");

    // 退格成对消除受开关控制。
    let md_pair = "**";
    let erased_off = plan_erase_with(
        md_pair,
        Selection::caret(1),
        &Markdown::parse(md_pair),
        false,
        no_brackets.clone(),
    )
    .unwrap();
    assert_eq!(erased_off.range, 0..1);
    let paren_pair = "()";
    let paren_off = plan_erase_with(
        paren_pair,
        Selection::caret(1),
        &Markdown::parse(paren_pair),
        false,
        no_brackets.clone(),
    )
    .unwrap();
    assert_eq!(paren_off.range, 0..1);

    // 仅开启括号配对：括号成对消，Markdown 符号单删。
    let brackets_only = EditOptions {
        auto_pair_brackets: true,
        auto_pair_markdown: false,
        inline_math: true,
        ..EditOptions::default()
    };
    assert_eq!(
        plan_erase_with(
            paren_pair,
            Selection::caret(1),
            &Markdown::parse(paren_pair),
            false,
            brackets_only.clone()
        )
        .unwrap()
        .range,
        0..2
    );
    assert_eq!(
        plan_erase_with(
            md_pair,
            Selection::caret(1),
            &Markdown::parse(md_pair),
            false,
            brackets_only
        )
        .unwrap()
        .range,
        0..1
    );

    // 同时开启括号与 Markdown：两者均成对消；行内公式关闭时 `$` 单删。
    let all_no_math = EditOptions {
        auto_pair_brackets: true,
        auto_pair_markdown: true,
        inline_math: false,
        ..EditOptions::default()
    };
    assert_eq!(
        plan_erase_with(
            md_pair,
            Selection::caret(1),
            &Markdown::parse(md_pair),
            false,
            all_no_math.clone()
        )
        .unwrap()
        .range,
        0..2
    );
    assert_eq!(
        plan_erase_with("$$", Selection::caret(1), &Markdown::parse("$$"), false, all_no_math)
            .unwrap()
            .range,
        0..1
    );
}

#[test]
fn line_ending_and_pretty_indent_apply_to_new_docs_and_preserve_existing() {
    let crlf_pretty = EditOptions {
        indent: IndentOptions {
            size: IndentSize::Spaces4,
            pretty: true,
        },
        default_line_ending: LineEnding::Crlf,
        ..EditOptions::default()
    };
    assert_eq!(effective_newline("", LineEnding::Crlf), "\r\n");
    assert_eq!(effective_newline("单行无换行", LineEnding::Crlf), "\r\n");
    assert_eq!(effective_newline("第一行\n第二行", LineEnding::Crlf), "\n");
    assert_eq!(effective_newline("第一行\r\n第二行", LineEnding::Lf), "\r\n");

    let enter_empty = plan_enter_with(
        "首行",
        Selection::caret("首行".len()),
        &Markdown::parse("首行"),
        false,
        crlf_pretty.clone(),
    );
    assert_eq!(enter_empty.replacement, "\r\n\r\n");

    // 软折行行尾回车按 Typora breakOn 语义仅插入 1 个换行拆分两段，保持文档原 LF 换行符。
    let enter_existing_lf = plan_enter_with(
        "首行\n次行",
        Selection::caret("首行".len()),
        &Markdown::parse("首行\n次行"),
        false,
        crlf_pretty.clone(),
    );
    assert_eq!(enter_existing_lf.replacement, "\n");

    let quote_plan = plan_format_with(
        "引用正文",
        Selection::caret(0),
        &Markdown::parse("引用正文"),
        FormatCmd::Quote,
        crlf_pretty.clone(),
    );
    assert_eq!(quote_plan.replacement, ">   引用正文");

    let ul_plan = plan_format_with(
        "条目",
        Selection::caret(0),
        &Markdown::parse("条目"),
        FormatCmd::UnorderedList,
        crlf_pretty.clone(),
    );
    assert_eq!(ul_plan.replacement, "-   条目");

    let ol_plan = plan_format_with(
        "第一项\n第二项",
        Selection {
            anchor: 0,
            head: "第一项\n第二项".len(),
        },
        &Markdown::parse("第一项\n第二项"),
        FormatCmd::OrderedList,
        crlf_pretty.clone(),
    );
    assert_eq!(ol_plan.replacement, "1.  第一项\n2.  第二项");

    let task_plan = plan_format_with(
        "待办",
        Selection::caret(0),
        &Markdown::parse("待办"),
        FormatCmd::TaskList,
        crlf_pretty.clone(),
    );
    assert_eq!(task_plan.replacement, "-   [ ] 待办");

    let unquote_plan = plan_format_with(
        ">   引用正文",
        Selection::caret(4),
        &Markdown::parse(">   引用正文"),
        FormatCmd::Quote,
        crlf_pretty,
    );
    assert_eq!(unquote_plan.replacement, "引用正文");
}

#[test]
fn markdown_syntax_prefs_auto_link_alert_and_default_code_lang() {
    use pumice_core::{HeadingStyle, OrderedListStyle, Style, UnorderedListStyle};

    // 1. 4 种标题样式生成与 ATX 后缀剥离
    for (style, cmd, expected) in [
        (HeadingStyle::Atx, FormatCmd::Heading(1), "# 标题"),
        (HeadingStyle::AtxWithSuffix, FormatCmd::Heading(2), "## 标题 ##"),
        (HeadingStyle::Setext, FormatCmd::Heading(1), "标题\n==="),
        (HeadingStyle::Setext, FormatCmd::Heading(2), "标题\n---"),
        (HeadingStyle::Setext, FormatCmd::Heading(3), "### 标题"),
        (HeadingStyle::VariableWidthSetext, FormatCmd::Heading(1), "标题\n===="),
        (HeadingStyle::VariableWidthSetext, FormatCmd::Heading(2), "Hi\n---"),
    ] {
        let opts = EditOptions {
            heading_style: style,
            ..EditOptions::default()
        };
        let plan = plan_format_with("标题", Selection::caret(0), &Markdown::parse("标题"), cmd, opts.clone());
        let src = if expected.starts_with("Hi") { "Hi" } else { "标题" };
        let plan = if src == "Hi" {
            plan_format_with(src, Selection::caret(0), &Markdown::parse(src), cmd, opts)
        } else {
            plan
        };
        assert_eq!(plan.replacement, expected);
    }
    // 剥离 ATX 尾部 `#`
    let stripped = plan_format_with(
        "## 标题 ##",
        Selection::caret(3),
        &Markdown::parse("## 标题 ##"),
        FormatCmd::Paragraph,
        EditOptions::default(),
    );
    assert_eq!(stripped.replacement, "标题");

    // 2. 无序列表符号与有序列表固定 `1.`
    let star_ul = plan_format_with(
        "条目",
        Selection::caret(0),
        &Markdown::parse("条目"),
        FormatCmd::UnorderedList,
        EditOptions {
            ul_style: UnorderedListStyle::Asterisk,
            ..EditOptions::default()
        },
    );
    assert_eq!(star_ul.replacement, "* 条目");

    let fixed_ol_opts = EditOptions {
        ol_style: OrderedListStyle::FixedOne,
        ..EditOptions::default()
    };
    let ol_src = "甲\n乙\n丙";
    let ol_plan = plan_format_with(
        ol_src,
        Selection { anchor: 0, head: ol_src.len() },
        &Markdown::parse(ol_src),
        FormatCmd::OrderedList,
        fixed_ol_opts.clone(),
    );
    assert_eq!(ol_plan.replacement, "1. 甲\n1. 乙\n1. 丙");
    let ol_enter = plan_enter_with(
        "1. 甲",
        Selection::caret("1. 甲".len()),
        &Markdown::parse("1. 甲"),
        false,
        fixed_ol_opts,
    );
    assert_eq!(ol_enter.replacement, "\n1. ");

    // 3. CJK 标点侧翼加粗兼容
    let cjk_emph = "测试**加粗！**后续";
    assert!(
        Markdown::parse_with(cjk_emph, MarkdownOptions::default())
            .styles
            .iter()
            .any(|s| s.style == Style::Strong)
    );

    // 4. 自动链接（含 mailto:）与警报框开关
    let link_src = "访问 https://example.com 或 mailto:hi@typora.io";
    let md_links = Markdown::parse_with(link_src, MarkdownOptions::default());
    assert_eq!(md_links.links.len(), 2);
    assert_eq!(md_links.links[1].target, "mailto:hi@typora.io");
    let md_no_links = Markdown::parse_with(
        link_src,
        MarkdownOptions {
            auto_link: false,
            ..MarkdownOptions::default()
        },
    );
    assert!(md_no_links.links.is_empty());

    let alert_src = "> [!NOTE]\n> 提示";
    assert_eq!(Markdown::parse_with(alert_src, MarkdownOptions::default()).alerts.len(), 1);
    assert!(
        Markdown::parse_with(
            alert_src,
            MarkdownOptions {
                alert: false,
                ..MarkdownOptions::default()
            }
        )
        .alerts
        .is_empty()
    );

    // 5. 代码块默认语言：Markdown 围栏触发与菜单触发独立生效
    let md_lang_plan = plan_enter_with(
        "```",
        Selection::caret(3),
        &Markdown::parse("```"),
        false,
        EditOptions {
            default_code_lang_markdown: Some("rust".into()),
            ..EditOptions::default()
        },
    );
    assert_eq!(md_lang_plan.replacement, "```rust\n\n```");
    let menu_lang_plan = plan_format_with(
        "",
        Selection::caret(0),
        &Markdown::parse(""),
        FormatCmd::CodeFence,
        EditOptions {
            default_code_lang_menubar: Some("python".into()),
            ..EditOptions::default()
        },
    );
    assert_eq!(menu_lang_plan.replacement, "```python\n\n```");
}

#[test]
fn code_block_blank_lines_and_top_level_indent_and_erase_boundaries() {
    // 1. 顶层围栏带 1–3 空格时：解析不再生成正文隐藏标记；嵌套在列表/引用内的围栏仍隐藏容器前缀。
    let top_spaced = "  ```java\n  qwe\n  ```";
    let md_top = Markdown::parse(top_spaced);
    assert_eq!(md_top.code_blocks.len(), 1);
    let body_marks_top: Vec<_> = md_top
        .markers_in(md_top.code_blocks[0].content.clone())
        .collect();
    assert!(
        body_marks_top.is_empty(),
        "顶层代码块不应隐藏正文前导空格: {body_marks_top:?}"
    );

    let list_nested = "- item\n\n  ```java\n  qwe\n  ```";
    let md_nested = Markdown::parse(list_nested);
    assert_eq!(md_nested.code_blocks.len(), 1);
    let body_marks_nested: Vec<_> = md_nested
        .markers_in(md_nested.code_blocks[0].content.clone())
        .collect();
    assert_eq!(body_marks_nested.len(), 1);
    assert_eq!(&list_nested[body_marks_nested[0].token.clone()], "  ");

    // 2. 顶层误带前导空格的围栏回车锁定归一化到列 0。
    let spaced_pending = "  ```java";
    let md_pending = Markdown::parse_live(spaced_pending, MarkdownOptions::default(), Some(0));
    let lock_plan = plan_enter_with(
        spaced_pending,
        Selection::caret(spaced_pending.len()),
        &md_pending,
        false,
        EditOptions::default(),
    );
    let mut locked = spaced_pending.to_owned();
    locked.replace_range(lock_plan.range, &lock_plan.replacement);
    assert_eq!(locked, "```java\n\n```");
    assert_eq!(lock_plan.selection.head, "```java\n".len());

    // 3. 空代码块（` ```\n``` ` 与 ` ```\n\n``` `）内回车只插单换行，连续空行回车不吞行。
    let compact_empty = "```java\n```";
    let md_compact = Markdown::parse(compact_empty);
    let p_compact = plan_enter(
        compact_empty,
        Selection::caret("```java\n".len()),
        &md_compact,
        false,
    );
    let mut after_compact = compact_empty.to_owned();
    after_compact.replace_range(p_compact.range, &p_compact.replacement);
    assert_eq!(after_compact, "```java\n\n```");

    let one_blank = "```java\n\n```";
    let md_one_blank = Markdown::parse(one_blank);
    let p_two_blank = plan_enter(
        one_blank,
        Selection::caret("```java\n".len()),
        &md_one_blank,
        false,
    );
    let mut two_blank = one_blank.to_owned();
    two_blank.replace_range(p_two_blank.range, &p_two_blank.replacement);
    assert_eq!(two_blank, "```java\n\n\n```");

    // 4. 代码块内空行后按 Backspace 只删 1 个换行符（禁用 `\n\n` 双删）。
    let with_blank = "```java\nqwe\n\nbar\n```";
    let md_blank = Markdown::parse(with_blank);
    let bar_at = with_blank.find("bar").unwrap();
    let bs_blank = plan_backspace(with_blank, Selection::caret(bar_at), &md_blank).unwrap();
    let mut after_bs_blank = with_blank.to_owned();
    after_bs_blank.replace_range(bs_blank.range, &bs_blank.replacement);
    assert_eq!(after_bs_blank, "```java\nqwe\nbar\n```");

    // 5. 代码块内禁用 Markdown 成对删除（`**`/`$`）及列表前缀整段删除，仅保留括号成对删除。
    let pair_code = "```js\n**x**\n$$y\n()z\n- item\n```";
    let md_pair = Markdown::parse(pair_code);
    let star_mid = pair_code.find("**x").unwrap() + 1;
    let bs_star = plan_backspace(pair_code, Selection::caret(star_mid), &md_pair).unwrap();
    assert_eq!(bs_star.range, star_mid - 1..star_mid);

    let dollar_mid = pair_code.find("$$").unwrap() + 1;
    let bs_dollar = plan_backspace(pair_code, Selection::caret(dollar_mid), &md_pair).unwrap();
    assert_eq!(bs_dollar.range, dollar_mid - 1..dollar_mid);

    let paren_mid = pair_code.find("()").unwrap() + 1;
    let bs_paren = plan_backspace(pair_code, Selection::caret(paren_mid), &md_pair).unwrap();
    assert_eq!(bs_paren.range, paren_mid - 1..paren_mid + 1);

    let list_like_at = pair_code.find("item").unwrap();
    let bs_list_like = plan_backspace(pair_code, Selection::caret(list_like_at), &md_pair).unwrap();
    assert_eq!(bs_list_like.range, list_like_at - 1..list_like_at);

    // 6. 边界删块规则：仅单行空块允许退格/Delete 删块；多行空块首/末行保护围栏。
    for empty_block in ["```java\n```", "```java\n\n```", "```java\r\n\r\n```"] {
        let md_e = Markdown::parse(empty_block);
        let at = md_e.code_blocks[0].content.start;
        let bs = plan_backspace(empty_block, Selection::caret(at), &md_e).unwrap();
        assert_eq!(bs.range, 0..empty_block.len(), "单行空块退格应删整块: {empty_block:?}");
        let del = plan_delete(empty_block, Selection::caret(at), &md_e).unwrap();
        assert_eq!(del.range, 0..empty_block.len(), "单行空块 Delete 应删整块: {empty_block:?}");
    }

    let multi_empty = "```java\n\n\n```";
    let md_multi = Markdown::parse(multi_empty);
    let first_line_at = md_multi.code_blocks[0].content.start;
    let last_line_at = md_multi.code_blocks[0].editable_content_end(multi_empty);
    // 多行空块首行退格：原地保护开围栏。
    let bs_multi = plan_backspace(multi_empty, Selection::caret(first_line_at), &md_multi).unwrap();
    assert!(bs_multi.range.is_empty());
    // 多行空块末行 Delete：原地保护闭围栏。
    let del_multi = plan_delete(multi_empty, Selection::caret(last_line_at), &md_multi).unwrap();
    assert!(del_multi.range.is_empty());
    // 多行空块第 2 行退格：仅删 1 个换行，收敛为单行空块。
    let bs_second = plan_backspace(multi_empty, Selection::caret(last_line_at), &md_multi).unwrap();
    let mut shrunk = multi_empty.to_owned();
    shrunk.replace_range(bs_second.range, &bs_second.replacement);
    assert_eq!(shrunk, "```java\n\n```");
}

#[test]
fn one_to_one_paragraph_enter_and_backspace_and_word_erase() {
    let apply_enter = |s: &str, pos: usize, soft: bool| -> (String, usize) {
        let md = Markdown::parse(s);
        let plan = plan_enter_with(s, Selection::caret(pos), &md, soft, EditOptions::default());
        let mut out = s.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection.head)
    };
    let apply_bs = |s: &str, pos: usize| -> (String, usize) {
        let md = Markdown::parse(s);
        let plan = plan_erase_with(s, Selection::caret(pos), &md, false, EditOptions::default()).unwrap();
        let mut out = s.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection.head)
    };

    // 1. 段尾单 `\n` 回车规整为 1 个空段，不遗留多余尾随换行
    let (out, caret) = apply_enter("A\n", 1, false);
    assert_eq!(out, "A\n\n");
    assert_eq!(caret, 3);

    // 2. 在空段上再按 Enter 按线性 k-1 单换行步进精确新增 1 个独立可见空段
    let (out2, caret2) = apply_enter(&out, caret, false);
    assert_eq!(out2, "A\n\n\n");
    assert_eq!(caret2, 4);

    // 3. 在多个连续空段退格精确减 1 个空段（每次减 `\n`）
    let (bs1, c1) = apply_bs(&out2, caret2);
    assert_eq!(bs1, "A\n\n");
    assert_eq!(c1, 3);
    // 文末唯一空段退格直接回到 A 行尾
    let (bs2, c2) = apply_bs(&bs1, c1);
    assert_eq!(bs2, "A");
    assert_eq!(c2, 1);

    // 4. 两段间插入空段与单次退格收拢（单换行对称往返）
    let (mid, cm) = apply_enter("A\n\nB", 1, false);
    assert_eq!(mid, "A\n\n\nB");
    assert_eq!(cm, 3);
    let (back, cb) = apply_bs(&mid, cm);
    assert_eq!(back, "A\n\nB");
    assert_eq!(cb, 1);

    // 5. 软折行段尾回车拆分为独立两段
    let (split, cs) = apply_enter("A\nB", 1, false);
    assert_eq!(split, "A\n\nB");
    assert_eq!(cs, 3);

    // 6. 已勾选任务行首回车：上方生成未勾选空任务，下方保留勾选状态与正文
    let task = "- [x] 完成";
    let (t_out, t_caret) = apply_enter(task, 6, false);
    assert_eq!(t_out, "- [ ] \n- [x] 完成");
    assert_eq!(t_caret, "- [ ] \n- [x] ".len());

    // 7. Setext 标题首行退格：剥离下划线转为普通段落
    let setext = "标题\n===";
    let (plain, _) = apply_bs(setext, 0);
    assert_eq!(plain, "标题");

    // 8. 按词删除不吞噬隐藏块级前缀 `# `
    let heading = "## hello world";
    let md_h = Markdown::parse(heading);
    let p_w = plan_erase_word_with(heading, Selection::caret(heading.len()), &md_h, false, EditOptions::default()).unwrap();
    let mut h_out = heading.to_owned();
    h_out.replace_range(p_w.range, &p_w.replacement);
    assert_eq!(h_out, "## hello ");
    let p_w2 = plan_erase_word_with(&h_out, Selection::caret(h_out.len()), &Markdown::parse(&h_out), false, EditOptions::default()).unwrap();
    h_out.replace_range(p_w2.range, &p_w2.replacement);
    assert_eq!(h_out, "## ");
    // 已处于正文起点 `## |` 再按 Ctrl+Backspace 回退剥离标题标记
    let p_w3 = plan_erase_word_with(&h_out, Selection::caret(h_out.len()), &Markdown::parse(&h_out), false, EditOptions::default()).unwrap();
    h_out.replace_range(p_w3.range, &p_w3.replacement);
    assert_eq!(h_out, "");
}

#[test]
fn typora_double_newline_empty_paragraphs_typing_enter_backspace_delete_and_ctrl_enter() {
    let apply_enter = |s: &str, pos: usize| -> (String, usize) {
        let md = Markdown::parse(s);
        let plan = plan_enter_with(s, Selection::caret(pos), &md, false, EditOptions::default());
        let mut out = s.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection.head)
    };
    let apply_bs = |s: &str, pos: usize| -> (String, usize) {
        let md = Markdown::parse(s);
        let plan = plan_erase_with(s, Selection::caret(pos), &md, false, EditOptions::default()).unwrap();
        let mut out = s.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection.head)
    };
    let apply_del = |s: &str, pos: usize| -> (String, usize) {
        let md = Markdown::parse(s);
        let plan = plan_erase_with(s, Selection::caret(pos), &md, true, EditOptions::default()).unwrap();
        let mut out = s.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection.head)
    };

    // 1. 段间连续按 3 次 Enter 创建 3 个空段，在中间第 2 个空段直接输入字符：向下截取 1 个空行作分隔符，前后各保留 1/0 个空段
    let (s1, c1) = apply_enter("A\n\nB", 1);
    assert_eq!(s1, "A\n\n\nB");
    let (s2, c2) = apply_enter(&s1, c1);
    assert_eq!(s2, "A\n\n\n\nB");
    let (s3, _c3) = apply_enter(&s2, c2);
    assert_eq!(s3, "A\n\n\n\n\nB");
    // 3 个可见空段分别位于字节 3、4、5；在字节 4（空段 2）输入 "中" -> 向下截取字节 5 空行作分隔，上方保留空段 1
    let mut typed = s3.clone();
    typed.insert_str(4, "中");
    assert_eq!(typed, "A\n\n\n中\n\nB");
    let tree_typed = pumice_core::BlockTree::build(&typed, &Markdown::parse(&typed));
    let kinds: Vec<_> = tree_typed.items.iter().map(|b| b.kind).collect();
    assert_eq!(
        kinds,
        vec![
            pumice_core::TopBlockKind::Paragraph,
            pumice_core::TopBlockKind::Empty,
            pumice_core::TopBlockKind::Paragraph,
            pumice_core::TopBlockKind::Paragraph,
        ]
    );

    // 2. 空段上对称 Delete：每次精确消除 1 个空段
    let (d1, cd1) = apply_del(&s2, 3);
    assert_eq!(d1, "A\n\n\nB");
    assert_eq!(cd1, 3);
    let (d2, cd2) = apply_del(&d1, cd1);
    assert_eq!(d2, "A\n\nB");
    assert_eq!(cd2, 3);

    // 3. 文档头部空段 Delete 与 Ctrl+Enter（InsertParagraphBefore / After）
    let (lead_del, lead_c) = apply_del("\n\n\nB", 0);
    assert_eq!(lead_del, "\n\nB");
    assert_eq!(lead_c, 0);
    let md_ab = Markdown::parse("A\n\nB");
    let after_p = plan_format_with(
        "A\n\nB",
        Selection::caret(1),
        &md_ab,
        FormatCmd::InsertParagraphAfter,
        EditOptions::default(),
    );
    let mut out_after = String::from("A\n\nB");
    out_after.replace_range(after_p.range, &after_p.replacement);
    assert_eq!(out_after, "A\n\n\nB");
    assert_eq!(after_p.selection.head, 3);

    // 4. 非空段行尾 Delete 跨空段/普通段/ATX 标题/列表/引用/分割线/原子块
    let (del_gap, _) = apply_del("A\n\n\nB", 1);
    assert_eq!(del_gap, "A\n\nB");
    let (del_para, _) = apply_del("A\n\nB", 1);
    assert_eq!(del_para, "AB");
    let (del_h, _) = apply_del("A\n\n## Title", 1);
    assert_eq!(del_h, "ATitle");
    let (del_li, _) = apply_del("A\n\n- item", 1);
    assert_eq!(del_li, "Aitem");
    let (del_q, _) = apply_del("A\n\n> quote", 1);
    assert_eq!(del_q, "Aquote");
    let (del_hr, _) = apply_del("A\n\n---\n\nB", 1);
    assert_eq!(del_hr, "A\n\nB");
    // 不可合并原子块（代码块 / 表格 / 公式块）受保护不被破坏
    let code_after = "A\n\n```rs\nlet x = 1;\n```";
    let (del_code, _) = apply_del(code_after, 1);
    assert_eq!(del_code, code_after);

    // 5. 代码块 / 表格 / 块级公式 / Setext 标题下方段落按 Backspace 的边界保护
    let code_empty = "```rs\nlet x = 1;\n```\n\n";
    let (ce_out, ce_caret) = apply_bs(code_empty, code_empty.len());
    assert_eq!(ce_out, "```rs\nlet x = 1;\n```");
    assert_eq!(ce_caret, "```rs\nlet x = 1;".len());

    let code_nonempty = "```rs\nlet x = 1;\n```\n\nhello";
    let (cn_out, cn_caret) = apply_bs(code_nonempty, code_nonempty.find("hello").unwrap());
    assert_eq!(cn_out, code_nonempty, "非空段退格不得破坏闭围栏");
    assert_eq!(cn_caret, "```rs\nlet x = 1;".len());

    let setext_below = "Title\n===\n\nhello";
    let (sb_out, sb_caret) = apply_bs(setext_below, setext_below.find("hello").unwrap());
    assert_eq!(sb_out, "Titlehello\n===");
    assert_eq!(sb_caret, "Title".len());
}

#[test]
fn list_head_backspace_cascade_for_empty_task_nested_and_non_first_items() {
    let apply_bs = |s: &str, pos: usize| -> (String, usize) {
        let md = Markdown::parse(s);
        let plan = plan_erase_with(s, Selection::caret(pos), &md, false, EditOptions::default()).unwrap();
        let mut out = s.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection.head)
    };

    // 1. 空任务项（含带空格与无尾随空格）第 1 次退格跳过 `- ` 无序中间态，直接转前驱项可见空子段
    let (t1, c1) = apply_bs("- a\n- [ ] ", "- a\n- [ ] ".len());
    assert_eq!(t1, "- a\n\n  ");
    assert_eq!(c1, t1.len());
    let (t_bare, _) = apply_bs("- a\n- [ ]", "- a\n- [ ]".len());
    assert_eq!(t_bare, "- a\n\n  ");

    // 1b. 顶层非空/空任务项、嵌套首项任务项与引用内任务项均跳过 `- ` 无序中间态
    let (top_t, top_c) = apply_bs("- [ ] 任务", "- [ ] ".len());
    assert_eq!(top_t, "任务");
    assert_eq!(top_c, 0);
    let (top_empty, top_ec) = apply_bs("- [ ] ", "- [ ] ".len());
    assert_eq!(top_empty, "");
    assert_eq!(top_ec, 0);
    let (nested_t, nested_c) = apply_bs("- p\n  - [ ] c", "- p\n  - [ ] ".len());
    assert_eq!(nested_t, "- p\n\n  c");
    assert_eq!(nested_c, "- p\n\n  ".len());
    let (quoted_t, quoted_c) = apply_bs("> - [ ] a", "> - [ ] ".len());
    assert_eq!(quoted_t, "> a");
    assert_eq!(quoted_c, 2);

    // 2. 空子段第 2 次退格一步回到上一项行尾
    let (t2, c2) = apply_bs(&t1, c1);
    assert_eq!(t2, "- a");
    assert_eq!(c2, 3);

    // 3. 空非首有序项两步退格并顺延重排后续兄弟
    let ol_empty = "1. A\n2. \n3. C";
    let (ol_out1, ol_c1) = apply_bs(ol_empty, "1. A\n2. ".len());
    assert_eq!(ol_out1, "1. A\n\n   \n\n2. C");
    assert_eq!(ol_c1, "1. A\n\n   ".len());
    let (ol_out2, ol_c2) = apply_bs(&ol_out1, ol_c1);
    assert_eq!(ol_out2, "1. A\n2. C");
    assert_eq!(ol_c2, 4);

    // 4. 空嵌套首项两步退格：先解包为父项可见空子段，再合并回父项行尾
    let nested_empty = "- a\n  - ";
    let (ne_out, ne_c) = apply_bs(nested_empty, nested_empty.len());
    assert_eq!(ne_out, "- a\n\n  ");
    assert_eq!(ne_c, ne_out.len());
    let (ne_out2, ne_c2) = apply_bs(&ne_out, ne_c);
    assert_eq!(ne_out2, "- a");
    assert_eq!(ne_c2, 3);

    // 5. 空任务项无尾随空格按 Enter 严格按 Typora upStream 先变为父项可见空子段
    let md_bare = Markdown::parse("- a\n  - [ ]");
    let ent = plan_enter_with(
        "- a\n  - [ ]",
        Selection::caret("- a\n  - [ ]".len()),
        &md_bare,
        false,
        EditOptions::default(),
    );
    let mut ent_out = String::from("- a\n  - [ ]");
    ent_out.replace_range(ent.range, &ent.replacement);
    assert_eq!(ent_out, "- a\n\n  ");
}

#[test]
fn list_shift_enter_stays_inside_item_with_visible_active_blank_and_clean_backspace() {
    use std::collections::BTreeSet;

    // 1. 有序列表内按 Shift+Enter 产生对齐内容列的续行，键入正文后仍归属同一列表项且不打断后续编号。
    let mut text = String::from("1. 第一项\n2. 第二项");
    let mut sel = Selection::caret("1. 第一项".len());
    let md = Markdown::parse(&text);
    let plan = plan_enter_with(&text, sel, &md, true, EditOptions::default());
    text.replace_range(plan.range, &plan.replacement);
    sel = plan.selection;
    assert_eq!(text, "1. 第一项\n   \n2. 第二项");
    assert_eq!(sel, Selection::caret("1. 第一项\n   ".len()));

    // 键入正文前，通过 active_blank_line 保证该续行可显示且零段距，输入文字后自然融入当前项。
    let doc = pumice_core::Document::new(&text);
    let sb_line = doc.line_at(sel.head);
    assert_eq!(sb_line, 1);
    let md_mid = Markdown::parse(&text);
    let tree_mid = BlockTree::build_with_active_blank(
        &text,
        &md_mid,
        &BlockMetrics::default(),
        &BTreeSet::new(),
        Some(sb_line),
    );
    assert!(!tree_mid.items.is_empty());

    // 键入首字后，续行归入第一项内部（item_depth == 1），第二项保持 2.。
    text.insert_str(sel.head, "续行内容");
    sel = Selection::caret(sel.head + "续行内容".len());
    let md_typed = Markdown::parse(&text);
    let doc_typed = pumice_core::Document::new(&text);
    let ls = doc_typed.line_start(1);
    let le = doc_typed.line_end(1);
    assert_eq!(md_typed.item_depth_on_line(ls, &doc_typed.slice(ls..le)), 1);

    // 2. 在列表续行上再次按 Shift+Enter，仍保留前导续行缩进，不会退回列 0。
    let plan2 = plan_enter_with(&text, sel, &md_typed, true, EditOptions::default());
    text.replace_range(plan2.range, &plan2.replacement);
    assert_eq!(text, "1. 第一项\n   续行内容\n   \n2. 第二项");

    // 3. 文末无序列表项按 Shift+Enter 后，BlockTree(Some(sb_line)) 发出零段距 Empty 块，光标可见；
    // 紧接着按 Backspace 一步撤回 `\n  ` 回到上一行末尾。
    let mut ul = String::from("- 项目一");
    let ul_md = Markdown::parse(&ul);
    let ul_plan = plan_enter_with(
        &ul,
        Selection::caret(ul.len()),
        &ul_md,
        true,
        EditOptions::default(),
    );
    ul.replace_range(ul_plan.range, &ul_plan.replacement);
    assert_eq!(ul, "- 项目一\n  ");
    let ul_sel = ul_plan.selection;
    assert_eq!(ul_sel, Selection::caret(ul.len()));

    let ul_md2 = Markdown::parse(&ul);
    let ul_tree = BlockTree::build_with_active_blank(
        &ul,
        &ul_md2,
        &BlockMetrics::default(),
        &BTreeSet::new(),
        Some(1),
    );
    assert!(
        ul_tree
            .items
            .iter()
            .any(|b| b.kind == TopBlockKind::Empty && b.first_line == 1 && b.gap_before == 0.0),
        "文末 Shift+Enter 活跃软换行必须生成零段距可见 Empty 块: {ul_tree:#?}"
    );

    let bs = plan_erase_with(&ul, ul_sel, &ul_md2, false, EditOptions::default())
        .expect("软换行空白续行应支持一步 Backspace 撤回");
    ul.replace_range(bs.range, &bs.replacement);
    assert_eq!(ul, "- 项目一");
    assert_eq!(bs.selection, Selection::caret(ul.len()));

    // 4. 列表连续按两次 Shift+Enter 仍保留缩进。
    let mut dbl = String::from("- a\n  ");
    let dbl_md = Markdown::parse(&dbl);
    let dbl_plan = plan_enter_with(
        &dbl,
        Selection::caret(dbl.len()),
        &dbl_md,
        true,
        EditOptions::default(),
    );
    dbl.replace_range(dbl_plan.range, &dbl_plan.replacement);
    assert_eq!(dbl, "- a\n  \n  ");
}

#[test]
fn list_continuation_enter_creates_matching_sibling_item() {
    let apply_enter = |src: &str, caret: usize, md: Option<&Markdown>| -> (String, Selection) {
        let parsed;
        let md_ref = match md {
            Some(m) => m,
            None => {
                parsed = Markdown::parse(src);
                &parsed
            }
        };
        let plan = plan_enter_with(src, Selection::caret(caret), md_ref, false, EditOptions::default());
        let mut out = src.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection)
    };

    // 1. 混用无序列表（- / * / +）与多层嵌套：Shift+Enter 输入续行后再按 Enter，创建同级对应项。
    for (src, expected) in [
        ("- a\n  续行", "- a\n  续行\n- "),
        ("* a\n  续行", "* a\n  续行\n* "),
        ("+ a\n  续行", "+ a\n  续行\n+ "),
        ("- L1\n  * L2\n    + L3\n      续行", "- L1\n  * L2\n    + L3\n      续行\n    + "),
        ("- a\n  第一续行\n  第二续行", "- a\n  第一续行\n  第二续行\n- "),
        // 无空行紧随内层项时按 CommonMark 懒续行归属内层项；隔空行缩进至外层正文列属于第 2+ 子段，按 Enter 继续建子段。
        ("- outer\n  - inner\n  lazy cont", "- outer\n  - inner\n  lazy cont\n  - "),
        ("- outer\n  - inner\n\n  outer cont", "- outer\n  - inner\n\n  outer cont\n\n  "),
    ] {
        let (out, sel) = apply_enter(src, src.len(), None);
        assert_eq!(out, expected, "src={src:?}");
        assert_eq!(sel, Selection::caret(expected.len()));
    }

    // 2. 续行行中与行首正文起点按 Enter：行中拆分，行首原地转换不残留空行。
    let mid = "- a\n  hello world";
    let mid_at = mid.find("world").unwrap();
    let (mid_out, mid_sel) = apply_enter(mid, mid_at, None);
    assert_eq!(mid_out, "- a\n  hello \n- world");
    assert_eq!(mid_sel, Selection::caret("- a\n  hello \n- ".len()));

    let lead = "- a\n  world";
    let lead_at = lead.find("world").unwrap();
    let (lead_out, lead_sel) = apply_enter(lead, lead_at, None);
    assert_eq!(lead_out, "- a\n- world");
    assert_eq!(lead_sel, Selection::caret("- a\n- ".len()));

    // 3. 有序列表续行按 Enter：递增编号并自动重排后续同级编号。
    let ol = "1. 第一项\n   续行内容\n2. 第二项";
    let ol_at = ol.find("\n2.").unwrap();
    let (ol_out, ol_sel) = apply_enter(ol, ol_at, None);
    assert_eq!(ol_out, "1. 第一项\n   续行内容\n2. \n3. 第二项");
    assert_eq!(ol_sel, Selection::caret("1. 第一项\n   续行内容\n2. ".len()));

    // 4. 任务列表续行按 Enter：延续未勾选复选框并保留原无序标记。
    for (src, expected) in [
        ("- [ ] 任务\n  备注", "- [ ] 任务\n  备注\n- [ ] "),
        ("* [x] 已完成\n  备注", "* [x] 已完成\n  备注\n* [ ] "),
        ("  + [ ] 嵌套任务\n    备注", "  + [ ] 嵌套任务\n    备注\n  + [ ] "),
    ] {
        let (out, sel) = apply_enter(src, src.len(), None);
        assert_eq!(out, expected, "task src={src:?}");
        assert_eq!(sel, Selection::caret(expected.len()));
    }

    // 5. 引用内列表续行（非空与空续行）按 Enter：保留引用前缀并创建同级列表项。
    for (src, expected) in [
        ("> - a\n>   cont", "> - a\n>   cont\n> - "),
        ("> - a\n>   ", "> - a\n> - "),
        ("> 1. a\n>    cont\n> 2. b", "> 1. a\n>    cont\n> 2. \n> 3. b"),
    ] {
        let at = src.find("\n> 2.").unwrap_or(src.len());
        let (out, _) = apply_enter(src, at, None);
        assert_eq!(out, expected, "quote list src={src:?}");
    }

    // 6. 刚按完 Shift+Enter 的空续行直接按 Enter：收掉空白续行直接创建同级下一项（无残留空行）。
    for (src, at, expected) in [
        ("- a\n  ", "- a\n  ".len(), "- a\n- "),
        ("  * sub\n    ", "  * sub\n    ".len(), "  * sub\n  * "),
        ("1. first\n   \n2. second", "1. first\n   ".len(), "1. first\n2. \n3. second"),
        ("- [ ] t\n  ", "- [ ] t\n  ".len(), "- [ ] t\n- [ ] "),
    ] {
        let (out, _) = apply_enter(src, at, None);
        assert_eq!(out, expected, "empty cont src={src:?}");
    }

    // 7. 异步解析尚未追上（空 Markdown）时的快速输入兜底：仍能正确续写同级列表项。
    let empty_md = Markdown::default();
    let rapid = "- a\n  fast";
    let (rapid_out, rapid_sel) = apply_enter(rapid, rapid.len(), Some(&empty_md));
    assert_eq!(rapid_out, "- a\n  fast\n- ");
    assert_eq!(rapid_sel, Selection::caret(rapid_out.len()));

    // 8. 守护场景：列表内引用块与普通缩进段落不误判为外层列表续行。
    let quote_in_list = "- a\n  > quote";
    let (qil_out, _) = apply_enter(quote_in_list, quote_in_list.len(), None);
    assert_eq!(qil_out, "- a\n  > quote\n  >\n  > ");

    let plain_indented = "普通段落\n  缩进文本";
    let (pi_out, _) = apply_enter(plain_indented, plain_indented.len(), None);
    assert_eq!(pi_out, "普通段落\n  缩进文本\n\n");

    // 9. 混用无序列表 `- a\n* b\n+ c` 上执行 Ctrl+Enter（InsertParagraphAfter）：
    // 严格对标 Typora getClosetBlock()：在当前列表项内插入可见缩进空子段落，不跳出列表。
    let mixed = "- a\n* b\n+ c";
    let mixed_md = Markdown::parse(mixed);
    let plan = plan_format(mixed, Selection::caret(2), &mixed_md, FormatCmd::InsertParagraphAfter);
    let mut after = mixed.to_owned();
    after.replace_range(plan.range, &plan.replacement);
    assert_eq!(after, "- a\n\n  \n\n* b\n+ c");
    assert_eq!(plan.selection, Selection::caret("- a\n\n  ".len()));
    let after_doc = pumice_core::Document::new(&after);
    let caret_line = after_doc.line_at(plan.selection.head);
    assert!(!pumice_core::blocks::is_live_separator_blank_line(
        |l| after_doc.is_blank_line(l),
        caret_line,
        after_doc.line_count(),
    ));

    let end_plan = plan_format(
        mixed,
        Selection::caret(mixed.len()),
        &mixed_md,
        FormatCmd::InsertParagraphAfter,
    );
    let mut after_end = mixed.to_owned();
    after_end.replace_range(end_plan.range, &end_plan.replacement);
    assert_eq!(after_end, "- a\n* b\n+ c\n\n  ");
    assert_eq!(end_plan.selection, Selection::caret(after_end.len()));
    let end_doc = pumice_core::Document::new(&after_end);
    let end_line = end_doc.line_at(end_plan.selection.head);
    assert!(!pumice_core::blocks::is_live_separator_blank_line(
        |l| end_doc.is_blank_line(l),
        end_line,
        end_doc.line_count(),
    ));
}
