use pumice_core::{BlockKind, Document, Markdown, Selection, Style, prefix_boundary};

#[test]
fn front_matter_is_a_block_instead_of_rule_and_setext() {
    let text = "---\ntitle: 甲\ntags: [a]\n---\n\n正文\n";
    let parsed = Markdown::parse(text);
    let front = parsed.front_matter.clone().expect("front matter 应被识别");
    assert!(text[front.clone()].starts_with("---"));
    assert!(text[front.clone()].trim_end().ends_with("---"));
    // 不再被解析成 Setext 标题，也不产生分割线样式。
    assert!(parsed.headings.is_empty());
    assert!(!parsed
        .styles
        .iter()
        .any(|style| matches!(style.style, Style::Rule)));
    assert!(parsed
        .styles
        .iter()
        .any(|style| matches!(style.style, Style::FrontMatter)));
    // 两行围栏按隐藏行处理，正文行保留。
    assert!(parsed.front_matter_fence(0));
    let close = text.rfind("---").unwrap();
    assert!(parsed.front_matter_fence(close));
    assert!(!parsed.front_matter_fence(text.find("title").unwrap()));
    // 围栏行的 `---` 是可隐藏标记。
    let marks: Vec<_> = parsed.markers.iter().map(|mark| &mark.token).collect();
    assert!(marks.iter().any(|token| **token == (0..3)));
    assert!(marks.iter().any(|token| token.start == close));
}

#[test]
fn leading_rule_without_yaml_body_is_not_front_matter() {
    // 第一行 `---` 之后紧跟空行：仍是分割线，不能被吞成 front matter。
    let text = "---\n\n正文\n";
    let parsed = Markdown::parse(text);
    assert!(parsed.front_matter.is_none());
    assert!(parsed
        .styles
        .iter()
        .any(|style| matches!(style.style, Style::Rule)));
}

#[test]
fn unterminated_yaml_is_not_front_matter() {
    let text = "---\ntitle: 甲\n\n正文\n";
    let parsed = Markdown::parse(text);
    assert!(parsed.front_matter.is_none());
}

#[test]
fn setext_heading_records_underline_line() {
    let text = "标题\n===\n\n正文\n";
    let parsed = Markdown::parse(text);
    assert_eq!(parsed.headings.len(), 1);
    let heading = &parsed.headings[0];
    assert_eq!(heading.level, 1);
    let underline = heading.underline.clone().expect("Setext 下划线应被记录");
    assert_eq!(&text[underline.clone()], "===");
    assert!(parsed.setext_underline(underline.start));
    assert!(!parsed.setext_underline(0));
}

#[test]
fn block_model_reports_headings_paragraphs_lists_quotes_and_rules() {
    let text = "# 标题\n\n段落一\n\n- 甲\n- 乙\n\n> 引用\n\n---\n";
    let parsed = Markdown::parse(text);
    let kinds: Vec<BlockKind> = parsed.blocks.iter().map(|block| block.kind).collect();
    assert!(kinds.contains(&BlockKind::Heading(1)));
    assert!(kinds.contains(&BlockKind::Paragraph));
    assert!(kinds.contains(&BlockKind::List { ordered: false }));
    assert!(kinds.contains(&BlockKind::ListItem { ordered: false }));
    assert!(kinds.contains(&BlockKind::Quote));
    assert!(kinds.contains(&BlockKind::Rule));

    // 段落块覆盖单行，标题块从第 0 行开始。
    let heading = parsed
        .blocks
        .iter()
        .find(|block| matches!(block.kind, BlockKind::Heading(1)))
        .unwrap();
    assert_eq!((heading.first_line, heading.last_line), (0, 0));
    let paragraph = parsed
        .blocks
        .iter()
        .find(|block| matches!(block.kind, BlockKind::Paragraph))
        .unwrap();
    assert_eq!(paragraph.first_line, 2);

    // 第 4 行（`- 甲`）同时落在列表块与列表项块内。
    let at_item: Vec<BlockKind> = parsed.blocks_at_line(4).map(|block| block.kind).collect();
    assert!(at_item.contains(&BlockKind::List { ordered: false }));
    assert!(at_item.contains(&BlockKind::ListItem { ordered: false }));
}

#[test]
fn ordered_list_is_marked_in_block_model() {
    let text = "1. 甲\n2. 乙\n";
    let parsed = Markdown::parse(text);
    assert!(parsed
        .blocks
        .iter()
        .any(|block| block.kind == BlockKind::List { ordered: true }));
}

#[test]
fn owners_at_returns_block_and_inline_ancestors() {
    let text = "# **粗体** 标题\n";
    let parsed = Markdown::parse(text);
    let owners = parsed.owners_at(text.find("粗").unwrap());
    // 外层标题块标记与内层粗体标记都要能被揭示。
    assert!(owners.len() >= 2, "应同时包含标题与粗体 owner：{owners:?}");
    let heading = owners.iter().find(|span| span.start == 0).unwrap();
    assert_eq!(&text[heading.start..heading.end], "# **粗体** 标题\n");
    let strong = owners
        .iter()
        .find(|span| text[span.start..span.end].starts_with("**"))
        .unwrap();
    assert_eq!(&text[strong.start..strong.end], "**粗体**");
}

#[test]
fn owners_at_hits_line_start_so_home_reveals_markers() {
    let text = "# 标题\n";
    let parsed = Markdown::parse(text);
    assert!(!parsed.owners_at(0).is_empty());
}

#[test]
fn owners_at_reaches_cross_line_emphasis() {
    let text = "**第一行\n第二行**\n";
    let parsed = Markdown::parse(text);
    let middle = text.find("二").unwrap();
    let owners = parsed.owners_at(middle);
    assert!(owners.iter().any(|span| span.start == 0));
}

#[test]
fn revealed_at_unions_both_selection_ends() {
    let text = "**甲** 与 *乙*\n";
    let parsed = Markdown::parse(text);
    let left = text.find('甲').unwrap();
    let right = text.find('乙').unwrap();
    let both = parsed.revealed_at(left, right);
    assert!(both.iter().any(|span| text[span.start..span.end].starts_with("**")));
    assert!(both.iter().any(|span| text[span.start..span.end].starts_with('*')));
}

#[test]
fn shift_for_composition_keeps_every_span() {
    let text = "**粗体**\n";
    let mut parsed = Markdown::parse(text);
    let marks = parsed.markers.len();
    let styles = parsed.styles.len();
    let owners = parsed.owners_at(text.find('体').unwrap()).len();

    // 在「体」之后插入 3 字节拼音（组合起点落在粗体内部）。
    let at = text.find('体').unwrap() + '体'.len_utf8();
    parsed.shift_for_composition(at, 0, 3);

    assert_eq!(parsed.markers.len(), marks, "组合态不得丢弃标记");
    assert_eq!(parsed.styles.len(), styles, "组合态不得丢弃样式");
    assert_eq!(parsed.owners_at(at).len(), owners, "owner 应被拉伸而非丢弃");

    let strong = parsed
        .markers
        .iter()
        .find(|mark| mark.token.start == 0)
        .unwrap();
    assert_eq!(strong.owner, 0..text.len() - 1 + 3);
    let close = parsed
        .markers
        .iter()
        .find(|mark| mark.token.start > 0)
        .unwrap();
    assert_eq!(close.token, (text.len() - 3 + 3)..(text.len() - 1 + 3));
}

#[test]
fn shift_for_composition_replaces_previous_marked_range() {
    let text = "**粗体**\n";
    let mut parsed = Markdown::parse(text);
    let at = text.find('体').unwrap() + '体'.len_utf8();
    // 第一次：插入 3 字节预编辑。
    parsed.shift_for_composition(at, 0, 3);
    // 第二次：预编辑变长，替换掉刚才那 3 字节。
    parsed.shift_for_composition(at, 3, 5);
    let strong = parsed
        .markers
        .iter()
        .find(|mark| mark.token.start == 0)
        .unwrap();
    assert_eq!(strong.owner.end, text.len() - 1 + 5);
}

#[test]
fn patch_clears_blocks_on_newline_edit_and_keeps_them_on_inline_edit() {
    let text = "段落一\n\n段落二\n";
    let mut parsed = Markdown::parse(text);
    let before = parsed.blocks.len();
    assert!(before > 0);
    // 行内插入：块范围随之拉伸，块模型保留。
    let at = text.find('一').unwrap() + '一'.len_utf8();
    parsed.patch(at..at, 2, true, 0, None);
    assert_eq!(parsed.blocks.len(), before);
    // 跨行编辑：跨越编辑点的块被丢弃，其后的块按行增量整体下移。
    parsed.patch(at..at, 1, false, 1, None);
    assert!(parsed
        .blocks
        .iter()
        .all(|block| block.range.start >= at + 1));
}

#[test]
fn pictures_report_block_and_inline_layout() {
    let text = "段落\n\n![块级](a.png)\n\n文字 ![行内](b.png) 收尾\n";
    let parsed = Markdown::parse(text);
    assert_eq!(parsed.pictures.len(), 2);
    let block = &parsed.pictures[0];
    assert!(block.block, "独占一行的图片应按块级排版");
    assert_eq!(block.alt, "块级");
    assert_eq!(block.target, "a.png");
    let inline = &parsed.pictures[1];
    assert!(!inline.block, "与文字同行的图片应按行内排版");
    assert_eq!(inline.alt, "行内");
}

#[test]
fn links_record_target_and_label() {
    let text = "见 [文档](https://example.com/a) 与 [引用][id] 及 https://example.com/c\n\n[id]: https://example.com/b\n";
    let parsed = Markdown::parse(text);
    // 行内链接、引用式链接，以及正文里的裸 URL（GFM 自动链接）；引用定义由 `link_defs` 独立管理。
    assert_eq!(parsed.links.len(), 3);
    assert_eq!(parsed.link_defs.len(), 1);

    let inline = parsed.link_at(text.find("文档").unwrap()).expect("应命中行内链接");
    assert_eq!(inline.target, "https://example.com/a");
    assert_eq!(inline.label, "文档");
    assert_eq!(&text[inline.range.clone()], "[文档](https://example.com/a)");

    let reference = parsed
        .link_at(text.find("引用").unwrap())
        .expect("应命中引用式链接");
    assert_eq!(reference.target, "https://example.com/b");
    // 链接范围之外的偏移不命中；正文中的裸 URL 登记成链接。
    assert!(parsed.link_at(text.find("见").unwrap()).is_none());
    let bare = parsed
        .link_at(text.find("https://example.com/c").unwrap())
        .expect("裸 URL 应命中");
    assert_eq!(bare.target, "https://example.com/c");
    assert_eq!(&text[bare.range.clone()], "https://example.com/c");
}

#[test]
fn links_survive_patch_and_composition_shift() {
    let text = "[文档](https://example.com)\n";
    let mut parsed = Markdown::parse(text);
    // 在链接文字中间插入 2 字节：范围应随之拉伸而不是丢弃。
    let at = text.find("档").unwrap() + '档'.len_utf8();
    parsed.patch(at..at, 2, true, 0, None);
    let link = parsed.links.first().expect("行内编辑不应丢弃链接");
    assert_eq!(link.range.end, text.len() - 1 + 2);

    let mut shifted = Markdown::parse(text);
    shifted.shift_for_composition(at, 0, 3);
    let link = shifted.links.first().expect("组合态不应丢弃链接");
    assert_eq!(link.range.end, text.len() - 1 + 3);
}

#[test]
fn list_items_expose_marker_slots() {
    let text = "- 甲\n1. 乙\n";
    let parsed = Markdown::parse(text);
    assert_eq!(parsed.item_marks.len(), 2);

    let bullet = &parsed.item_marks[0];
    assert!(!bullet.ordered);
    // 标记连同尾随空白整体可隐藏，正文从空白之后开始。
    assert_eq!(&text[bullet.marker.clone()], "- ");
    assert_eq!(bullet.content, 2);

    let ordered = &parsed.item_marks[1];
    assert!(ordered.ordered);
    assert_eq!(ordered.number, Some(1));
    assert_eq!(ordered.delimiter, '.');
    assert_eq!(&text[ordered.marker.clone()], "1. ");

    // 标记本身是独立的可隐藏 token，owner 只有标记自身：
    // 光标在正文里不会把标记揭示成 `-`。
    assert!(parsed.markers.iter().any(|mark| mark.token == bullet.marker));
    assert!(parsed.owners_at(bullet.content).iter().all(|owner| *owner != bullet.marker));
}

#[test]
fn item_marks_survive_inline_patch_and_drop_on_marker_edit() {
    let text = "- 甲\n";
    let mut parsed = Markdown::parse(text);
    let at = text.find('甲').unwrap();
    // 正文里插入内容：槽位保留，正文起点不变。
    parsed.patch(at..at, 2, true, 0, None);
    assert_eq!(parsed.item_marks.len(), 1);
    assert_eq!(parsed.item_marks[0].content, 2);

    // 在标记上编辑：整条槽位失效，等重解析。
    let mut parsed = Markdown::parse(text);
    parsed.patch(1..1, 1, true, 0, None);
    assert!(parsed.item_marks.is_empty());
}

#[test]
fn escapes_and_entities_map_to_decoded_text() {
    let text = concat!(
        "转义 \\* 与实体 &amp;&copy; &#20013; &#x1F680; &CounterClockwiseContourIntegral; &NotEqualTilde;\n",
        "原样 `\\* &amp;` &notAnEntity; \\&copy; 硬换行\\\n下一行\n",
        r"[\\\* &copy;](https://example.com/a\_b)",
        "\n",
    );
    let parsed = Markdown::parse(text);
    let map: Vec<(&str, &str)> = parsed
        .replacements
        .iter()
        .map(|item| (&text[item.range.clone()], item.text.as_str()))
        .collect();
    assert_eq!(
        map,
        vec![
            ("\\*", "*"),
            ("&amp;", "&"),
            ("&copy;", "©"),
            ("&#20013;", "中"),
            ("&#x1F680;", "🚀"),
            ("&CounterClockwiseContourIntegral;", "∳"),
            ("&NotEqualTilde;", "≂\u{0338}"),
            ("\\&", "&"),
            (r"\\", r"\"),
            ("\\*", "*"),
            ("&copy;", "©"),
        ]
    );
}

#[test]
fn edit_and_undo_refresh_entity_projection_at_the_same_source_boundary() {
    let text = "前\n\n含 &copy; 的段落\n\n后 &amp;";
    let mut doc = Document::new(text);
    let mut parsed = Markdown::parse(text);
    let row = doc.line_start(2);
    let start = text.find("copy").unwrap();
    let caret = Selection::caret(start);

    doc.edit(start..start + 4, "NotEqualTilde", caret, caret);
    parsed.patch(start..start + 4, "NotEqualTilde".len(), false, 2, None);
    let block = row..doc.line_start(4);
    parsed.merge_block(&doc.slice(block.clone()), block, 2);
    assert_eq!(parsed.replacement_at(start - 1).unwrap().text, "≂\u{0338}");
    assert_eq!(parsed.replacements[1].text, "&");

    assert_eq!(doc.undo(), Some(caret));
    parsed.patch(start..start + "NotEqualTilde".len(), 4, false, 2, None);
    let block = row..doc.line_start(4);
    parsed.merge_block(&doc.slice(block.clone()), block, 2);
    assert_eq!(doc.slice(0..doc.len()), text);
    assert_eq!(parsed.replacement_at(start - 1).unwrap().text, "©");
    assert_eq!(
        parsed.replacements[1].range.start,
        text.find("&amp;").unwrap()
    );
}

#[test]
fn autolink_brackets_and_hard_breaks_are_hidden() {
    let text = "<https://example.com> 结尾\\\n下一行\n";
    let parsed = Markdown::parse(text);
    let tokens: Vec<&str> = parsed
        .markers
        .iter()
        .map(|mark| &text[mark.token.clone()])
        .collect();
    // 尖括号各成一个标记，硬换行的反斜杠整体隐藏。
    assert!(tokens.iter().any(|token| *token == "<"));
    assert!(tokens.iter().any(|token| *token == ">"));
    assert!(tokens.iter().any(|token| *token == "\\"));
    // 自动链接本身就是链接样式，裸 URL 不产生标记。
    let link = parsed
        .link_at(text.find("example.com").unwrap())
        .expect("尖括号自动链接应命中");
    assert_eq!(link.target, "https://example.com");

    let bare = "访问 https://example.com/docs 即可\n";
    let parsed_bare = Markdown::parse(bare);
    assert!(
        parsed_bare
            .link_at(bare.find("example.com").unwrap())
            .is_some(),
        "GFM 裸 URL 应被识别为链接"
    );
    assert!(parsed_bare.markers.is_empty(), "裸 URL 没有可隐藏标记");
}

#[test]
fn footnotes_superscript_and_subscript_produce_marks() {
    let text = "脚注[^1] 与上标 ^2^、X^2^ 和下标 ~x~、H~2~O 与 CO~2~\n\n[^1]: 定义\n";
    let default_parsed = Markdown::parse(text);
    assert!(default_parsed.styles.iter().any(|style| matches!(style.style, Style::Footnote)));
    assert!(!default_parsed.styles.iter().any(|style| matches!(style.style, Style::Superscript | Style::Subscript)));

    let parsed = Markdown::parse_with(text, pumice_core::MarkdownOptions::all());
    let tokens: Vec<&str> = parsed
        .markers
        .iter()
        .map(|mark| &text[mark.token.clone()])
        .collect();
    assert!(tokens.iter().any(|token| *token == "[^"), "脚注前缀应可隐藏");
    assert!(tokens.iter().any(|token| *token == "]"), "脚注后缀应可隐藏");
    assert!(tokens.iter().any(|token| *token == "^"), "上标定界符应可隐藏");
    assert!(tokens.iter().any(|token| *token == "~"), "下标定界符应可隐藏");
    assert!(parsed
        .styles
        .iter()
        .any(|style| matches!(style.style, Style::Footnote)));
    assert_eq!(
        parsed
            .styles
            .iter()
            .filter(|style| matches!(style.style, Style::Superscript))
            .map(|style| &text[style.range.clone()])
            .collect::<Vec<_>>(),
        vec!["^2^", "^2^"]
    );
    assert_eq!(
        parsed
            .styles
            .iter()
            .filter(|style| matches!(style.style, Style::Subscript))
            .map(|style| &text[style.range.clone()])
            .collect::<Vec<_>>(),
        vec!["~x~", "~2~", "~2~"]
    );
}

#[test]
fn footnote_defs_and_refs_support_case_insensitive_empty_and_multiref() {
    let text = "首处[^Note]与次处[^note]以及缺失[^Missing]\n\n[^NOTE]: *斜体*说明\n\n[^empty]: \n\n[^]: 匿名\n";
    let parsed = Markdown::parse_with(text, pumice_core::MarkdownOptions::all());
    assert_eq!(parsed.footnote_refs.len(), 3);
    assert_eq!(parsed.footnote_refs[0].key, "note");
    assert_eq!(parsed.footnote_refs[1].key, "note");
    assert_eq!(parsed.footnote_refs[2].key, "missing");
    assert_eq!(parsed.footnote_refs_for("note").count(), 2);

    let def_note = parsed.footnote_def_by_key("note").expect("NOTE 定义应匹配小写键");
    assert_eq!(&text[def_note.open.clone()], "[^");
    assert_eq!(&text[def_note.label.clone()], "NOTE");
    assert_eq!(&text[def_note.close.clone()], "]:");
    assert_eq!(&text[def_note.content.clone()], "*斜体*说明");

    let def_empty = parsed.footnote_def_by_key("empty").expect("空脚注定义应被解析");
    assert_eq!(&text[def_empty.label.clone()], "empty");
    assert!(def_empty.content.is_empty());

    let def_anon = parsed.footnote_def_by_key("").expect("空标签脚注定义应被兜底解析");
    assert_eq!(&text[def_anon.content.clone()], "匿名");

    let tree = pumice_core::BlockTree::build(text, &parsed);
    let def_count = tree
        .items
        .iter()
        .filter(|b| b.kind == pumice_core::TopBlockKind::FootnoteDef)
        .count();
    assert_eq!(def_count, 3);
}

#[test]
fn highlight_scans_pairs_but_skips_code() {
    let text = "==重点== 与 `a == b` 与代码\n\n```rust\nlet x = a == b;\n```\n";
    assert!(!Markdown::parse(text)
        .styles
        .iter()
        .any(|style| matches!(style.style, Style::Highlight)));
    let parsed = Markdown::parse_with(text, pumice_core::MarkdownOptions::all());
    let highlights: Vec<&str> = parsed
        .styles
        .iter()
        .filter(|style| matches!(style.style, Style::Highlight))
        .map(|style| &text[style.range.clone()])
        .collect();
    assert_eq!(highlights, vec!["==重点=="], "代码里的 == 不应算高亮");
    assert!(parsed
        .markers
        .iter()
        .any(|mark| &text[mark.token.clone()] == "=="));
}

#[test]
fn patch_invalidates_element_when_editing_inside_delimiter() {
    let text = "**粗体** 与 `code`\n";
    // 在两个 `*` 之间插入：定界符被破坏，加粗必须立刻失效。
    let mut parsed = Markdown::parse(text);
    parsed.patch(1..1, 1, true, 0, None);
    assert!(
        !parsed
            .styles
            .iter()
            .any(|style| matches!(style.style, Style::Strong)),
        "编辑落在定界符内部时不应继续加粗"
    );

    // 删掉一个 `*`：同样失效。
    let mut parsed = Markdown::parse(text);
    parsed.patch(0..1, 0, true, 0, None);
    assert!(!parsed
        .styles
        .iter()
        .any(|style| matches!(style.style, Style::Strong)));

    // 在定界符之后插入（`**|`）不算破坏定界符，样式保留。
    let mut parsed = Markdown::parse(text);
    parsed.patch(2..2, 1, true, 0, None);
    assert!(parsed
        .styles
        .iter()
        .any(|style| matches!(style.style, Style::Strong)));
}

#[test]
fn merge_block_replaces_only_the_given_range() {
    let text = "# 标题\n\n段落一\n\n段落二\n";
    let mut parsed = Markdown::parse(text);
    let start = text.find("段落一").unwrap();
    let end = text.find("段落二").unwrap();
    let base_line = text[..start].bytes().filter(|b| *b == b'\n').count();
    let slice = &text[start..end];
    parsed.merge_block(slice, start..end, base_line);

    // 其它块不受影响：标题仍在，段落二仍在。
    assert_eq!(parsed.headings.len(), 1);
    assert!(parsed
        .blocks
        .iter()
        .any(|block| matches!(block.kind, BlockKind::Paragraph) && block.first_line == 2));
    assert!(parsed
        .blocks
        .iter()
        .any(|block| matches!(block.kind, BlockKind::Paragraph) && block.first_line == 4));

    // 区间内的新内容带正确偏移：把「段落一」改成加粗后样式落在该区间内。
    let mut parsed = Markdown::parse(text);
    let edited = text.replace("段落一", "**加粗**");
    let start = edited.find("**").unwrap();
    let end = start + "**加粗**\n".len();
    parsed.merge_block(&edited[start..end], start..end, 2);
    assert!(parsed
        .styles
        .iter()
        .any(|style| matches!(style.style, Style::Strong) && style.range.start == start));
}

#[test]
fn prefix_boundary_cuts_at_blank_line_outside_fences() {
    let text = "段落一\n\n段落二\n\n```rust\nfn a() {}\n\n```\n\n段落三\n";
    let limit = text.find("段落三").unwrap();
    let cut = prefix_boundary(text, limit);
    assert!(cut > 0 && cut <= limit);
    // 切点必须落在空行之后，而不是围栏内部。
    assert_eq!(&text[cut - 1..cut], "\n");
    assert!(!text[..cut].ends_with("fn a() {}\n\n"));

    // 完全没有空行时不分片。
    assert_eq!(prefix_boundary("一行到底没有空行\n", 64), 0);
}

#[test]
fn inline_owners_exclude_block_and_block_picture_markers() {
    let text = "# **粗体** 标题\n\n> - [x] `代码` 与 [链接](https://a.com)\n\n![大图](a.png)\n\n文字 ![小图](b.png)\n";
    let parsed = Markdown::parse(text);

    // 标题内的粗体只返回粗体 owner，不返回标题 `# `。
    let bold_at = text.find("粗").unwrap();
    let inline = parsed.inline_owners_at(bold_at);
    assert_eq!(inline.len(), 1);
    assert_eq!(&text[inline[0].clone()], "**粗体**");
    assert!(parsed.inline_owners_at(text.find("标").unwrap()).is_empty());

    // 引用与任务列表里的行内代码只返回代码 owner，不返回 `> ` 或 `- `。
    let code_at = text.find("代").unwrap();
    let inline_code = parsed.inline_owners_at(code_at);
    assert_eq!(inline_code.len(), 1);
    assert_eq!(&text[inline_code[0].clone()], "`代码`");

    // 块级图片排除在 inline_owners 之外，行内图片保留。
    let block_pic_at = text.find("大图").unwrap();
    assert!(parsed.inline_owners_at(block_pic_at).is_empty());
    let inline_pic_at = text.find("小图").unwrap();
    assert_eq!(parsed.inline_owners_at(inline_pic_at).len(), 1);
}

#[test]
fn live_content_start_skips_hidden_block_prefixes() {
    let text = "# 标题\n> 引用\n- 列表\n> - [x] 任务\n普通段\n";
    let parsed = Markdown::parse(text);

    let lines: Vec<(usize, &str)> = {
        let mut out = Vec::new();
        let mut start = 0;
        for line in text.lines() {
            out.push((start, line));
            start += line.len() + 1;
        }
        out
    };

    assert_eq!(
        &lines[0].1[parsed.live_content_start(lines[0].0, lines[0].1) - lines[0].0..],
        "标题"
    );
    assert_eq!(
        parsed.heading_prefix_range(lines[0].0, lines[0].1),
        Some(0..2)
    );
    assert_eq!(
        &lines[1].1[parsed.live_content_start(lines[1].0, lines[1].1) - lines[1].0..],
        "引用"
    );
    assert_eq!(
        &lines[2].1[parsed.live_content_start(lines[2].0, lines[2].1) - lines[2].0..],
        "列表"
    );
    assert_eq!(
        &lines[3].1[parsed.live_content_start(lines[3].0, lines[3].1) - lines[3].0..],
        "任务"
    );
    assert_eq!(
        parsed.live_content_start(lines[4].0, lines[4].1),
        lines[4].0
    );
}

#[test]
fn block_picture_line_only_matches_standalone_block_images() {
    let text = "![大图](a.png)\n文字 ![小图](b.png)\n";
    let parsed = Markdown::parse(text);
    let line0_end = text.find('\n').unwrap();
    let line1_start = line0_end + 1;
    let line1_end = text.len() - 1;
    assert!(parsed.is_block_picture_line(0, line0_end));
    assert!(!parsed.is_block_picture_line(line1_start, line1_end));
}

#[test]
fn composing_over_inline_delimiters_preserves_utf8_boundaries() {
    let text = "**x**tail";
    let mut parsed = Markdown::parse(text);
    // 选中部分标记后用汉字替换，区间端点只能落在字符边界。
    parsed.shift_for_composition(0, 4, "字".len());
    let view = "字*tail";
    for mark in parsed.markers {
        assert!(view.get(mark.token).is_some());
    }
}

#[test]
fn github_anchor_and_emoji_display_keep_source_offsets() {
    let text = "# 1. 标题 (Headings & TOC)\n\n正文 :rocket: `:smile:`\n\n```ts\n:tada:\n```";
    let parsed = Markdown::parse(text);
    assert_eq!(parsed.heading_anchor("1-标题-headings--toc"), Some(0));
    let shown: Vec<_> = parsed.emojis.iter().map(|e| (&text[e.range.clone()], e.glyph)).collect();
    assert_eq!(shown, vec![(":rocket:", "🚀")]);
}

#[test]
fn html_colors_survive_inline_markdown() {
    let text = r##"<span style="color: #e74c3c; font-weight: bold;">红色</span><mark style="background-color: #a3e4d7;">背景</mark>"##;
    let parsed = Markdown::parse(text);
    for style in [Style::HtmlTextColor(0xe74c3c), Style::Strong, Style::HtmlBackground(0xa3e4d7)] {
        assert!(parsed.styles.iter().any(|s| s.style == style));
    }
    // 带显式背景色的 <mark> 不再叠加默认 Highlight。
    assert!(!parsed.styles.iter().any(|s| s.style == Style::Highlight));
}

#[test]
fn inline_reveal_includes_end_boundary_for_caret() {
    let text = "前 **甲** 中 *乙* 后\n";
    let parsed = Markdown::parse(text);
    let bold_start = text.find("**甲**").unwrap();
    let bold_end = bold_start + "**甲**".len();

    // 光标语义（闭区间）：聚焦内联样式末尾也应展开。
    let at_end = parsed.inline_owners_at(bold_end);
    assert_eq!(at_end, vec![bold_start..bold_end]);
}

#[test]
fn inline_owners_inside_uses_half_open_bounds() {
    let text = "前 **甲** 中 *乙* 后\n";
    let parsed = Markdown::parse(text);
    let bold_start = text.find("**甲**").unwrap();
    let bold_end = bold_start + "**甲**".len();

    // 紧贴样式之前的字符不属于该样式。
    assert!(parsed.inline_owners_inside(bold_start - 1).is_empty());
    // 开定界符、正文与闭定界符本身都算在样式内。
    for pos in [bold_start, bold_start + 2, bold_end - 1] {
        assert_eq!(
            parsed.inline_owners_inside(pos),
            vec![bold_start..bold_end],
            "offset {pos} should be inside bold"
        );
    }
    // 紧贴样式之后的偏移（`span.end`）不再命中。
    assert!(parsed.inline_owners_inside(bold_end).is_empty());
}

#[test]
fn inline_owners_for_selection_collapses_rich_text_and_protects_hidden_markers() {
    let text = "前 **甲** 中 *乙* 后\n";
    let parsed = Markdown::parse(text);
    let bold_start = text.find("**甲**").unwrap();
    let bold_end = bold_start + "**甲**".len();
    let em_start = text.find("*乙*").unwrap();
    let em_end = em_start + "*乙*".len();

    // 1. 常规富文本非空选区一律保持折叠（对齐 Typora，避免拖选/松手/Shift 扩选闪烁）。
    assert!(parsed.inline_owners_for_selection(bold_start + 2..bold_start + 5).is_empty());
    assert!(parsed.inline_owners_for_selection(bold_start + 2..bold_end).is_empty());
    assert!(parsed.inline_owners_for_selection(bold_start..bold_end).is_empty());
    assert!(parsed.inline_owners_for_selection(bold_start + 2..em_start + 4).is_empty());
    assert!(parsed.inline_owners_for_selection(0..text.find('后').unwrap()).is_empty());
    assert!(parsed.inline_owners_for_selection(bold_start - 1..bold_start + 5).is_empty());
    assert!(parsed.inline_owners_for_selection(bold_start..em_end).is_empty());

    // 2. 主动选中定界符本身或端点严格落在定界符内部时，保留展开防止选区不可见。
    assert_eq!(
        parsed.inline_owners_for_selection(bold_start..bold_start + 2),
        vec![bold_start..bold_end]
    );
    assert_eq!(
        parsed.inline_owners_for_selection(bold_start..bold_start + 1),
        vec![bold_start..bold_end]
    );
    assert_eq!(
        parsed.inline_owners_for_selection(bold_end - 2..bold_end),
        vec![bold_start..bold_end]
    );
    assert_eq!(
        parsed.inline_owners_for_selection(bold_start + 1..bold_start + 5),
        vec![bold_start..bold_end]
    );

    // 3. 嵌套样式：普通选区折叠；纯定界符选区 `***` 级联展开内外层。
    let nested = "前 ***粗斜体*** 后";
    let nested_md = Markdown::parse(nested);
    let n_start = nested.find("***粗斜体***").unwrap();
    let n_end = n_start + "***粗斜体***".len();
    assert!(nested_md.inline_owners_for_selection(n_start + 3..n_end).is_empty());
    assert!(nested_md.inline_owners_for_selection(0..nested.len()).is_empty());
    assert_eq!(
        nested_md.inline_owners_for_selection(n_start..n_start + 3),
        vec![n_start..n_end, n_start + 1..n_end - 1]
    );

    // 4. 链接：普通选中链接标题保持折叠；在已展开链接内拖选 URL 时保持展开。
    let link = "看 [**链接**](https://example.com) 文档";
    let link_md = Markdown::parse(link);
    let l_start = link.find("[**链接**]").unwrap();
    let l_end = link.find(" 文档").unwrap();
    let b_start = link.find("**链接**").unwrap();
    let b_end = b_start + "**链接**".len();
    let url_start = link.find("https://").unwrap();
    let url_end = url_start + "https://example.com".len();
    assert!(link_md.inline_owners_for_selection(b_start + 2..l_end).is_empty());
    assert!(link_md.inline_owners_for_selection(0..link.len()).is_empty());
    assert_eq!(
        link_md.inline_owners_for_selection(url_start..url_end),
        vec![l_start..l_end, b_start..b_end]
    );

    // 5. 行内图片按原子元素独立治理，不被纯定界符检查误触发。
    let img = "前 ![图](a.png) 后";
    let img_md = Markdown::parse(img);
    let p_start = img.find("![图]").unwrap();
    let p_end = p_start + "![图](a.png)".len();
    assert!(img_md.inline_owners_for_selection(p_start..p_end).is_empty());
    assert!(img_md.inline_owners_for_selection(0..img.len()).is_empty());
}

#[test]
fn inline_owners_inside_still_cascades_nested_styles() {
    let deep = "~~***<u>文字</u>***~~";
    let parsed = Markdown::parse(deep);
    let expected = vec![
        0..deep.len(),
        2..deep.len() - 2,
        3..deep.len() - 3,
        5..deep.len() - 5,
    ];
    // 起点、正文与最后一个字素都落在样式内：四层全部展开。
    for pos in [0, 5, deep.len() - 1] {
        assert_eq!(
            parsed.inline_owners_inside(pos),
            expected,
            "half-open offset {pos} should reveal all 4 layers"
        );
    }
    // 末尾边界（`span.end`）不属于任何层。
    assert!(parsed.inline_owners_inside(deep.len()).is_empty());
}

#[test]
fn inline_reveal_expands_all_nested_inline_styles_at_any_position() {
    // 1. 粗斜体：起止边界、定界符内部与正文内部都应同时展开外层与内层。
    let text = "前 ***粗斜体*** 后";
    let parsed = Markdown::parse(text);
    let start = text.find("***粗斜体***").unwrap();
    let end = start + "***粗斜体***".len();
    let inner_start = start + 1;
    let inner_end = end - 1;
    for pos in [start, start + 1, start + 3, text.find('斜').unwrap(), end - 1, end] {
        let revealed = parsed.inline_owners_at(pos);
        assert_eq!(
            revealed,
            vec![start..end, inner_start..inner_end],
            "offset {pos} should reveal both outer and inner spans"
        );
    }

    // 2. 四层嵌套：从起点到终点任意字符边界都应展开全部四层。
    let deep = "~~***<u>文字</u>***~~";
    let deep_md = Markdown::parse(deep);
    let expected_deep = vec![
        0..deep.len(),
        2..deep.len() - 2,
        3..deep.len() - 3,
        5..deep.len() - 5,
    ];
    for (idx, _) in deep.char_indices() {
        assert_eq!(
            deep_md.inline_owners_at(idx),
            expected_deep,
            "deep offset {idx} should reveal all 4 layers"
        );
    }
    assert_eq!(deep_md.inline_owners_at(deep.len()), expected_deep);

    // 3. 链接与高亮内嵌粗体：起止边界及链接 URL 内部都应级联展开内层样式。
    let link = "[**链接**](https://example.com)";
    let link_md = Markdown::parse(link);
    let bold_in_link = 1..1 + "**链接**".len();
    for pos in [0, 1, link.find("https").unwrap(), link.len()] {
        let revealed = link_md.inline_owners_at(pos);
        assert!(revealed.contains(&(0..link.len())), "pos {pos} missing link");
        assert!(revealed.contains(&bold_in_link), "pos {pos} missing inner bold");
    }

    let hi = "==**高亮**==";
    let hi_md = Markdown::parse_with(hi, pumice_core::MarkdownOptions::all());
    for pos in [0, 1, hi.len() - 1, hi.len()] {
        assert_eq!(hi_md.inline_owners_at(pos), vec![0..hi.len(), 2..hi.len() - 2]);
    }

    // 4. 部分嵌套：非紧贴边界时不误展开无关内层，紧贴边界或落入内层时全部展开。
    let partial = "**前 *斜体* 后**";
    let partial_md = Markdown::parse(partial);
    let em_start = partial.find("*斜体*").unwrap();
    let em_end = em_start + "*斜体*".len();
    assert_eq!(partial_md.inline_owners_at(0), vec![0..partial.len()]);
    assert_eq!(partial_md.inline_owners_at(partial.len()), vec![0..partial.len()]);
    assert_eq!(
        partial_md.inline_owners_at(partial.find('斜').unwrap()),
        vec![0..partial.len(), em_start..em_end]
    );

    let edge_left = "**_斜体_ 后**";
    let edge_left_md = Markdown::parse(edge_left);
    let el_end = 2 + "_斜体_".len();
    assert_eq!(edge_left_md.inline_owners_at(0), vec![0..edge_left.len(), 2..el_end]);
    assert_eq!(edge_left_md.inline_owners_at(edge_left.len()), vec![0..edge_left.len()]);

    let edge_right = "**前 _斜体_**";
    let edge_right_md = Markdown::parse(edge_right);
    let er_start = edge_right.find("_斜体_").unwrap();
    assert_eq!(edge_right_md.inline_owners_at(0), vec![0..edge_right.len()]);
    assert_eq!(
        edge_right_md.inline_owners_at(edge_right.len()),
        vec![0..edge_right.len(), er_start..edge_right.len() - 2]
    );

    // 5. 边界前删/退格后通过 patch 同步修补时，立即保留多层展开能力不闪烁。
    let mut patched_fwd = Markdown::parse("***abc***");
    patched_fwd.patch(3..4, 0, true, 0, None);
    assert_eq!(patched_fwd.inline_owners_at(0), vec![0..8, 1..7]);

    let mut patched_back = Markdown::parse("***abc***");
    patched_back.patch(5..6, 0, true, 0, None);
    assert_eq!(patched_back.inline_owners_at(8), vec![0..8, 1..7]);
}

#[test]
fn details_groups_editable_children_but_ignores_fenced_html() {
    let text = "<details>\n<summary>详情</summary>\n\n正文 **粗体**\n\n</details>\n\n```html\n<details>\n<summary>源码</summary>\n</details>\n```";
    let parsed = Markdown::parse(text);
    let blocks = pumice_core::BlockTree::build(text, &parsed);
    assert_eq!(blocks.items[0].kind, pumice_core::TopBlockKind::Details);
    assert!(blocks.items[0].children.iter().any(|child| child.first_line == 3));
    assert_eq!(blocks.items[1].kind, pumice_core::TopBlockKind::Code);
}

#[test]
fn html_img_tags_parse_block_inline_and_sizing() {
    let text = "<img src=\"https://example.com/a.png\" alt=\"缩放图片\" style=\"zoom:50%; width: 320px;\" />\n\n正文 <img src='assets/b.png' width=\"48\" height=\"32\"> 结尾\n";
    let parsed = Markdown::parse(text);
    assert_eq!(parsed.pictures.len(), 2);

    let block_pic = &parsed.pictures[0];
    assert!(block_pic.block);
    assert_eq!(block_pic.target, "https://example.com/a.png");
    assert_eq!(block_pic.alt, "缩放图片");
    assert_eq!(block_pic.sizing.zoom, Some(0.5));
    assert_eq!(block_pic.sizing.width, Some(320.0));
    assert!(parsed.is_block_picture_line(0, text.find('\n').unwrap()));
    let alt_span = block_pic.alt_range(&text[block_pic.range.clone()]).unwrap();
    assert_eq!(&text[alt_span], "缩放图片");

    let inline_pic = &parsed.pictures[1];
    assert!(!inline_pic.block);
    assert_eq!(inline_pic.target, "assets/b.png");
    assert_eq!(inline_pic.sizing.width, Some(48.0));
    assert_eq!(inline_pic.sizing.height, Some(32.0));
    let src_span = inline_pic.alt_range(&text[inline_pic.range.clone()]).unwrap();
    assert_eq!(&text[src_span], "assets/b.png");

    let tree = pumice_core::BlockTree::build(text, &parsed);
    assert_eq!(tree.items[0].kind, pumice_core::TopBlockKind::ImageBlock);
}

#[test]
fn nested_quote_strips_all_quote_markers_and_exposes_list_items() {
    let text = "> 一级引用\n>\n> > 二级引用\n> >\n> > - 引用列表 1\n> >   - 嵌套子项\n> > 1. 有序项";
    let parsed = Markdown::parse(text);

    let list_line = "> > - 引用列表 1";
    let list_start = text.find(list_line).unwrap();
    let list_end = list_start + list_line.len();
    let list_marks: Vec<_> = parsed
        .markers_in(list_start..list_end)
        .map(|m| &text[m.token.clone()])
        .collect();
    assert_eq!(list_marks, vec!["> ", "> ", "- "]);
    assert_eq!(parsed.item_depth_on_line(list_start, list_line), 1);
    assert!(parsed.item_mark_on_line(list_start, list_line).is_some());
    assert_eq!(
        &text[parsed.live_content_start(list_start, list_line)..list_end],
        "引用列表 1"
    );

    let sub_line = "> >   - 嵌套子项";
    let sub_start = text.find(sub_line).unwrap();
    assert_eq!(parsed.item_depth_on_line(sub_start, sub_line), 2);
    assert!(parsed.item_mark_on_line(sub_start, sub_line).is_some());

    let ord_line = "> > 1. 有序项";
    let ord_start = text.find(ord_line).unwrap();
    let ord_mark = parsed.item_mark_on_line(ord_start, ord_line).unwrap();
    assert!(ord_mark.ordered);
    assert_eq!(ord_mark.number, Some(1));
}

#[test]
fn list_indent_hide_range_covers_sublists_and_continuations_but_not_code() {
    let text = concat!(
        "1. 父项\n",
        "   1. 有序子项\n",
        "   - 无序子项\n",
        "   - [x] 任务子项\n",
        "     续行正文\n",
        "   ```rust\n",
        "     let x = 1;\n",
        "   ```\n",
        "> > - 引用项\n",
        "> >   - 引用子项\n",
    );
    let parsed = Markdown::parse(text);

    let line_at = |needle: &str| {
        let start = text.find(needle).unwrap();
        let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
        let line_end = text[line_start..]
            .find('\n')
            .map_or(text.len(), |i| line_start + i);
        (line_start, &text[line_start..line_end])
    };

    for (needle, expected_hide, expected_content) in [
        ("1. 父项", None, "父项"),
        ("1. 有序子项", Some("   "), "有序子项"),
        ("- 无序子项", Some("   "), "无序子项"),
        ("- [x] 任务子项", Some("   "), "任务子项"),
        ("续行正文", Some("     "), "续行正文"),
        ("- 引用子项", Some("  "), "引用子项"),
    ] {
        let (ls, lt) = line_at(needle);
        assert_eq!(
            parsed.list_indent_hide_range(ls, lt).map(|r| &text[r]),
            expected_hide,
            "{lt}"
        );
        assert_eq!(
            &lt[parsed.live_content_start(ls, lt) - ls..],
            expected_content,
            "{lt}"
        );
    }

    let (code_ls, code_lt) = line_at("let x = 1;");
    assert_eq!(parsed.list_indent_hide_range(code_ls, code_lt), None);
    assert_eq!(parsed.live_content_start(code_ls, code_lt), code_ls);
}

#[test]
fn indented_code_block_normalizes_first_line_and_hides_four_space_prefix() {
    let text = "### 10.3 缩进代码块\n\n    // 第一行注释\n    function indentedBlock() {\n        return 1;\n    }\n";
    let parsed = Markdown::parse(text);
    let line1 = text.find("    //").unwrap();
    let block = parsed
        .code_block_at(line1)
        .expect("缩进代码块首行行首必须命中代码块");
    assert!(!block.fenced);
    assert_eq!(block.range.start, line1);
    let hidden: Vec<&str> = parsed
        .markers
        .iter()
        .filter(|m| m.block && m.owner == block.range)
        .map(|m| &text[m.token.clone()])
        .collect();
    assert_eq!(hidden, vec!["    ", "    ", "    ", "    "]);
}

#[test]
fn nested_fenced_code_block_detects_closing_fence_and_hides_container_prefix() {
    let text = "\
> 1. 引用块中的有序列表
>    - [x] 嵌套任务项
>      ```python
>      # 引用 -> 有序列表 -> 代码块
>      assert 1 + 1 == 2
>      ```
";
    let parsed = Markdown::parse(text);
    assert_eq!(parsed.code_blocks.len(), 1);
    let block = &parsed.code_blocks[0];
    assert!(block.fenced);
    assert_eq!(block.language.as_deref(), Some("python"));
    assert!(
        block.close_line.is_some(),
        "嵌套在引用与列表内的围栏代码块必须识别闭合围栏"
    );
    let content = &text[block.content.clone()];
    assert!(content.contains("assert 1 + 1 == 2"));
    assert!(!content.contains("```"));
    // 检查每行正文前导的 `>      ` 容器前缀已登记为隐藏块标记。
    let hidden: Vec<&str> = parsed
        .markers
        .iter()
        .filter(|m| m.block && m.owner == block.range)
        .map(|m| &text[m.token.clone()])
        .collect();
    assert_eq!(hidden, vec![">      ", ">      "]);
}

#[test]
fn punctuation_adjacent_emphasis_matches_strong_italic_and_strike() {
    let text = "测试**加粗！**后续文本，以及*斜体？*和~~删除。~~末尾，还有 foo_bar_baz";
    let parsed = Markdown::parse(text);
    let has_style = |needle: &str, style: Style| {
        let start = text.find(needle).unwrap();
        let end = start + needle.len();
        parsed
            .styles
            .iter()
            .any(|s| s.style == style && s.range == (start..end))
    };
    assert!(has_style("**加粗！**", Style::Strong));
    assert!(has_style("*斜体？*", Style::Emphasis));
    assert!(has_style("~~删除。~~", Style::Strike));
    assert!(
        !parsed.styles.iter().any(|s| s.style == Style::Emphasis && {
            let slice = &text[s.range.clone()];
            slice.contains("bar")
        }),
        "单词内部下划线不应误解析为斜体"
    );
}

#[test]
fn semantic_inline_html_and_ruby_parse_with_metadata() {
    let text = r#"<abbr title="GitHub Flavored Markdown">GFM</abbr>、<ins>插入</ins>、<small>小号</small>、<big>大号</big>、<ruby>汉<rt>hàn</rt>字<rt>zì</rt></ruby> / <ruby>日本語<rp>(</rp><rt>にほんご</rt><rp>)</rp></ruby>"#;
    let parsed = Markdown::parse(text);
    assert_eq!(parsed.abbrs.len(), 1);
    assert_eq!(parsed.abbrs[0].title, "GitHub Flavored Markdown");
    assert!(parsed.styles.iter().any(|s| s.style == Style::Abbr));
    assert!(parsed.styles.iter().any(|s| s.style == Style::Underline));
    assert!(parsed.styles.iter().any(|s| s.style == Style::Small));
    assert!(parsed.styles.iter().any(|s| s.style == Style::Big));
    assert_eq!(parsed.rubies.len(), 2);
    assert_eq!(parsed.rubies[0].display_text, "汉字");
    assert_eq!(parsed.rubies[0].segments.len(), 2);
    assert_eq!(parsed.rubies[0].segments[0].rt_text, "hàn");
    assert_eq!(parsed.rubies[0].segments[1].rt_text, "zì");
    assert_eq!(parsed.rubies[1].display_text, "日本語");
    assert_eq!(parsed.rubies[1].segments[0].rt_text, "にほんご");
}

#[test]
fn link_defs_and_details_open_attr_align_with_typora() {
    let long_b64 = "A".repeat(120);
    let text = format!(
        "[ref]: https://typora.io \"官网\"\n[img]: data:image/png;base64,{long_b64} \"徽章\"\n\n<details open>\n<summary>展开</summary>\n\n正文\n\n</details>\n"
    );
    let parsed = Markdown::parse(&text);
    assert_eq!(parsed.link_defs.len(), 2);
    assert_eq!(&text[parsed.link_defs[0].open.clone()], "[");
    assert_eq!(&text[parsed.link_defs[0].label.clone()], "ref");
    assert_eq!(&text[parsed.link_defs[0].close.clone()], "]:");
    assert_eq!(&text[parsed.link_defs[0].dest.clone()], "https://typora.io");
    assert_eq!(&text[parsed.link_defs[0].title.clone().unwrap()], "\"官网\"");
    assert!(!parsed.link_defs[0].is_data_url);
    assert!(parsed.link_defs[1].is_data_url);
    assert!(parsed.blocks.iter().any(|b| b.kind == BlockKind::LinkDef));

    // 删除必要符号后不再解析为引用链接/脚注定义。
    for broken in [
        "ref]: https://typora.io \"官网\"",
        "[ref: https://typora.io \"官网\"",
        "[ref] https://typora.io \"官网\"",
    ] {
        let md = Markdown::parse(broken);
        assert!(md.link_defs.is_empty(), "broken link def should degrade: {broken}");
        assert!(!md.blocks.iter().any(|b| b.kind == BlockKind::LinkDef));
    }
    for broken_fn in ["^1]: 内容", "[^1: 内容", "[^1] 内容"] {
        let md = Markdown::parse(broken_fn);
        assert!(
            md.footnote_defs.is_empty(),
            "broken footnote def should degrade: {broken_fn}"
        );
        assert!(!md.blocks.iter().any(|b| b.kind == BlockKind::FootnoteDef));
    }

    // 相邻 LinkDef / FootnoteDef 对齐 Typora `.footnotes { margin: 1em 0 }` + `.footnotes + .footnotes { margin-top: 0 }`，
    // 折叠后保留前项 margin-bottom（0.9rem 的 1em = 14.4px@16px）。
    let combo = "正文\n\n[a]: https://a.io\n[b]: https://b.io\n[^1]: fn1\n[^2]: fn2\n";
    let combo_md = Markdown::parse(combo);
    let empty = std::collections::BTreeSet::new();
    let metrics = pumice_core::BlockMetrics::default();
    let expected_fn_gap = metrics.heading * 0.9;
    let combo_tree = pumice_core::BlockTree::build_with_open_details(
        combo,
        &combo_md,
        &metrics,
        &empty,
    );
    let defs: Vec<_> = combo_tree
        .items
        .iter()
        .filter(|n| {
            matches!(
                n.kind,
                pumice_core::TopBlockKind::LinkDef | pumice_core::TopBlockKind::FootnoteDef
            )
        })
        .collect();
    assert_eq!(defs.len(), 4);
    assert!((defs[0].gap_before - expected_fn_gap).abs() < 0.01);
    for w in &defs[1..] {
        assert!(
            (w.gap_before - expected_fn_gap).abs() < 0.01,
            "expected Typora 1em gap ({expected_fn_gap}) on {:?}, got {}",
            w.kind,
            w.gap_before
        );
    }

    // 增量编辑前插文本时，LinkDefSpan 的 open/label/close 同步平移。
    let mut patched = Markdown::parse("[ref]: https://typora.io \"官网\"");
    patched.shift_for_composition(0, 0, 3);
    assert_eq!(patched.link_defs[0].open, 3..4);
    assert_eq!(patched.link_defs[0].label, 4..7);
    assert_eq!(patched.link_defs[0].close, 7..9);

    let tree = pumice_core::BlockTree::build_with_open_details(
        &text,
        &parsed,
        &pumice_core::BlockMetrics::default(),
        &empty,
    );
    assert!(tree.items.iter().any(|n| n.kind == pumice_core::TopBlockKind::LinkDef));
    assert!(pumice_core::details_has_open_attr("<details open>"));
    assert!(!pumice_core::details_has_open_attr("<details>"));
    assert!(pumice_core::is_details_expanded("<details open>", 10, &empty));
    assert!(!pumice_core::is_details_expanded("<details>", 10, &empty));
    let mut toggled = std::collections::BTreeSet::new();
    toggled.insert(10);
    assert!(!pumice_core::is_details_expanded("<details open>", 10, &toggled));
    assert!(pumice_core::is_details_expanded("<details>", 10, &toggled));
}

#[test]
fn broken_link_def_does_not_swallow_following_defs() {
    let long_b64 = "iVBORw0KGgo".repeat(10);
    // 复现用户场景：首行删掉 `]:` 后退化为正文，后续紧邻的引用定义与脚注定义不得被吞并。
    let text = format!(
        "[ref-typora https://typora.io \"Typora 官方网站\"\n\
         [Typora]: https://support.typora.io \"Typora 支持中心\"\n\
         [Shortcut]: https://commonmark.org \"CommonMark 规范\"\n\
         [img-badge]: data:image/png;base64,{long_b64} \"引用式图片标题\"\n\
         [^1]: 这是单行脚注，支持 *斜体* 和 `代码`。\n"
    );
    let md = Markdown::parse_with(&text, pumice_core::MarkdownOptions::all());
    let labels: Vec<&str> = md
        .link_defs
        .iter()
        .map(|d| &text[d.label.clone()])
        .collect();
    assert_eq!(labels, vec!["Typora", "Shortcut", "img-badge"]);
    assert_eq!(md.footnote_defs.len(), 1);
    assert_eq!(md.footnote_defs[0].key, "1");

    // 只有首行（损坏行）允许保留 GFM 裸 URL 链接；后续恢复的 LinkDef 不得被误标为正文链接。
    assert_eq!(md.links.len(), 1);
    assert_eq!(&text[md.links[0].range.clone()], "https://typora.io");
    assert!(
        md.styles
            .iter()
            .filter(|s| s.style == Style::Link)
            .all(|s| s.range.end <= text.find("[Typora]:").unwrap())
    );

    // 块树中应为：Paragraph + LinkDef + LinkDef + LinkDef + FootnoteDef，且定义之间间距折叠为 0。
    let empty = std::collections::BTreeSet::new();
    let tree = pumice_core::BlockTree::build_with_open_details(
        &text,
        &md,
        &pumice_core::BlockMetrics::default(),
        &empty,
    );
    let kinds: Vec<_> = tree.items.iter().map(|n| n.kind).collect();
    assert_eq!(
        kinds,
        vec![
            pumice_core::TopBlockKind::Paragraph,
            pumice_core::TopBlockKind::LinkDef,
            pumice_core::TopBlockKind::LinkDef,
            pumice_core::TopBlockKind::LinkDef,
            pumice_core::TopBlockKind::FootnoteDef,
        ]
    );
    let expected_fn_gap = pumice_core::BlockMetrics::default().heading * 0.9;
    for node in &tree.items[2..5] {
        assert!(
            (node.gap_before - expected_fn_gap).abs() < 0.01,
            "expected Typora 1em gap ({expected_fn_gap}) on {:?}, got {}",
            node.kind,
            node.gap_before
        );
    }

    // 中间行删除闭合引号也只退化该行，不影响上下其他引用定义。
    let mid_broken = "[a]: https://a.io \"A\"\n\
                      [b]: https://b.io \"B\n\
                      [c]: https://c.io \"C\"\n";
    let mid_md = Markdown::parse_with(mid_broken, pumice_core::MarkdownOptions::all());
    let mid_labels: Vec<&str> = mid_md
        .link_defs
        .iter()
        .map(|d| &mid_broken[d.label.clone()])
        .collect();
    assert_eq!(mid_labels, vec!["a", "c"]);
}

#[test]
fn multi_paragraph_footnote_keeps_nested_blocks_inside_footnote_def() {
    let text = "[^multi]: 这是多段落脚注的第一段。\n\n\
                \x20   这是多段落脚注的第二段（需要 4 空格缩进）。\n\n\
                \x20   ```text\n\
                \x20   脚注内嵌代码块测试\n\
                \x20   ```\n";
    let md = Markdown::parse_with(text, pumice_core::MarkdownOptions::all());
    let para2_off = text.find("这是多段落脚注的第二段").unwrap();
    let code_off = text.find("脚注内嵌代码块测试").unwrap();

    // FootnoteDef 块应包裹整段多段落脚注（含续行段落与内嵌代码块）。
    assert!(md.in_footnote_def_block(para2_off));
    assert!(md.in_footnote_def_block(code_off));
    assert_eq!(md.footnote_defs.len(), 1);
    assert_eq!(
        &text[md.footnote_defs[0].content.clone()],
        "这是多段落脚注的第一段。"
    );

    let tree = pumice_core::BlockTree::build(text, &md);
    let non_empty: Vec<_> = tree
        .items
        .iter()
        .filter(|n| n.kind != pumice_core::TopBlockKind::Empty)
        .collect();
    assert_eq!(non_empty.len(), 1, "多段落脚注不应被拆成多个顶层块: {non_empty:?}");
    let fn_node = non_empty[0];
    assert_eq!(fn_node.kind, pumice_core::TopBlockKind::FootnoteDef);
    let child_kinds: Vec<_> = fn_node.children.iter().map(|c| c.kind).collect();
    assert_eq!(
        child_kinds,
        vec![
            pumice_core::TopBlockKind::Paragraph,
            pumice_core::TopBlockKind::Code,
        ]
    );
    assert!(md.footnote_def_has_continuation(&md.footnote_defs[0].range));
    assert!(fn_node.children[0].gap_before > 0.0);
    assert!(fn_node.children[1].gap_before > 0.0);

    // 单行脚注无续行子块，仍保持行尾内联 `↩`。
    let single = "[^1]: 单行说明\n";
    let single_md = Markdown::parse_with(single, pumice_core::MarkdownOptions::all());
    assert!(!single_md.footnote_def_has_continuation(&single_md.footnote_defs[0].range));
}
