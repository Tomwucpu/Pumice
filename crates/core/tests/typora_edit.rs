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
fn boundaries_preserve_delimiters_and_delete_a_grapheme() {
    for (s, pos, forward, expected) in [
        ("**a👩‍💻**", "**a👩‍💻**".len(), false, "**a**"),
        ("**好**", 0, true, ""),
        ("<u>字x</u>", 0, true, "<u>x</u>"),
    ] {
        let plan = plan_erase(s, Selection::caret(pos), &Markdown::parse(s), forward).unwrap();
        let mut result = s.to_owned();
        result.replace_range(plan.range, &plan.replacement);
        assert_eq!(result, expected);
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
    assert!(
        md.markers
            .iter()
            .any(|m| m.block && &text[m.token.clone()] == "[!TIP]")
    );
    assert!(md.inline_spans.iter().any(|s| s.kind == Style::Keyboard));
    assert!(md.math.iter().any(|formula| &text[formula.content.clone()] == "x"));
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
    assert_eq!(out, "A\r\n1. B\r\n2. C");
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
    let s = "世界".repeat(30000);
    let tree = BlockTree::build(&s, &Markdown::parse(&s));
    assert!(tree.items.len() > 10);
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
        let md = Markdown::parse(text);
        assert!(md.empty_pairs.contains(&(0..text.len())));
        assert!(!md.styles.iter().any(|s| s.style == Style::Rule));
    }
    let md = Markdown::parse("**字**");
    assert_eq!(
        plan_backspace("**字**", Selection::caret(5), &md)
            .unwrap()
            .range,
        0..7
    );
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
        ("前\n\n\n\n后", "前\n\n字\n\n后"),
        ("\n\n后", "字\n\n后"),
        ("\n\n", "字\n\n"),
    ] {
        assert_eq!(geometry(before), geometry(after));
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
        // 文末软换行紧接上行，新段落保留独立的段前距。
        for soft in [false, true] {
            let text = format!("前{nl}一行");
            let plan = plan_enter(&text, Selection::caret(text.len()), &Markdown::parse(&text), soft);
            let result = text + &plan.replacement;
            let tree = BlockTree::build(&result, &Markdown::parse(&result));
            let last = &tree.items[tree.item_for_offset(plan.selection.head)];
            assert_eq!(last.range.start, result.len());
            assert_eq!(last.gap_before == 0., soft);
        }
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

    // 嵌套粗斜体末尾退格应删除内容末字素，不破坏内层定界符。
    let mut bold_em = "***abc***".to_owned();
    let p = plan_erase(&bold_em, Selection::caret(bold_em.len()), &Markdown::parse(&bold_em), false).unwrap();
    bold_em.replace_range(p.range, &p.replacement);
    assert_eq!(bold_em, "***ab***");
}
