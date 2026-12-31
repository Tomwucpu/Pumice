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

#[test]
fn patch_keeps_unaffected_blocks_and_tables_aligned_across_edits() {
    let text = "# 标题\n\n正文段落\n\n| 甲 | 乙 |\n| --- | --- |\n| 1 | 2 |\n";
    let mut parsed = Markdown::parse(text);
    let edit_at = text.find("段落").unwrap();
    // 在“正文段落”中间插入 6 个字节，紧随其后的表格偏移应同步后移 6 字节。
    let old_table = parsed.tables[0].clone();
    parsed.patch(edit_at..edit_at, 6, true, 0, None);
    assert_eq!(parsed.headings[0].range, 0.."# 标题\n".len());
    assert_eq!(parsed.tables[0], (old_table.start + 6)..(old_table.end + 6));

    // 直接修补表格本身范围时，表格区间应保留且更新为新长度。
    let cur = parsed.tables[0].clone();
    let next = cur.start..(cur.end + 4);
    parsed.patch(cur, next.len(), false, 0, Some(next.clone()));
    assert_eq!(parsed.tables[0], next);
}

#[test]
fn code_block_tracks_fence_info_content_and_patch() {
    let text = "前文\n\n```rust\nlet a = 1;\n```\n后文\n";
    let mut parsed = Markdown::parse(text);
    assert_eq!(parsed.code_blocks.len(), 1);
    let block = &parsed.code_blocks[0];
    assert!(block.fenced);
    assert_eq!(&text[block.open_line.clone()], "```rust");
    assert_eq!(&text[block.info_span.clone()], "rust");
    assert_eq!(&text[block.content.clone()], "let a = 1;\n");
    assert_eq!(
        block.close_line.as_ref().map(|r| &text[r.clone()]),
        Some("```")
    );

    // 在正文内部按 Enter 插入换行，代码块应完整保留且闭围栏同步后移。
    let edit_at = block.content.start + 4;
    let old_close = block.close_line.clone().unwrap();
    parsed.patch(edit_at..edit_at, 1, false, 1, None);
    let patched = &parsed.code_blocks[0];
    assert_eq!(patched.content.end, "前文\n\n```rust\nlet a = 1;\n".len() + 1);
    assert_eq!(
        patched.close_line,
        Some((old_close.start + 1)..(old_close.end + 1))
    );

    // 修改语言区间时应保持块结构与偏移同步。
    let info = patched.info_span.clone();
    parsed.patch(info.clone(), "python".len(), true, 0, None);
    assert_eq!(
        parsed.code_blocks[0].info_span,
        info.start..(info.start + "python".len())
    );
}

#[test]
fn empty_code_block_reports_accurate_spans() {
    let empty = "```\n```\n";
    let parsed_empty = Markdown::parse(empty);
    assert_eq!(parsed_empty.code_blocks.len(), 1);
    let b = &parsed_empty.code_blocks[0];
    assert_eq!(&empty[b.open_line.clone()], "```");
    assert_eq!(&empty[b.info_span.clone()], "");
    assert_eq!(&empty[b.content.clone()], "");
    assert_eq!(
        b.close_line.as_ref().map(|r| &empty[r.clone()]),
        Some("```")
    );
}

#[test]
fn set_task_checked_preserves_task_state_across_patch() {
    let text = "- [ ] 第一项\n- [x] 第二项\n";
    let mut parsed = Markdown::parse(text);
    assert_eq!(parsed.tasks.len(), 2);
    let first = parsed.tasks[0].range.clone();
    let second = parsed.tasks[1].range.clone();

    // 模拟点击第一个任务框：`[ ]` 替换为 `[x]`，patch 会删除原任务区间，随后同步恢复。
    parsed.patch(first.clone(), 3, true, 0, None);
    parsed.set_task_checked(&first, true);

    assert_eq!(parsed.tasks.len(), 2);
    assert_eq!(parsed.tasks[0].range, first);
    assert!(parsed.tasks[0].checked);
    assert_eq!(parsed.tasks[1].range, second);
    assert!(parsed.tasks[1].checked);
    assert!(parsed.styles_in(first.clone()).any(|s| {
        s.range == first && matches!(s.style, pumice_core::Style::Task(true))
    }));

    // 再次翻转为未完成。
    parsed.patch(first.clone(), 3, true, 0, None);
    parsed.set_task_checked(&first, false);
    assert!(!parsed.tasks[0].checked);
    assert!(parsed.styles_in(first.clone()).any(|s| {
        s.range == first && matches!(s.style, pumice_core::Style::Task(false))
    }));
}

#[test]
fn chinese_label_before_adjacent_text_is_strong() {
    use pumice_core::Style;
    for tail in ["parent = [-1,0]", "数组", "123", " [6,3,1]"] {
        let text = format!("**输入：**{tail}");
        let md = Markdown::parse(&text);
        let span = md.inline_spans.iter().find(|s| s.kind == Style::Strong).unwrap();
        assert_eq!(&text[span.content.clone()], "输入：");
        assert_eq!(&text[span.owner.clone()], "**输入：**");
        assert_eq!(md.markers.iter().filter(|m| m.owner == span.owner).count(), 2);
    }
    // 转义文本及代码中的星号保持字面含义。
    for text in [r"\**输入：**parent", "\x60**输入：**parent\x60", "~~~\n**输入：**parent\n~~~"] {
        assert!(!Markdown::parse(text).inline_spans.iter().any(|s| s.kind == Style::Strong));
    }
}

#[test]
fn quote_queries_do_not_leak_earlier_rule_heading_or_markers() {
    use pumice_core::Style;

    // 回归：`Style::Quote` 覆盖整个引用块时，`styles_in` / `markers_in` 不得泄漏前文已结束的区间。
    let text = "> ---\n>\n> asd\n> dasd\n> dasd\n> dd";
    let md = Markdown::parse(text);

    let rule_start = text.find("---").unwrap();
    let rule_range = rule_start..rule_start + 3;
    assert!(
        md.styles_in(rule_range.clone())
            .any(|s| s.style == Style::Rule),
        "分割线行自身应命中 Style::Rule"
    );

    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let line_range = offset..offset + body.len();
        if body.contains("asd") || body == "> dd" {
            assert!(
                md.styles_in(line_range.clone())
                    .any(|s| s.style == Style::Quote),
                "引用正文 `{body}` 应命中 Style::Quote"
            );
            assert!(
                !md.styles_in(line_range.clone())
                    .any(|s| s.style == Style::Rule),
                "引用正文 `{body}` 不应泄漏前文 Style::Rule"
            );
            for mark in md.markers_in(line_range.clone()) {
                assert!(
                    mark.token.end > line_range.start && mark.token.start < line_range.end,
                    "引用正文 `{body}` 不应泄漏非相交标记 {:?}",
                    mark.token
                );
            }
            assert!(
                md.styles_in(offset..offset).next().is_none()
                    && md.markers_in(offset..offset).next().is_none(),
                "空查询区间应返回空结果"
            );
        }
        offset += line.len();
    }

    // 同理，引用块内标题样式也不得泄漏到后续段落。
    let heading_quote = "> # 标题\n>\n> 正文";
    let md_heading = Markdown::parse(heading_quote);
    let body_start = heading_quote.find("正文").unwrap();
    let body_range = body_start..body_start + "正文".len();
    assert!(
        !md_heading
            .styles_in(body_range)
            .any(|s| matches!(s.style, Style::Heading(_))),
        "引用块内后续段落不应泄漏前文 Style::Heading"
    );
}

#[test]
fn inline_owners_overlapping_hidden_matches_only_hidden_intersections() {
    let text = "前 [你好](https://example.com) ~~**粗删**~~ 后";
    let md = Markdown::parse(text);

    // 纯可见正文命中不展开外层语法。
    for visible in ["你好", "粗删", "前", "后"] {
        let start = text.find(visible).unwrap();
        let range = start..start + visible.len();
        assert!(
            md.inline_owners_overlapping_hidden(range).is_empty(),
            "可见正文 `{visible}` 不应触发隐藏语法展开"
        );
    }

    // 命中 URL 内部与跨「可见正文 + 隐藏定界符」边界时均展开链接 owner。
    let link_start = text.find("[你好]").unwrap();
    let link_end = link_start + "[你好](https://example.com)".len();
    for needle in ["example", "好](https"] {
        let start = text.find(needle).unwrap();
        let range = start..start + needle.len();
        assert_eq!(
            md.inline_owners_overlapping_hidden(range),
            vec![link_start..link_end],
            "`{needle}` 应展开链接 owner"
        );
    }

    // 嵌套样式中仅命中内层定界符时只返回内层 owner（按需最小展开）。
    let bold_start = text.find("**粗删**").unwrap();
    let bold_end = bold_start + "**粗删**".len();
    let inner_hit = bold_start..bold_start + 2;
    assert_eq!(
        md.inline_owners_overlapping_hidden(inner_hit),
        vec![bold_start..bold_end],
        "仅命中内层 `**` 时应只展开内层加粗"
    );

    // 空区间不返回任何结果。
    assert!(md.inline_owners_overlapping_hidden(link_start..link_start).is_empty());
}
