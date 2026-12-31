//! 有序/无序/任务列表及引用内列表编辑核心引擎全矩阵端到端测试。
//!
//! 每条退出/拆段用例均同时断言：
//! 1. 源码结果与光标字节偏移（含 UTF-8 / CRLF 边界完整）；
//! 2. `Markdown::parse` 语法层级（`item_depth`、`quote_depth`、无意外缩进代码块）；
//! 3. Live 模式可见空段不变量（顶层 `!is_live_separator_blank_line` 或引用层 `!is_live_hidden_quote_separator_line`）；
//! 4. `BlockTree::build` 块结构与 `PARAGRAPH_GAP` 间距，以及键入文字后零跳变。

use pumice_core::{
    BlockKind, BlockTree, Document, EditOptions, FormatCmd, Markdown, OrderedListStyle,
    PARAGRAPH_GAP, Selection, TopBlock, TopBlockKind,
    blocks::is_live_separator_blank_line,
    list::{
        is_live_hidden_quote_separator_line, is_pure_quote_blank_line, quote_depth_of,
    },
    plan_enter_with, plan_erase_with, plan_format_with,
};

fn apply_enter(src: &str, caret: usize, soft: bool, opts: EditOptions) -> (String, Selection) {
    let md = Markdown::parse(src);
    let plan = plan_enter_with(src, Selection::caret(caret), &md, soft, opts);
    let mut out = src.to_owned();
    out.replace_range(plan.range, &plan.replacement);
    (out, plan.selection)
}

fn apply_bs(src: &str, caret: usize, opts: EditOptions) -> (String, Selection) {
    let md = Markdown::parse(src);
    let plan = plan_erase_with(src, Selection::caret(caret), &md, false, opts)
        .expect("Backspace 应返回有效编辑计划");
    let mut out = src.to_owned();
    out.replace_range(plan.range, &plan.replacement);
    (out, plan.selection)
}

fn apply_del(src: &str, caret: usize, opts: EditOptions) -> (String, Selection) {
    let md = Markdown::parse(src);
    let plan = plan_erase_with(src, Selection::caret(caret), &md, true, opts)
        .expect("Delete 应返回有效编辑计划");
    let mut out = src.to_owned();
    out.replace_range(plan.range, &plan.replacement);
    (out, plan.selection)
}

fn apply_fmt(src: &str, sel: Selection, cmd: FormatCmd, opts: EditOptions) -> (String, Selection) {
    let md = Markdown::parse(src);
    let plan = plan_format_with(src, sel, &md, cmd, opts);
    let mut out = src.to_owned();
    out.replace_range(plan.range, &plan.replacement);
    (out, plan.selection)
}

fn assert_valid_utf8_and_crlf(text: &str, sel: Selection) {
    assert!(text.is_char_boundary(sel.anchor), "anchor 不在 UTF-8 边界: {sel:?} {text:?}");
    assert!(text.is_char_boundary(sel.head), "head 不在 UTF-8 边界: {sel:?} {text:?}");
    for (i, b) in text.bytes().enumerate() {
        if b == b'\r' {
            assert_eq!(text.as_bytes().get(i + 1), Some(&b'\n'), "存在被劈开的 CRLF: {text:?}");
        }
    }
    let pos = sel.head;
    assert!(
        !(pos > 0
            && text.as_bytes().get(pos - 1) == Some(&b'\r')
            && text.as_bytes().get(pos) == Some(&b'\n')),
        "光标落入 \\r|\\n 中间: pos={pos}, text={text:?}"
    );
}

/// 断言光标位于顶层可见空段：非隐藏分隔行、脱离列表/引用、`BlockTree` 产出对应 `Empty` 块，
/// 且原地键入文字后块布局与段距保持一致。
fn assert_visible_top_empty_caret(text: &str, sel: Selection, label: &str) {
    assert_valid_utf8_and_crlf(text, sel);
    let doc = Document::new(text);
    let md = Markdown::parse(text);
    let tree = BlockTree::build(text, &md);
    let line = doc.line_at(sel.head);

    assert!(
        doc.is_blank_line(line),
        "[{label}] 光标行应为空行: text={text:?}, sel={sel:?}, line={line}"
    );
    assert!(
        !is_live_separator_blank_line(|l| doc.is_blank_line(l), line, doc.line_count()),
        "[{label}] 光标绝不可落在隐藏分隔空行: text={text:?}, sel={sel:?}, line={line}"
    );
    let ls = doc.line_start(line);
    let le = doc.line_end(line);
    let line_str = doc.slice(ls..le);
    assert_eq!(
        md.item_depth_on_line(ls, &line_str),
        0,
        "[{label}] 顶层可见空段 item_depth 必须为 0: text={text:?}, line={line}"
    );
    assert_eq!(
        md.quote_depth(ls),
        0,
        "[{label}] 顶层可见空段 quote_depth 必须为 0: text={text:?}, line={line}"
    );
    assert!(
        tree.items
            .iter()
            .any(|b| b.kind == TopBlockKind::Empty && b.first_line == line),
        "[{label}] BlockTree 必须包含光标所在 Empty 块: text={text:?}, line={line}, items={:?}",
        tree.items
            .iter()
            .map(|b| (b.kind, b.first_line, b.last_line, b.gap_before))
            .collect::<Vec<_>>()
    );

    // 键入首字（配合空段自动补分隔空行规则）验证块数与全部段前距零跳变。
    let gaps_before: Vec<_> = tree.items.iter().map(|b| b.gap_before).collect();
    let sep = pumice_core::empty_paragraph_trailing_separator(
        text,
        sel.head,
        Some(&md),
        EditOptions::default(),
    )
    .unwrap_or_default();
    let mut typed = text.to_owned();
    typed.insert_str(sel.head, &format!("字{sep}"));
    let md_after = Markdown::parse(&typed);
    let tree_after = BlockTree::build(&typed, &md_after);
    let gaps_after: Vec<_> = tree_after.items.iter().map(|b| b.gap_before).collect();
    assert_eq!(
        gaps_before, gaps_after,
        "[{label}] 在可见空段键入首字后不应发生块间距跳变: before={text:?} after={typed:?}"
    );
    assert_eq!(
        md_after.item_depth(sel.head),
        0,
        "[{label}] 键入文字后应归属顶层段落而非列表: after={typed:?}"
    );
}

fn find_quote_node_containing_line<'a>(
    nodes: &'a [TopBlock],
    line: usize,
    depth_remaining: usize,
) -> Option<&'a TopBlock> {
    for n in nodes {
        if n.first_line <= line && line <= n.last_line {
            if matches!(n.kind, TopBlockKind::Quote | TopBlockKind::Alert(_)) {
                if depth_remaining == 1 {
                    return Some(n);
                }
                return find_quote_node_containing_line(&n.children, line, depth_remaining - 1);
            }
            if let Some(found) = find_quote_node_containing_line(&n.children, line, depth_remaining) {
                return Some(found);
            }
        }
    }
    None
}

/// 断言光标位于指定引用层级的可见空引用段：非隐藏分隔符、脱离列表、`BlockTree` 对应引用子块可见。
fn assert_visible_quote_empty_caret(
    text: &str,
    sel: Selection,
    expected_depth: usize,
    label: &str,
) {
    assert_valid_utf8_and_crlf(text, sel);
    let doc = Document::new(text);
    let md = Markdown::parse(text);
    let tree = BlockTree::build(text, &md);
    let line = doc.line_at(sel.head);
    let ls = doc.line_start(line);
    let le = doc.line_end(line);
    let line_str = doc.slice(ls..le);

    assert!(
        is_pure_quote_blank_line(&line_str),
        "[{label}] 光标行应为纯引用空白行: text={text:?}, line={line}, raw={line_str:?}"
    );
    assert_eq!(
        quote_depth_of(&line_str),
        expected_depth,
        "[{label}] 引用深度不符: text={text:?}, line={line}, raw={line_str:?}"
    );
    assert_eq!(
        md.item_depth_on_line(ls, &line_str),
        0,
        "[{label}] 引用内退出列表后的空段 item_depth 必须为 0: text={text:?}, line={line}"
    );

    let quotes: Vec<_> = md
        .blocks_at_line(line)
        .filter(|b| b.kind == BlockKind::Quote)
        .collect();
    let q = quotes
        .len()
        .checked_sub(expected_depth)
        .and_then(|i| quotes.get(i))
        .unwrap_or_else(|| panic!("[{label}] 未找到对应层级的 Quote 块: text={text:?} line={line}"));
    assert!(
        !is_live_hidden_quote_separator_line(
            |l| {
                let s = doc.line_start(l);
                let e = doc.line_end(l);
                let r = doc.slice(s..e);
                is_pure_quote_blank_line(&r) && quote_depth_of(&r) == expected_depth
            },
            line,
            q.first_line,
            q.last_line + 1,
        ),
        "[{label}] 光标不可落在隐藏引用分隔行: text={text:?}, line={line}"
    );

    if let Some(qnode) = find_quote_node_containing_line(&tree.items, line, expected_depth)
        && !qnode.children.is_empty()
    {
        let empty = qnode
            .children
            .iter()
            .find(|c| c.kind == TopBlockKind::Empty && c.first_line == line)
            .unwrap_or_else(|| {
                panic!(
                    "[{label}] 非空 Quote 的 children 中必须存在可见 Empty 节点: text={text:?}, children={:?}",
                    qnode
                        .children
                        .iter()
                        .map(|c| (c.kind, c.first_line, c.last_line, c.gap_before))
                        .collect::<Vec<_>>()
                )
            });
        if line > qnode.first_line {
            assert_eq!(
                empty.gap_before, PARAGRAPH_GAP,
                "[{label}] 引用内拆出的 Empty 段距应为 PARAGRAPH_GAP"
            );
        }
    }
}

#[test]
fn level1_empty_item_double_enter_exit_matrix() {
    let default = EditOptions::default();
    let fixed_one = EditOptions {
        ol_style: OrderedListStyle::FixedOne,
        ..EditOptions::default()
    };

    // 1. 文末双回车退出：无序(- / * / +)、有序(1. / 1) / FixedOne)、任务([ ] / [x])
    for (src, opts, label) in [
        ("- item", default.clone(), "ul-dash-eof"),
        ("* item", default.clone(), "ul-star-eof"),
        ("+ item", default.clone(), "ul-plus-eof"),
        ("1. item", default.clone(), "ol-dot-eof"),
        ("1) item", default.clone(), "ol-paren-eof"),
        ("1. item", fixed_one.clone(), "ol-fixed1-eof"),
        ("- [ ] task", default.clone(), "task-unchecked-eof"),
        ("- [x] done", default.clone(), "task-checked-eof"),
    ] {
        let (step1, sel1) = apply_enter(src, src.len(), false, opts.clone());
        let (step2, sel2) = apply_enter(&step1, sel1.head, false, opts);
        assert_eq!(step2, format!("{src}\n\n"), "[{label}] 文末双回车应生成 \\n\\n");
        assert_eq!(sel2, Selection::caret(step2.len()), "[{label}] 光标应位于文末可见空段");
        assert_visible_top_empty_caret(&step2, sel2, label);
    }

    // 2. 块前（单换行与双换行）及列表中段空项按 Enter（线性 k-1：段间 1 个可见空段 = 3 换行）
    for (src, caret, expected, expected_caret, label) in [
        ("- a\n- \n正文", 6, "- a\n\n\n正文", 5, "before-para-single-nl"),
        ("- a\n- \n\n正文", 6, "- a\n\n\n正文", 5, "before-para-double-nl"),
        ("- a\n- \n- b", 6, "- a\n\n\n- b", 5, "mid-ul-split"),
        ("1. a\n2. \n3. b", 8, "1. a\n\n\n1. b", 6, "mid-ol-split"),
        ("- [ ] a\n- [ ] \n- [ ] b", 14, "- [ ] a\n\n\n- [ ] b", 9, "mid-task-split"),
        ("- [ ] a\n- [ ]", 13, "- [ ] a\n\n", 9, "bare-task-eof"),
        // 唯一空项（全空 / 块前 / 段后）
        ("- ", 2, "", 0, "sole-ul-empty-doc"),
        ("1. ", 3, "", 0, "sole-ol-empty-doc"),
        ("- [ ] ", 6, "", 0, "sole-task-empty-doc"),
        ("- \n\n正文", 2, "\n\n正文", 0, "sole-bof-before-para"),
        ("1. \n2. b", 3, "\n\n1. b", 0, "first-ol-empty-renumbers-tail"),
        ("前段\n\n- ", "前段\n\n- ".len(), "前段\n\n", "前段\n\n".len(), "sole-after-para"),
        // CRLF 全对称
        ("- a\r\n- ", 7, "- a\r\n\r\n", 7, "crlf-eof"),
        ("1. a\r\n2. \r\n3. b", 9, "1. a\r\n\r\n\r\n1. b", 8, "crlf-mid-ol"),
        ("- a\r\n- \r\n\r\n后文", 7, "- a\r\n\r\n\r\n后文", 7, "crlf-before-para"),
    ] {
        let (out, sel) = apply_enter(src, caret, false, default.clone());
        assert_eq!(out, expected, "[{label}] 源码不符");
        assert_eq!(sel, Selection::caret(expected_caret), "[{label}] 光标不符");
        assert_visible_top_empty_caret(&out, sel, label);
    }
}

#[test]
fn mid_list_split_block_tree_typing_and_roundtrip_merge() {
    let default = EditOptions::default();

    // 1. 有序列表中段拆段：1. a / 2. | / 3. b -> 1. a / 空段 / 1. b
    let src = "1. a\n2. \n3. b";
    let (split, sel) = apply_enter(src, "1. a\n2. ".len(), false, default.clone());
    assert_eq!(split, "1. a\n\n\n1. b");
    assert_eq!(sel, Selection::caret("1. a\n\n".len()));
    assert_visible_top_empty_caret(&split, sel, "mid-ol-split");

    let md = Markdown::parse(&split);
    let tree = BlockTree::build(&split, &md);
    let summary: Vec<_> = tree
        .items
        .iter()
        .map(|b| (b.kind, b.first_line, b.last_line, b.gap_before))
        .collect();
    assert_eq!(
        summary,
        vec![
            (TopBlockKind::List { ordered: true }, 0, 0, 0.0),
            (TopBlockKind::Empty, 2, 2, PARAGRAPH_GAP),
            (TopBlockKind::List { ordered: true }, 3, 3, PARAGRAPH_GAP),
        ]
    );

    // 2. 紧接着按 Backspace 收拢唯一空段：重新合并为同一列表并顺延重排为 2. b
    let (bs_out, bs_sel) = apply_bs(&split, sel.head, default.clone());
    assert_eq!(bs_out, "1. a\n2. b");
    assert_eq!(bs_sel, Selection::caret("1. a".len()));

    // 3. 紧接着按 Delete 收拢唯一空段：同样合并并重排为 2. b，光标落于下半段正文起点
    let (del_out, del_sel) = apply_del(&split, sel.head, default.clone());
    assert_eq!(del_out, "1. a\n2. b");
    assert_eq!(del_sel, Selection::caret("1. a\n2. ".len()));

    // 4. 在上半段末项行尾按 Delete 跨唯一空段收拢合并并顺延重排
    let (tail_del, tail_sel) = apply_del(&split, "1. a".len(), default.clone());
    assert_eq!(tail_del, "1. a\n2. b");
    assert_eq!(tail_sel, Selection::caret("1. a".len()));

    // 5. 多项有序拆段与收拢重排（2 项 + 空段 + 2 项）
    let multi = "1. a\n2. b\n3. \n4. c\n5. d";
    let (m_split, m_sel) = apply_enter(multi, "1. a\n2. b\n3. ".len(), false, default.clone());
    assert_eq!(m_split, "1. a\n2. b\n\n\n1. c\n2. d");
    assert_visible_top_empty_caret(&m_split, m_sel, "multi-ol-split");
    let (m_back, _) = apply_bs(&m_split, m_sel.head, default.clone());
    assert_eq!(m_back, "1. a\n2. b\n3. c\n4. d");

    // 6. 无序列表中段拆段与收拢合并
    let ul = "- a\n- \n- b";
    let (ul_split, ul_sel) = apply_enter(ul, "- a\n- ".len(), false, default.clone());
    assert_eq!(ul_split, "- a\n\n\n- b");
    let (ul_back, _) = apply_bs(&ul_split, ul_sel.head, default.clone());
    assert_eq!(ul_back, "- a\n- b");

    // 7. 异类列表（有序 + 空段 + 无序）收拢唯一空段时保留块间隔，不错误合并为同列表
    let hetero = "1. a\n\n\n- b";
    let (h_back, h_sel) = apply_bs(hetero, "1. a\n\n".len(), default);
    assert_eq!(h_back, "1. a\n\n- b");
    assert_eq!(h_sel, Selection::caret("1. a".len()));
}

#[test]
fn multi_level_nesting_step_out_and_child_lifting() {
    let default = EditOptions::default();

    // 1. 3 级嵌套严格按 Typora `upStream` 逐层解包：
    // L3 空项 -> L2 可见空子段 -> L2 空项 -> L1 可见空子段 -> L1 空项 -> 顶层可见空段
    let mut s = String::from("- L1\n  - L2\n    - L3");
    let mut sel = Selection::caret(s.len());
    (s, sel) = apply_enter(&s, sel.head, false, default.clone());
    assert_eq!(s, "- L1\n  - L2\n    - L3\n    - ");
    (s, sel) = apply_enter(&s, sel.head, false, default.clone());
    assert_eq!(s, "- L1\n  - L2\n    - L3\n\n    ");
    (s, sel) = apply_enter(&s, sel.head, false, default.clone());
    assert_eq!(s, "- L1\n  - L2\n    - L3\n  - ");
    (s, sel) = apply_enter(&s, sel.head, false, default.clone());
    assert_eq!(s, "- L1\n  - L2\n    - L3\n\n  ");
    (s, sel) = apply_enter(&s, sel.head, false, default.clone());
    assert_eq!(s, "- L1\n  - L2\n    - L3\n- ");
    (s, sel) = apply_enter(&s, sel.head, false, default.clone());
    assert_eq!(s, "- L1\n  - L2\n    - L3\n\n");
    assert_visible_top_empty_caret(&s, sel, "3-level-ul-step-out");

    // 2. 嵌套中段空项按 Enter 严格按 Typora upStream 解包为父项可见空子段，并重排下方有序兄弟从 1. 起算；
    //    一步退一级仍走 Shift+Tab（FormatCmd::Outdent）。
    let mid_nested = "1. P\n   1. A\n   2. \n   3. B\n2. Q";
    let (out, out_sel) = apply_enter(
        mid_nested,
        "1. P\n   1. A\n   2. ".len(),
        false,
        default.clone(),
    );
    assert_eq!(out, "1. P\n   1. A\n\n   \n\n   1. B\n2. Q");
    assert_eq!(out_sel, Selection::caret("1. P\n   1. A\n\n   ".len()));

    let (st_out, st_sel) = apply_fmt(
        mid_nested,
        Selection::caret("1. P\n   1. A\n   2. ".len()),
        FormatCmd::Outdent,
        default.clone(),
    );
    assert_eq!(st_out, "1. P\n   1. A\n2. \n   1. B\n3. Q");
    assert_eq!(st_sel, Selection::caret("1. P\n   1. A\n2. ".len()));

    // 3. 一级空项下方挂有嵌套子项时按 Enter 退出：同步将子项提升一级，绝不残留 4+ 空格变代码块
    let with_children = "1. A\n2. \n   - child\n     - grand\n3. B";
    let (lifted, lift_sel) = apply_enter(with_children, "1. A\n2. ".len(), false, default.clone());
    assert_eq!(lifted, "1. A\n\n\n- child\n  - grand\n1. B");
    assert_visible_top_empty_caret(&lifted, lift_sel, "level1-empty-with-children-lift");
    let md = Markdown::parse(&lifted);
    assert!(md.code_blocks.is_empty(), "子项提升后绝不可误成缩进代码块");
    assert_eq!(md.item_depth(lifted.find("- child").unwrap()), 1);
    assert_eq!(md.item_depth(lifted.find("- grand").unwrap()), 2);

    // 4. 一级空项下方挂有序子项时提升并顺延重排后续一级有序项
    let ol_children = "1. A\n2. \n   1. sub\n3. B";
    let (ol_lifted, ol_sel) = apply_enter(ol_children, "1. A\n2. ".len(), false, default);
    assert_eq!(ol_lifted, "1. A\n\n\n1. sub\n2. B");
    assert_visible_top_empty_caret(&ol_lifted, ol_sel, "level1-empty-with-ol-child-lift");
}

#[test]
fn backspace_and_forward_delete_matrix() {
    let default = EditOptions::default();

    // 1. 非空非首项两步法 Backspace（对标 Typora tryConvertListItemToUpperParagraph）：
    //    第 1 次转为前驱项松散子段落并重排后续有序项，第 2 次一步并入上行行尾
    let (s1, sel1) = apply_bs("1. A\n2. B\n3. C", "1. A\n2. ".len(), default.clone());
    assert_eq!(s1, "1. A\n\n   B\n2. C");
    assert_eq!(sel1, Selection::caret("1. A\n\n   ".len()));
    let (s2, sel2) = apply_bs(&s1, sel1.head, default.clone());
    assert_eq!(s2, "1. AB\n2. C");
    assert_eq!(sel2, Selection::caret("1. A".len()));

    // 松散续段行首退格同样一步合并
    let (loose_bs, loose_sel) = apply_bs("1. A\n\n   B", "1. A\n\n   ".len(), default.clone());
    assert_eq!(loose_bs, "1. AB");
    assert_eq!(loose_sel, Selection::caret("1. A".len()));

    // 2. 任务项三步退化（先剥离 [ ] / [x]，再转前驱子段，再合并）
    let (t1, tsel1) = apply_bs("- a\n- [x] b", "- a\n- [x] ".len(), default.clone());
    assert_eq!(t1, "- a\n- b");
    assert_eq!(tsel1, Selection::caret("- a\n- ".len()));
    let (t2, tsel2) = apply_bs(&t1, tsel1.head, default.clone());
    assert_eq!(t2, "- a\n\n  b");
    let (t3, tsel3) = apply_bs(&t2, tsel2.head, default.clone());
    assert_eq!(t3, "- ab");
    assert_eq!(tsel3, Selection::caret("- a".len()));

    // 3. 顶层空首项退格保持可见空段不变量（同时提升子项与重排有序兄弟）
    for (src, caret, expected, expected_caret, label) in [
        ("- ", 2, "", 0, "bs-sole-ul"),
        ("- \n- b", 2, "\n\n- b", 0, "bs-first-ul-before-sibling"),
        ("1. \n2. b", 3, "\n\n1. b", 0, "bs-first-ol-renumber"),
        ("- \n  - sub", 2, "\n\n- sub", 0, "bs-first-ul-lift-child"),
        ("前段\n\n- ", "前段\n\n- ".len(), "前段\n\n", "前段\n\n".len(), "bs-after-para"),
    ] {
        let (out, sel) = apply_bs(src, caret, default.clone());
        assert_eq!(out, expected, "[{label}] 源码不符");
        assert_eq!(sel, Selection::caret(expected_caret), "[{label}] 光标不符");
        assert_visible_top_empty_caret(&out, sel, label);
    }

    // 4. 项尾 Delete 合并带嵌套子项的下一项：同步提升子项杜绝 ≥4 空格误变代码块，并重排有序兄弟
    let (d1, dsel1) = apply_del("1. a\n   1. b\n      - c", "1. a".len(), default.clone());
    assert_eq!(d1, "1. ab\n   - c");
    assert_eq!(dsel1, Selection::caret("1. a".len()));
    let md1 = Markdown::parse(&d1);
    assert!(md1.code_blocks.is_empty());
    assert_eq!(md1.item_depth(d1.find("- c").unwrap()), 2);

    let (d2, _) = apply_del("段落\n\n10. a\n    - b", "段落".len(), default.clone());
    assert_eq!(d2, "段落a\n- b");
    assert!(Markdown::parse(&d2).code_blocks.is_empty());

    let (d3, _) = apply_del("1. a\n2. b\n   - c\n3. d", "1. a".len(), default.clone());
    assert_eq!(d3, "1. ab\n   - c\n2. d");

    let (d4, _) = apply_del("- a\n- [x] b", "- a".len(), default);
    assert_eq!(d4, "- ab");
}

#[test]
fn shift_enter_and_ctrl_enter_in_place_split() {
    let default = EditOptions::default();

    // 1. Shift+Enter 续行后按 Enter 创建同级下一项（有序/无序/任务/引用）
    let (se, se_sel) = apply_enter("1. A\n2. B", "1. A".len(), true, default.clone());
    assert_eq!(se, "1. A\n   \n2. B");
    let (next_ol, _) = apply_enter(&se, se_sel.head, false, default.clone());
    assert_eq!(next_ol, "1. A\n2. \n3. B");

    // 2. 列表内 Ctrl+Enter（InsertParagraphAfter）严格对标 Typora getClosetBlock()：
    // 在当前列表项内插入可见缩进空子段落，保留子项与有序编号不跳出列表。
    for (src, probe, expected, expected_caret, label) in [
        ("1. A\n2. B\n3. C", "A", "1. A\n\n   \n\n2. B\n3. C", "1. A\n\n   ".len(), "ctrl-enter-ol-first"),
        ("1. A\n2. B\n3. C", "B", "1. A\n2. B\n\n   \n\n3. C", "1. A\n2. B\n\n   ".len(), "ctrl-enter-ol-mid"),
        ("1. A\n2. B\n3. C", "C", "1. A\n2. B\n3. C\n\n   ", "1. A\n2. B\n3. C\n\n   ".len(), "ctrl-enter-ol-last"),
        ("1. A\n   cont\n2. B", "A", "1. A\n   cont\n\n   \n\n2. B", "1. A\n   cont\n\n   ".len(), "ctrl-enter-keeps-own-cont"),
        ("1. A\n   - sub\n2. B", "A", "1. A\n\n   \n\n   - sub\n2. B", "1. A\n\n   ".len(), "ctrl-enter-keeps-child"),
        ("- L1\n  - L2\n    - L3\n- Next", "L2", "- L1\n  - L2\n\n    \n\n    - L3\n- Next", "- L1\n  - L2\n\n    ".len(), "ctrl-enter-from-nested"),
    ] {
        let caret = src.find(probe).unwrap();
        let (out, sel) = apply_fmt(
            src,
            Selection::caret(caret),
            FormatCmd::InsertParagraphAfter,
            default.clone(),
        );
        assert_eq!(out, expected, "[{label}] 源码不符");
        assert_eq!(sel, Selection::caret(expected_caret), "[{label}] 光标不符");
        let doc = pumice_core::Document::new(&out);
        let line = doc.line_at(sel.head);
        assert!(
            !pumice_core::blocks::is_live_separator_blank_line(
                |l| doc.is_blank_line(l),
                line,
                doc.line_count(),
            ),
            "[{label}] 光标不应落在隐藏分隔空行"
        );
        assert!(Markdown::parse(&out).code_blocks.is_empty(), "[{label}] 不应产生缩进代码块");
    }

    // 3. 引用内列表 Ctrl+Enter 在当前项内插入缩进空子段（保持引用与列表层级）
    let q_ol = "> 1. A\n> 2. B";
    let (q_out, q_sel) = apply_fmt(
        q_ol,
        Selection::caret(q_ol.find('A').unwrap()),
        FormatCmd::InsertParagraphAfter,
        default,
    );
    assert_eq!(q_out, "> 1. A\n>\n>    \n>\n> 2. B");
    assert_eq!(q_sel, Selection::caret("> 1. A\n>\n>    ".len()));
}

#[test]
fn tab_and_shift_tab_matrix() {
    let default = EditOptions::default();

    // 1. 一级末项 Shift+Tab：补齐 \n\n 段落分隔（细粒度缩进/子项提升/中段重排由 list 单测覆盖）
    let last_ul = "- A\n- B";
    let (out_last, _) = apply_fmt(
        last_ul,
        Selection::caret(last_ul.find('B').unwrap()),
        FormatCmd::Outdent,
        default.clone(),
    );
    assert_eq!(out_last, "- A\n\nB");

    // 2. 一级空项 Shift+Tab 维护可见空段不变量
    let (emp_eof, emp_sel) = apply_fmt("- A\n- ", Selection::caret(6), FormatCmd::Outdent, default.clone());
    assert_eq!(emp_eof, "- A\n\n");
    assert_visible_top_empty_caret(&emp_eof, emp_sel, "shift-tab-level1-empty-eof");

    let (emp_mid, emp_mid_sel) = apply_fmt(
        "1. A\n2. \n3. B",
        Selection::caret("1. A\n2. ".len()),
        FormatCmd::Outdent,
        default.clone(),
    );
    assert_eq!(emp_mid, "1. A\n\n\n1. B");
    assert_visible_top_empty_caret(&emp_mid, emp_mid_sel, "shift-tab-level1-empty-mid");

    // 3. 引用内一级项 Shift+Tab 补齐引用层段落分隔并重置下方有序列表
    let q_mid = "> 1. A\n> 2. B\n> 3. C";
    let (q_out, _) = apply_fmt(
        q_mid,
        Selection::caret(q_mid.find('B').unwrap()),
        FormatCmd::Outdent,
        default,
    );
    assert_eq!(q_out, "> 1. A\n>\n> B\n>\n> 1. C");
}

#[test]
fn quoted_list_and_pure_quote_layered_exit_matrix() {
    let default = EditOptions::default();

    // 1. 单层引用内列表连按 3 次 Enter：续写空列表项 -> 退出列表至引用内可见空段 -> 退出引用至顶层可见空段
    let (q1, s1) = apply_enter("> - a", "> - a".len(), false, default.clone());
    assert_eq!(q1, "> - a\n> - ");
    let (q2, s2) = apply_enter(&q1, s1.head, false, default.clone());
    assert_eq!(q2, "> - a\n>\n> ");
    assert_eq!(s2, Selection::caret(q2.len()));
    assert_visible_quote_empty_caret(&q2, s2, 1, "quote-list-exit-to-quote-empty");

    let (q3, s3) = apply_enter(&q2, s2.head, false, default.clone());
    assert_eq!(q3, "> - a\n\n");
    assert_eq!(s3, Selection::caret(q3.len()));
    assert_visible_top_empty_caret(&q3, s3, "quote-list-exit-to-top-empty");

    // 2. 引用内有序列表中段拆段 + Backspace / Delete 往返合并重排
    let q_mid = "> 1. a\n> 2. \n> 3. b";
    let (qm_split, qm_sel) = apply_enter(q_mid, "> 1. a\n> 2. ".len(), false, default.clone());
    assert_eq!(qm_split, "> 1. a\n>\n> \n> 1. b");
    assert_eq!(qm_sel, Selection::caret("> 1. a\n>\n> ".len()));
    assert_visible_quote_empty_caret(&qm_split, qm_sel, 1, "quote-ol-mid-split");

    let (qm_bs, qm_bs_sel) = apply_bs(&qm_split, qm_sel.head, default.clone());
    assert_eq!(qm_bs, "> 1. a\n> 2. b");
    assert_eq!(qm_bs_sel, Selection::caret("> 1. a".len()));

    let (qm_del, qm_del_sel) = apply_del(&qm_split, qm_sel.head, default.clone());
    assert_eq!(qm_del, "> 1. a\n> 2. b");
    assert_eq!(qm_del_sel, Selection::caret("> 1. a\n> 2. ".len()));

    // 3. 双层嵌套引用列表逐层退出：L2 引用列表 -> L2 空段 -> L1 空段 -> 顶层空段
    let (d1, ds1) = apply_enter("> > - a\n> > - ", "> > - a\n> > - ".len(), false, default.clone());
    assert_eq!(d1, "> > - a\n> >\n> > ");
    assert_visible_quote_empty_caret(&d1, ds1, 2, "nested-quote-exit-l2");

    let (d2, ds2) = apply_enter(&d1, ds1.head, false, default.clone());
    assert_eq!(d2, "> > - a\n>\n> ");
    assert_visible_quote_empty_caret(&d2, ds2, 1, "nested-quote-exit-l1");

    let (d3, ds3) = apply_enter(&d2, ds2.head, false, default.clone());
    assert_eq!(d3, "> > - a\n\n");
    assert_visible_top_empty_caret(&d3, ds3, "nested-quote-exit-top");

    // 4. 纯引用块中段退出保持顶层可见空段
    let mid_quote = "> a\n>\n> \n\n后文";
    let (mq_out, mq_sel) = apply_enter(mid_quote, "> a\n>\n> ".len(), false, default.clone());
    assert_eq!(mq_out, "> a\n\n\n后文");
    assert_eq!(mq_sel, Selection::caret("> a\n\n".len()));
    assert_visible_top_empty_caret(&mq_out, mq_sel, "pure-quote-mid-exit");

    // 5. 纯空引用行 Backspace 回到上一引用行尾，绝不残留隐藏文末空行
    let (qb1, qb1_sel) = apply_bs("> a\n>\n> ", "> a\n>\n> ".len(), default.clone());
    assert_eq!(qb1, "> a");
    assert_eq!(qb1_sel, Selection::caret("> a".len()));

    let (qb2, qb2_sel) = apply_bs("> a\n>\n> \n> b", "> a\n>\n> ".len(), default);
    assert_eq!(qb2, "> a\n>\n> b");
    assert_eq!(qb2_sel, Selection::caret("> a".len()));
}

#[test]
fn list_format_toggle_loose_child_sync_and_cancel() {
    let default = EditOptions::default();

    // 1. 松散列表识别连续范围（跨单空行），遇可见空段（\n\n\n\n）正确断开
    let loose = "- a\n\n- b\n\n- c";
    let (loose_ol, _) = apply_fmt(
        loose,
        Selection::caret(loose.find('b').unwrap()),
        FormatCmd::OrderedList,
        default.clone(),
    );
    assert_eq!(loose_ol, "1. a\n\n2. b\n\n3. c");

    let split_ul = "- a\n\n\n\n- b";
    let (upper_ol, _) = apply_fmt(
        split_ul,
        Selection::caret(2),
        FormatCmd::OrderedList,
        default.clone(),
    );
    assert_eq!(upper_ol, "1. a\n\n\n\n- b");

    // 2. 无序 <-> 有序互转按新父项内容列同步平移子项与孙子项缩进（含末项带子项与 9->10 进位）
    let nested_ul = "- A\n  - sub\n    - grand\n- B\n  - tail";
    let (as_ol, _) = apply_fmt(
        nested_ul,
        Selection::caret(2),
        FormatCmd::OrderedList,
        default.clone(),
    );
    assert_eq!(as_ol, "1. A\n   - sub\n     - grand\n2. B\n   - tail");
    let md_ol = Markdown::parse(&as_ol);
    assert_eq!(md_ol.item_depth(as_ol.find("- sub").unwrap()), 2);
    assert_eq!(md_ol.item_depth(as_ol.find("- grand").unwrap()), 3);
    assert_eq!(md_ol.item_depth(as_ol.find("- tail").unwrap()), 2);

    let (back_ul, _) = apply_fmt(
        &as_ol,
        Selection::caret(3),
        FormatCmd::UnorderedList,
        default.clone(),
    );
    assert_eq!(back_ul, nested_ul);

    // 10 项列表无序转有序：第 10 项标记宽度 4，子项自动同步补齐到 4 空格保持二级嵌套
    let mut ten = String::new();
    for i in 1..=10 {
        if i > 1 {
            ten.push('\n');
        }
        ten.push_str(&format!("- item {i}"));
    }
    ten.push_str("\n  - sub10");
    let (ten_ol, _) = apply_fmt(&ten, Selection::caret(2), FormatCmd::OrderedList, default.clone());
    assert!(ten_ol.ends_with("10. item 10\n    - sub10"), "第 10 项子项应同步为 4 空格: {ten_ol}");
    assert_eq!(Markdown::parse(&ten_ol).item_depth(ten_ol.find("- sub10").unwrap()), 2);

    // 3. 取消列表：各项拆为独立段落（\n\n），提升嵌套子项，并保障空项可见
    let (cancelled, _) = apply_fmt(
        "- A\n  - sub\n- B",
        Selection::caret(2),
        FormatCmd::UnorderedList,
        default.clone(),
    );
    assert_eq!(cancelled, "A\n\n- sub\n\nB");
    assert!(Markdown::parse(&cancelled).code_blocks.is_empty());

    // 取消单行空列表项（位于其他块前）：保持可见空段不变量
    let (cancel_empty, ce_sel) = apply_fmt(
        "- \n\n后文",
        Selection::caret(2),
        FormatCmd::UnorderedList,
        default.clone(),
    );
    assert_eq!(cancel_empty, "\n\n后文");
    assert_eq!(ce_sel, Selection::caret(0));
    assert_visible_top_empty_caret(&cancel_empty, ce_sel, "cancel-empty-ul-before-para");

    // 引用内列表取消：使用引用层段落分隔 \n>\n
    let (cancel_q, _) = apply_fmt(
        "> - A\n> - B",
        Selection::caret(4),
        FormatCmd::UnorderedList,
        default,
    );
    assert_eq!(cancel_q, "> A\n>\n> B");
}

#[test]
fn cancelling_list_items_preserves_intervening_blocks_and_quote_boundaries() {
    for (src, expected) in [
        (
            "- 甲\r\n\r\n```\r\n保留\r\n```\r\n\r\n- 乙",
            "甲\r\n\r\n```\r\n保留\r\n```\r\n\r\n乙",
        ),
        (
            "> - 甲\n>\n> ```\n> 保留\n> ```\n>\n> - 乙",
            "> 甲\n>\n> ```\n> 保留\n> ```\n>\n> 乙",
        ),
        ("> - 甲\n\n> - 乙", "> 甲\n\n> 乙"),
        ("> - \n\n> - ", "> \n\n> "),
    ] {
        let (out, _) = apply_fmt(
            src,
            Selection {
                anchor: 0,
                head: src.len(),
            },
            FormatCmd::UnorderedList,
            EditOptions::default(),
        );
        assert_eq!(out, expected);
    }
}

#[test]
fn cancelling_list_item_preserves_independent_ordered_list_numbers() {
    let (out, _) = apply_fmt(
        "- first\n\n\n\n7. keep\n8. keep",
        Selection::caret(3),
        FormatCmd::UnorderedList,
        EditOptions::default(),
    );
    assert_eq!(out, "first\n\n\n\n7. keep\n8. keep");

    // 同类型列表也以可见空段为界，保留下方独立的起始编号。
    let (out, _) = apply_fmt(
        "1. first\n\n\n\n7. keep\n8. keep",
        Selection::caret(4),
        FormatCmd::OrderedList,
        EditOptions::default(),
    );
    assert_eq!(out, "first\n\n\n\n7. keep\n8. keep");
}

#[test]
fn live_ordered_numbers_restart_at_visible_top_level_or_quote_gap() {
    for (src, caret) in [("1. a\n2. \n3. b", 8), ("> 1. a\n> 2. \n> 3. b", 12)] {
        let (out, _) = apply_enter(src, caret, false, EditOptions::default());
        let md = Markdown::parse(&out);
        assert_eq!(
            md.item_marks.iter().map(|item| item.number).collect::<Vec<_>>(),
            [Some(1), Some(1)]
        );
    }

    // 隐藏分隔行不打断同一个有序列表的显示编号。
    for src in ["1. a\n\n7. b", "> 1. a\n>\n> 7. b"] {
        let md = Markdown::parse(src);
        assert_eq!(
            md.item_marks.iter().map(|item| item.number).collect::<Vec<_>>(),
            [Some(1), Some(2)]
        );
    }
}

#[test]
fn quote_empty_paragraph_parity_survives_chunking_a_long_separator_run() {
    let separator_count = 4096;
    let text = format!("> 甲\n{}> 乙", ">\n".repeat(separator_count));
    let md = Markdown::parse(&text);
    let tree = BlockTree::build(&text, &md);
    let empty_lines = tree
        .items
        .iter()
        .flat_map(|chunk| &chunk.children)
        .filter(|child| child.kind == TopBlockKind::Empty)
        .map(|child| child.first_line);

    // 分片边界不改变空引用段的线性 k-1 可见性（隐藏第 1 行分隔 `line 1`，2..=separator_count 均可见）。
    assert!(empty_lines.eq(2..=separator_count));
}

#[test]
fn typora_list_subparagraphs_ctrl_enter_and_empty_subpara_visibility() {
    use pumice_core::{EnterMode, blocks::LIST_ITEM_GAP, plan_enter_mode};

    let default = EditOptions::default();
    let apply_ctrl = |src: &str, caret: usize| -> (String, Selection) {
        let md = Markdown::parse(src);
        let plan = plan_enter_mode(src, Selection::caret(caret), &md, EnterMode::Ctrl, default.clone());
        let mut out = src.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection)
    };

    // 1. Ctrl+Enter 在列表项内新建子段落（不跳出列表），第 2+ 非空子段 Enter 继续建子段，空子段 Enter 升同级项。
    let (s1, sel1) = apply_ctrl("- a", 3);
    assert_eq!(s1, "- a\n\n  ");
    assert_eq!(sel1, Selection::caret(s1.len()));

    // 输入第二段文字后按 Enter -> 创建第 3 个子段落（留在项内）
    let mut s2 = s1.clone();
    s2.insert_str(sel1.head, "p2");
    let (s3, sel3) = apply_enter(&s2, s2.len(), false, default.clone());
    assert_eq!(s3, "- a\n\n  p2\n\n  ");
    assert_eq!(sel3, Selection::caret(s3.len()));

    // 在空第 3 子段落按 Enter -> 提升为同级新列表项 `- `
    let (s4, sel4) = apply_enter(&s3, sel3.head, false, default.clone());
    assert_eq!(s4, "- a\n\n  p2\n- ");
    assert_eq!(sel4, Selection::caret(s4.len()));

    // 2. Ctrl+Enter 行中拆分、列表中段与带子列表场景均保持可见空子段且不拆裂 List。
    let (mid_split, mid_sel) = apply_ctrl("- hello world", "- hello ".len());
    assert_eq!(mid_split, "- hello \n\n  world");
    assert_eq!(mid_sel, Selection::caret("- hello \n\n  ".len()));

    let (before_sib, bs_sel) = apply_ctrl("- a\n- b", 3);
    assert_eq!(before_sib, "- a\n\n  \n\n- b");
    assert_eq!(bs_sel, Selection::caret("- a\n\n  ".len()));
    let md_sib = Markdown::parse(&before_sib);
    let tree_sib = BlockTree::build(&before_sib, &md_sib);
    assert_eq!(tree_sib.items.len(), 1, "含缩进空子段的列表不得被拆为两段: {tree_sib:#?}");
    assert_eq!(tree_sib.items[0].children.len(), 2);
    let empty_sub = tree_sib.items[0].children[0]
        .children
        .iter()
        .find(|c| c.kind == TopBlockKind::Empty && c.first_line == 2)
        .expect("列表项尾部应挂载可见 Empty 子段");
    assert_eq!(empty_sub.gap_before, LIST_ITEM_GAP);

    // 项中带嵌套子列表 `- p\n\n  \n\n  - c2` 同样不断裂且可见。
    let (mid_child, mc_sel) = apply_ctrl("- p\n  - c2", 3);
    assert_eq!(mid_child, "- p\n\n  \n\n  - c2");
    assert_eq!(mc_sel, Selection::caret("- p\n\n  ".len()));
    let tree_mc = BlockTree::build(&mid_child, &Markdown::parse(&mid_child));
    assert_eq!(tree_mc.items.len(), 1);
    let item_children = &tree_mc.items[0].children[0].children;
    assert_eq!(item_children.len(), 3);
    assert_eq!(item_children[1].kind, TopBlockKind::Empty);
    assert_eq!(item_children[1].first_line, 2);
    assert_eq!(item_children[1].gap_before, LIST_ITEM_GAP);

    // 3. 有序列表内空子段按 Enter 升为同级有序项并自动顺延重排后续兄弟。
    let (ol_sub, ol_sel) = apply_ctrl("1. a\n2. b", 4);
    assert_eq!(ol_sub, "1. a\n\n   \n\n2. b");
    let (ol_prom, ol_prom_sel) = apply_enter(&ol_sub, ol_sel.head, false, default.clone());
    assert_eq!(ol_prom, "1. a\n2. \n3. b");
    assert_eq!(ol_prom_sel, Selection::caret("1. a\n2. ".len()));

    // 4. 引用内列表 Ctrl+Enter 与空子段升级。
    let (ql_sub, ql_sel) = apply_ctrl("> - a", "> - a".len());
    assert_eq!(ql_sub, "> - a\n>\n>   ");
    assert_eq!(ql_sel, Selection::caret(ql_sub.len()));
    let (ql_prom, _) = apply_enter(&ql_sub, ql_sel.head, false, default);
    assert_eq!(ql_prom, "> - a\n> - ");
}

#[test]
fn typora_nested_backspace_v_w_upstream_and_empty_delete_matrix() {
    let default = EditOptions::default();

    // 1. 嵌套首子项（非空 & 空）两步 Backspace：先解包为父项子段，再合并回父项行尾。
    let (nf1, nf_sel1) = apply_bs("- p\n  - c1\n  - c2", "- p\n  - ".len(), default.clone());
    assert_eq!(nf1, "- p\n\n  c1\n  - c2");
    assert_eq!(nf_sel1, Selection::caret("- p\n\n  ".len()));
    let (nf2, nf_sel2) = apply_bs(&nf1, nf_sel1.head, default.clone());
    assert_eq!(nf2, "- pc1\n  - c2");
    assert_eq!(nf_sel2, Selection::caret("- p".len()));

    let (ne1, ne_sel1) = apply_bs("- p\n  - \n  - c2", "- p\n  - ".len(), default.clone());
    assert_eq!(ne1, "- p\n\n  \n\n  - c2");
    assert_eq!(ne_sel1, Selection::caret("- p\n\n  ".len()));
    let (ne2, ne_sel2) = apply_bs(&ne1, ne_sel1.head, default.clone());
    assert_eq!(ne2, "- p\n  - c2");
    assert_eq!(ne_sel2, Selection::caret("- p".len()));

    // 嵌套首子项带孙子项与有序兄弟：保护孙子项缩进并重排有序兄弟从 1. 起算。
    let (ng1, _) = apply_bs(
        "1. p\n   1. c1\n      - g1\n   2. c2",
        "1. p\n   1. ".len(),
        default.clone(),
    );
    assert_eq!(ng1, "1. p\n\n   c1\n   - g1\n   1. c2");
    assert!(Markdown::parse(&ng1).code_blocks.is_empty());

    // 2. 嵌套非首子项（空 & 非空）两步 Backspace（tryConvertListItemToUpperParagraph）。
    let (s1, ss1) = apply_bs("- p\n  - c1\n  - c2", "- p\n  - c1\n  - ".len(), default.clone());
    assert_eq!(s1, "- p\n  - c1\n\n    c2");
    assert_eq!(ss1, Selection::caret("- p\n  - c1\n\n    ".len()));
    let (s2, ss2) = apply_bs(&s1, ss1.head, default.clone());
    assert_eq!(s2, "- p\n  - c1c2");
    assert_eq!(ss2, Selection::caret("- p\n  - c1".len()));

    let (se1, ses1) = apply_bs("- p\n  - c1\n  - ", "- p\n  - c1\n  - ".len(), default.clone());
    assert_eq!(se1, "- p\n  - c1\n\n    ");
    assert_eq!(ses1, Selection::caret(se1.len()));
    let (se2, ses2) = apply_bs(&se1, ses1.head, default.clone());
    assert_eq!(se2, "- p\n  - c1");
    assert_eq!(ses2, Selection::caret(se2.len()));

    // 3. Typora `v()`：前驱同级兄弟为无子树空项时优先删上方空兄弟（优先级高于 W() 与 tryConvert）。
    let (v_ul, v_ul_sel) = apply_bs("- \n- b", "- \n- ".len(), default.clone());
    assert_eq!(v_ul, "- b");
    assert_eq!(v_ul_sel, Selection::caret("- ".len()));

    let (v_ol, v_ol_sel) = apply_bs("1. \n2. b\n3. c", "1. \n2. ".len(), default.clone());
    assert_eq!(v_ol, "1. b\n2. c");
    assert_eq!(v_ol_sel, Selection::caret("1. ".len()));

    let (v_task, v_task_sel) = apply_bs("- [ ] \n- [ ] b", "- [ ] \n- [ ] ".len(), default.clone());
    assert_eq!(v_task, "- [ ] b");
    assert_eq!(v_task_sel, Selection::caret("- [ ] ".len()));

    // 若前驱空兄弟带有子列表，则不视为叶节点空项，走常规 tryConvert。
    let (v_nonleaf, _) = apply_bs("- \n  - c\n- b", "- \n  - c\n- ".len(), default.clone());
    assert_eq!(v_nonleaf, "- \n  - c\n\n  b");

    // 4. Typora `k()`：空列表/任务项按 Delete 删除自身并跳至下一块正文起点，文末退化为段落。
    let (k1, ks1) = apply_del("- \n- b", 2, default.clone());
    assert_eq!(k1, "- b");
    assert_eq!(ks1, Selection::caret(2));

    let (k2, ks2) = apply_del("1. \n2. b\n3. c", 3, default.clone());
    assert_eq!(k2, "1. b\n2. c");
    assert_eq!(ks2, Selection::caret(3));

    let (k3, ks3) = apply_del("1. a\n2. \n3. c", "1. a\n2. ".len(), default.clone());
    assert_eq!(k3, "1. a\n2. c");
    assert_eq!(ks3, Selection::caret("1. a\n2. ".len()));

    let (k4, ks4) = apply_del("- \n  - child\n- b", 2, default.clone());
    assert_eq!(k4, "- child\n- b");
    assert_eq!(ks4, Selection::caret(2));

    let (k5, ks5) = apply_del("- [ ] \n- [ ] b", 6, default.clone());
    assert_eq!(k5, "- [ ] b");
    assert_eq!(ks5, Selection::caret(6));

    let (k_eof, ke_sel) = apply_del("- a\n- ", 6, default);
    assert_eq!(k_eof, "- a\n\n");
    assert_visible_top_empty_caret(&k_eof, ke_sel, "empty-item-delete-eof");
}

#[test]
fn typora_task_list_checked_split_and_blockquote_rules_and_alert_guard() {
    use pumice_core::{EnterMode, plan_enter_mode};

    let default = EditOptions::default();

    // 1. GFM 任务列表：行首上方未勾选/下方保留，行中继承原勾选态，行尾下方未勾选。
    let (t_start, _) = apply_enter("- [x] abc", 6, false, default.clone());
    assert_eq!(t_start, "- [ ] \n- [x] abc");

    let (t_mid_x, t_mid_sel) = apply_enter("- [x] abcd", "- [x] ab".len(), false, default.clone());
    assert_eq!(t_mid_x, "- [x] ab\n- [x] cd");
    assert_eq!(t_mid_sel, Selection::caret("- [x] ab\n- [x] ".len()));

    let (t_mid_u, _) = apply_enter("- [ ] abcd", "- [ ] ab".len(), false, default.clone());
    assert_eq!(t_mid_u, "- [ ] ab\n- [ ] cd");

    let (t_end, _) = apply_enter("- [x] abc", "- [x] abc".len(), false, default.clone());
    assert_eq!(t_end, "- [x] abc\n- [ ] ");

    // 空任务项按 Enter 直接走 upStream（嵌套变父项空子段，一级退出），不需先剥复选框。
    let (t_emp_nested, _) = apply_enter("- p\n  - [x] ", "- p\n  - [x] ".len(), false, default.clone());
    assert_eq!(t_emp_nested, "- p\n\n  ");

    // 2. 引用块 Backspace：仅首段首行解除一层 `>`（补前后分隔），第 2+ 段与软换行续行留在引用内合并。
    let (qb_first, qbf_sel) = apply_bs("> p1\n>\n> p2", 2, default.clone());
    assert_eq!(qb_first, "p1\n\n> p2");
    assert_eq!(qbf_sel, Selection::caret(0));

    let (qb_nested_first, _) = apply_bs("> > p1\n> >\n> > p2", 4, default.clone());
    assert_eq!(qb_nested_first, "> p1\n>\n> > p2");

    let (qb_second, qbs_sel) = apply_bs("> p1\n>\n> p2", "> p1\n>\n> ".len(), default.clone());
    assert_eq!(qb_second, "> p1p2");
    assert_eq!(qbs_sel, Selection::caret("> p1".len()));

    let (qb_soft, qbsft_sel) = apply_bs("> l1\n> l2", "> l1\n> ".len(), default.clone());
    assert_eq!(qb_soft, "> l1l2");
    assert_eq!(qbsft_sel, Selection::caret("> l1".len()));

    // 引用内跨隐藏 `>` 分隔行前向 Delete 一步合并。
    let (q_del, qd_sel) = apply_del("> p1\n>\n> p2", "> p1".len(), default.clone());
    assert_eq!(q_del, "> p1p2");
    assert_eq!(qd_sel, Selection::caret("> p1".len()));

    // 3. 引用内 Shift+Enter 产生的软换行空行 `> a\n> |` 按 Enter 建引用内新段，不再误退出引用；
    //    再按一次 Enter 才真正退出引用块。
    let (q_sb, q_sb_sel) = apply_enter("> a", 3, true, default.clone());
    assert_eq!(q_sb, "> a\n> ");
    let (q_new_p, q_new_sel) = apply_enter(&q_sb, q_sb_sel.head, false, default.clone());
    assert_eq!(q_new_p, "> a\n>\n> ");
    assert_eq!(q_new_sel, Selection::caret(q_new_p.len()));
    assert_visible_quote_empty_caret(&q_new_p, q_new_sel, 1, "quote-soft-break-enter-stays-inside");

    let (q_exit, q_exit_sel) = apply_enter(&q_new_p, q_new_sel.head, false, default.clone());
    assert_eq!(q_exit, "> a\n\n");
    assert_visible_top_empty_caret(&q_exit, q_exit_sel, "quote-empty-para-exits");

    // 引用软换行空行再按 Shift+Enter 同样干净拆段（无尾随空格分隔行）。
    let (q_sb2, _) = apply_enter(&q_sb, q_sb_sel.head, true, default.clone());
    assert_eq!(q_sb2, "> a\n>\n> ");

    // 4. 引用块内 Ctrl+Enter 新建引用内段落（不跳出引用块）。
    let md_q = Markdown::parse("> a");
    let q_ctrl = plan_enter_mode("> a", Selection::caret(3), &md_q, EnterMode::Ctrl, default.clone());
    let mut q_ctrl_out = String::from("> a");
    q_ctrl_out.replace_range(q_ctrl.range, &q_ctrl.replacement);
    assert_eq!(q_ctrl_out, "> a\n>\n> ");

    // 5. 引用块 Shift+Tab 按 Typora `T()` 剥离当前段一层 `>` 并补齐前后分隔空行。
    let multi_q = "> p1\n>\n> p2\n>\n> p3";
    let (st_q, _) = apply_fmt(
        multi_q,
        Selection::caret(multi_q.find("p2").unwrap()),
        FormatCmd::Outdent,
        default.clone(),
    );
    assert_eq!(st_q, "> p1\n\np2\n\n> p3");

    let nested_q = "> > p1\n> >\n> > p2\n> >\n> > p3";
    let (st_nq, _) = apply_fmt(
        nested_q,
        Selection::caret(nested_q.find("p2").unwrap()),
        FormatCmd::Outdent,
        default.clone(),
    );
    assert_eq!(st_nq, "> > p1\n>\n> p2\n>\n> > p3");

    // 6. GitHub Alerts 回归保护：首行 Enter 直接续写 `> `，正文首行 Backspace 不拼成 `> [!NOTE]body`。
    let (al_enter, _) = apply_enter("> [!NOTE]", "> [!NOTE]".len(), false, default.clone());
    assert_eq!(al_enter, "> [!NOTE]\n> ");

    let (al_bs, _) = apply_bs("> [!NOTE]\n> body", "> [!NOTE]\n> ".len(), default);
    assert!(!al_bs.contains("[!NOTE]body"), "Alert 标题行绝不可被正文退格黏连: {al_bs:?}");
}

#[test]
fn typora_selection_erase_and_container_multiline_paste_matrix() {
    use pumice_core::{plan_paste_in_prose_with, plan_selection_erase};

    let default = EditOptions::default();
    let erase_sel = |src: &str, a: usize, b: usize, insert: &str| -> (String, Selection) {
        let md = Markdown::parse(src);
        let sel = Selection { anchor: a, head: b };
        let plan = if insert.is_empty() {
            plan_erase_with(src, sel, &md, false, default.clone()).unwrap()
        } else {
            plan_selection_erase(src, sel, &md, default.clone(), insert).unwrap()
        };
        let mut out = src.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection)
    };

    // 1. 跨同级列表项删除与覆写：剥离尾项标记并重排有序编号。
    let s1 = "- abc\n- def";
    let (o1, c1) = erase_sel(s1, s1.find("bc").unwrap(), s1.find('f').unwrap(), "");
    assert_eq!(o1, "- af");
    assert_eq!(c1, Selection::caret(3));

    let (o1_ins, c1_ins) = erase_sel(s1, s1.find("bc").unwrap(), s1.find('f').unwrap(), "X");
    assert_eq!(o1_ins, "- aXf");
    assert_eq!(c1_ins, Selection::caret(4));

    let s2 = "1. abc\n2. def\n3. ghi";
    let (o2, _) = erase_sel(s2, s2.find("bc").unwrap(), s2.find('f').unwrap(), "");
    assert_eq!(o2, "1. af\n2. ghi");

    // 选区结束于续行行首时，删除已选换行并把续行正文合并到首行。
    for nl in ["\n", "\r\n"] {
        let prefix = format!("- ab{nl}  cd{nl}");
        let src = format!("{prefix}  ef{nl}- gh");
        assert_eq!(
            erase_sel(&src, 3, prefix.len(), ""),
            (format!("- aef{nl}- gh"), Selection::caret(3))
        );
        assert_eq!(
            erase_sel(&src, 3, prefix.len(), "X"),
            (format!("- aXef{nl}- gh"), Selection::caret(4))
        );
    }

    // 2. 框选删除含孙子项的子项：自动提升残余孙子项，杜绝产生 4 空格代码块。
    let s3 = "- a\n  - c1\n  - c2\n    - g1\n- b";
    let (o3, _) = erase_sel(s3, 3, s3.find("c2").unwrap() + 2, "");
    assert_eq!(o3, "- a\n  - g1\n- b");
    assert!(Markdown::parse(&o3).code_blocks.is_empty());

    let s4 = "para\n10. a\n    - b";
    let (o4, _) = erase_sel(s4, 4, s4.find("10. a").unwrap() + 5, "");
    assert_eq!(o4, "para\n- b");
    assert!(Markdown::parse(&o4).code_blocks.is_empty());

    // 3. 跨引用块多段删除：合并首尾留在引用块内，不残留孤立 `>`。
    let s5 = "> p1a\n>\n> p2b";
    let (o5, _) = erase_sel(s5, s5.find('a').unwrap(), s5.find('b').unwrap(), "");
    assert_eq!(o5, "> p1b");

    // 4. 容器感知多行粘贴：引用块内与列表项内多行普通文本及同类多行列表。
    let paste = |src: &str, at: usize, clip: &str| -> (String, Selection) {
        let plan = plan_paste_in_prose_with(src, Selection::caret(at), clip, true, default.clone());
        let mut out = src.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection)
    };

    let (pq, _) = paste("> ", 2, "line1\nline2\n\nline3");
    assert_eq!(pq, "> line1\n> line2\n>\n> line3");

    let (pl, _) = paste("- ", 2, "foo\nbar\n\nbaz");
    assert_eq!(pl, "- foo\n  bar\n\n  baz");

    let (pl_ul, _) = paste("- ", 2, "- x\n- y");
    assert_eq!(pl_ul, "- x\n- y");

    let (pl_ol, _) = paste("1. a\n2. \n3. c", "1. a\n2. ".len(), "1. x\n2. y");
    assert_eq!(pl_ol, "1. a\n2. x\n3. y\n4. c");

    // 从正文末尾粘贴时首条也是新增的同级项，原有后继项须继续顺延。
    let (pl_ol_tail, _) = paste("1. a\n2. b", "1. a".len(), "1. x\n2. y");
    assert_eq!(pl_ol_tail, "1. a\n2. x\n3. y\n4. b");
}
