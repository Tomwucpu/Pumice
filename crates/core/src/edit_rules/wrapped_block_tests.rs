//! 从实时解析到编辑计划再到重解析，检查隐藏包裹结构的删除行为。

use super::{EditOptions, EditPlan, plan_erase_with, plan_erase_word_with, plan_selection_erase};
use crate::{Markdown, MarkdownOptions, MathDelimiter, MathKind, Selection, Style};

fn live(text: &str, at: usize) -> Markdown {
    let line = text[..at].bytes().filter(|&byte| byte == b'\n').count();
    Markdown::parse_live(text, MarkdownOptions::all(), Some(line))
}

fn apply(text: &str, plan: EditPlan) -> (String, usize) {
    let mut output = text.to_owned();
    output.replace_range(plan.range, &plan.replacement);
    assert!(output.is_char_boundary(plan.selection.head), "{output:?}");
    let md = live(&output, plan.selection.head);
    assert!(md.pending_fences.is_empty(), "孤立围栏 {output:?}");
    assert!(
        md.code_blocks
            .iter()
            .all(|block| !block.fenced || block.close_line.is_some()),
        "{output:?}"
    );
    (output, plan.selection.head)
}

fn erase(text: &str, at: usize, forward: bool, word: bool) -> (String, usize) {
    let md = live(text, at);
    let plan = if word {
        plan_erase_word_with
    } else {
        plan_erase_with
    };
    apply(
        text,
        plan(
            text,
            Selection::caret(at),
            &md,
            forward,
            EditOptions::default(),
        )
        .unwrap(),
    )
}

fn selection_edit(text: &str, anchor: usize, head: usize, insertion: &str) -> (String, usize) {
    let md = live(text, head);
    let plan = plan_selection_erase(
        text,
        Selection { anchor, head },
        &md,
        EditOptions::default(),
        insertion,
    )
    .unwrap_or_else(|| panic!("未生成结构编辑计划 {anchor}..{head} {text:?}"));
    apply(text, plan)
}

fn assert_inline(text: &str) {
    let md = live(text, 0);
    assert_eq!(md.math.iter().filter(|span| span.kind == MathKind::Inline && span.delimiter != MathDelimiter::Bracket).count(), 1, "{text:?}");
    assert_eq!(
        md.inline_spans
            .iter()
            .filter(|span| span.kind == Style::Code)
            .count(),
        1,
        "{text:?}"
    );
    assert!(
        md.math
            .iter()
            .any(|span| &text[span.content.clone()] == "x"),
        "{text:?}"
    );
    assert!(
        md.inline_spans
            .iter()
            .any(|span| &text[span.content.clone()] == "代码"),
        "{text:?}"
    );
}

const INLINE: &str = "下段 `代码` 和 $x$";

// 标记符只用于定位可见正文的 UTF-8 字节偏移。
fn split_body(template: &str) -> (&str, &str) {
    template.split_once('¦').unwrap()
}

const BLOCKS: [&str; 9] = [
    "```rust\n¦\n```",
    "```mermaid\n¦\n```",
    "```math\n¦\n```",
    "$$\n¦\n$$",
    "\\[\n¦\n\\]",
    "\\[¦\\]",
    "---\n¦\n---",
    "<div>\n¦\n</div>",
    "<details open>\n<summary>标题</summary>\n\n¦\n\n</details>",
];

#[test]
fn all_wrappers_delete_in_two_steps_in_both_directions() {
    for template in BLOCKS {
        let (open, close) = split_body(template);
        for forward in [false, true] {
            for word in [false, true] {
                let text = format!("{open}字{close}\n\n{INLINE}");
                let start = open.len();
                let end = start + '字'.len_utf8();
                let edge = if forward { end } else { start };
                assert_eq!(erase(&text, edge, forward, word), (text.clone(), edge));

                let at = if forward { start } else { end };
                let (empty, at) = erase(&text, at, forward, word);
                assert_eq!(empty, format!("{open}{close}\n\n{INLINE}"));
                assert_inline(&empty);

                let (out, at) = erase(&empty, at, forward, word);
                assert_eq!(out, INLINE, "{template:?} {forward} {word}");
                assert_eq!(at, 0);
                assert_inline(&out);
            }
        }
    }
}

#[test]
fn selecting_all_visible_source_preserves_the_empty_wrappers() {
    for template in &BLOCKS[..7] {
        let (open, close) = split_body(template);
        let text = format!("{open}第一行\n末行{close}\n\n{INLINE}");
        let text = if *template == "\\[¦\\]" {
            text.replace("第一行\n末行", "第一行末行")
        } else {
            text
        };
        // 多行块的选区可以包含闭围栏前的换行。
        let body_end = text.find("末行").unwrap() + "末行".len();
        let selection_end = body_end + usize::from(close.starts_with('\n'));
        let (empty, caret) = selection_edit(&text, selection_end, open.len(), "");
        assert_eq!(empty, format!("{open}{close}\n\n{INLINE}"));
        assert_inline(&empty);
        assert_eq!(erase(&empty, caret, false, false).0, INLINE);
    }
}

#[test]
fn selecting_the_whole_document_can_remove_its_only_wrapper() {
    for template in BLOCKS {
        let (open, close) = split_body(template);
        let text = format!("{open}正文{close}");
        let md = Markdown::parse_live(&text, MarkdownOptions::all(), None);
        let selected = Selection {
            anchor: 0,
            head: text.len(),
        };
        let delete =
            plan_selection_erase(&text, selected, &md, EditOptions::default(), "").unwrap();
        assert_eq!(apply(&text, delete), (String::new(), 0), "{template:?}");
        let replace =
            plan_selection_erase(&text, selected, &md, EditOptions::default(), INLINE).unwrap();
        let (out, caret) = apply(&text, replace);
        assert_eq!(out, INLINE);
        assert_eq!(caret, INLINE.len());
        assert_inline(&out);
    }
}

#[test]
fn cross_block_full_body_selection_consumes_hidden_open_and_close() {
    for template in BLOCKS {
        let (open, close) = split_body(template);
        if template != BLOCKS[6] {
            let text = format!("上段\n\n{open}正文{close}\n\n{INLINE}");
            let end = text.find("正文").unwrap() + "正文".len();
            let (out, caret) = selection_edit(&text, 0, end, "");
            assert_eq!(out, INLINE, "{template:?}");
            assert_eq!(caret, 0);
            assert_inline(&out);
        }
        let text = format!("{open}正文{close}\n\n下段前缀{INLINE}");
        let start = text.find("正文").unwrap();
        let end = text.find(INLINE).unwrap();
        let (out, caret) = selection_edit(&text, end, start, "");
        assert_eq!(out, INLINE, "{template:?}");
        assert_eq!(caret, 0);
        assert_inline(&out);
    }
}

#[test]
fn cross_block_partial_selection_keeps_the_remaining_wrappers() {
    for template in BLOCKS.into_iter().filter(|template| *template != BLOCKS[6]) {
        let (open, close) = split_body(template);
        let text = format!("上段\n\n{open}前半后半{close}\n\n{INLINE}");
        let split = text.find("后半").unwrap();
        let (out, _) = selection_edit(&text, 0, split, "");
        assert_eq!(
            out,
            format!("{open}后半{close}\n\n{INLINE}"),
            "{template:?}"
        );
        assert_inline(&out);

        let end = text.find(INLINE).unwrap();
        let (out, _) = selection_edit(&text, split, end, "改");
        assert_eq!(
            out,
            format!("上段\n\n{open}前半改{close}\n\n{INLINE}"),
            "{template:?}"
        );
        assert_inline(&out);
    }

    let text = format!("```rust\n保留删除\n```\n\n$$\n删除保留\n$$\n\n{INLINE}");
    let start = text.find("删除").unwrap();
    let end = text.rfind("保留").unwrap();
    let (out, _) = selection_edit(&text, start, end, "");
    assert_eq!(
        out,
        format!("```rust\n保留\n```\n\n$$\n保留\n$$\n\n{INLINE}")
    );
    assert_inline(&out);

    let text = format!("---\n前半后半\n---\n\n{INLINE}");
    let (out, _) = selection_edit(
        &text,
        text.find("后半").unwrap(),
        text.find(INLINE).unwrap(),
        "",
    );
    assert_eq!(out, format!("---\n前半\n---\n\n{INLINE}"));
    assert_inline(&out);
}

#[test]
fn cross_block_selection_clears_empty_remainder_and_setext_underline() {
    for underline in ["===", "---"] {
        let text = format!("保留\n\n```\n正文\n```\n\n标题\n{underline}\n\n{INLINE}");
        let start = text.find("正文").unwrap();
        let end = text.find(underline).unwrap() - 1;
        let (out, _) = selection_edit(&text, start, end, "");
        assert_eq!(out, format!("保留\n\n{INLINE}"));
        assert_inline(&out);
    }

    let text = format!("上段\n\n$$\n   取走\n$$\n\n{INLINE}");
    let (out, _) = selection_edit(
        &text,
        text.find("取走").unwrap(),
        text.find(INLINE).unwrap(),
        "",
    );
    assert_eq!(out, format!("上段\n\n{INLINE}"));
    assert_inline(&out);
}

#[test]
fn adjacent_empty_wrappers_are_removed_and_nonempty_wrappers_are_protected() {
    for template in BLOCKS.into_iter().filter(|template| *template != BLOCKS[6]) {
        let (open, close) = split_body(template);
        let empty = format!("上段\n\n{open}{close}\n\n{INLINE}");
        for (forward, at) in [(true, "上段".len()), (false, empty.find(INLINE).unwrap())] {
            let (out, _) = erase(&empty, at, forward, false);
            assert_eq!(out, format!("上段\n\n{INLINE}"), "{template:?}");
            assert_inline(&out);
        }
        let text = format!("上段\n\n{open}正文{close}\n\n{INLINE}");
        let (out, _) = erase(&text, "上段".len(), true, false);
        assert_eq!(out, text, "{template:?}");
        assert_inline(&out);
        let (out, at) = erase(&text, text.find(INLINE).unwrap(), false, false);
        assert!(
            out.contains(&format!("{open}正文{close}")),
            "{template:?} {out:?}"
        );
        assert!(
            at <= out.rfind(close.trim_start()).unwrap_or(out.len()),
            "{template:?} {out:?}"
        );
        assert_inline(&out);
    }

    let empty_front_matter = format!("---\n\n---\n\n{INLINE}");
    let (out, caret) = erase(
        &empty_front_matter,
        empty_front_matter.find(INLINE).unwrap(),
        false,
        false,
    );
    assert_eq!(out, INLINE);
    assert_eq!(caret, 0);
    assert_inline(&out);
    let front_matter = format!("---\n标题: 示例\n---\n\n{INLINE}");
    let (out, caret) = erase(
        &front_matter,
        front_matter.find(INLINE).unwrap(),
        false,
        false,
    );
    assert_eq!(out, front_matter);
    assert_eq!(caret, "---\n标题: 示例".len());
}

#[test]
fn adjacent_html_media_is_not_treated_as_an_empty_wrapper() {
    let text = "上段\n\n<iframe src=\"document.html\"></iframe>\n\n下段";
    let inside = text.find("</iframe>").unwrap();
    assert_eq!(live(text, inside).html_blocks.len(), 1);
    assert_eq!(erase(text, "上段".len(), true, false).0, text);
    assert_eq!(
        erase(text, text.find("下段").unwrap(), false, false),
        (text.into(), inside)
    );
    assert_eq!(erase(text, inside, false, false).0, text);
}

#[test]
fn nested_code_and_display_math_preserve_container_prefixes() {
    for (open, close) in [("```", "```"), ("$$", "$$"), ("\\[", "\\]")] {
        for (prefix, continuation) in [("- ", "  "), ("> ", "> "), ("> - ", ">   ")] {
            let block = format!("{prefix}{open}\n{continuation}字\n{continuation}{close}");
            let start = block.find('字').unwrap();
            let md = live(&block, start);
            assert_eq!(md.code_blocks.len() + md.math.len(), 1, "{block:?}");
            let (empty, caret) = erase(&block, start, true, true);
            assert_eq!(empty, block.replace('字', ""));
            assert_eq!(erase(&empty, caret, false, false).0, prefix);
        }
    }
}

#[test]
fn full_block_deletion_handles_document_edges_and_extra_separators() {
    let block = "~~~rust\n\n~~~";
    for (before, after, expected) in [
        ("\n\n", "\n\n", ""),
        ("\n\n", "\n\n\n下段", "下段"),
        ("上段\n\n\n", "\n\n", "上段"),
        ("上段\n\n\n", "\n\n\n下段", "上段\n\n下段"),
    ] {
        let text = format!("{before}{block}{after}");
        let at = before.len() + "~~~rust\n".len();
        assert_eq!(erase(&text, at, false, false).0, expected);
    }
}

#[test]
fn linewise_selection_keeps_the_final_body_newline() {
    for template in &BLOCKS[..7] {
        if *template == "\\[¦\\]" {
            continue;
        }
        let (open, close) = split_body(template);
        let text = format!("{open}留一行\n剪掉{close}\n\n{INLINE}");
        let start = text.find("剪掉").unwrap();
        let end = start + "剪掉\n".len();
        let (out, _) = selection_edit(&text, end, start, "");
        assert_eq!(out, format!("{open}留一行{close}\n\n{INLINE}"));
        assert_inline(&out);
    }
}

#[test]
fn cross_table_and_wrapped_selection_preserves_both_partial_endpoints() {
    let leading =
        format!("```\n留取\n```\n\n| 表头 | 列 |\n| --- | --- |\n| 取留 | 内容 |\n\n{INLINE}");
    let trailing =
        format!("| 表头 | 列 |\n| --- | --- |\n| 留取 | 内容 |\n\n$$\n取留\n$$\n\n{INLINE}");
    for text in [leading, trailing] {
        let start = text.find('取').unwrap();
        let end = text.rfind("取留").unwrap() + '取'.len_utf8();
        for insert in ["", "替换"] {
            let (out, caret) = selection_edit(&text, start, end, insert);
            let md = live(&out, caret);
            assert_eq!(md.tables.len(), 1, "{out:?}");
            assert_eq!(
                md.code_blocks.len()
                    + md.math
                        .iter()
                        .filter(|m| m.kind == MathKind::Display)
                        .count(),
                1,
                "{out:?}"
            );
            assert_eq!(out.matches('留').count(), 2, "{out:?}");
            assert_eq!(out.matches('取').count(), 0, "{out:?}");
            assert_eq!(
                out.matches("替换").count(),
                usize::from(!insert.is_empty()),
                "{out:?}"
            );
            assert_inline(&out);
        }
    }
}

#[test]
fn wrapped_block_selection_keeps_crlf_and_utf8_coordinates() {
    let text = "甲\r\n\r\n\\[\r\n乙丙\r\n\\]\r\n\r\n丁";
    let start = text.find('丙').unwrap();
    let (out, _) = selection_edit(text, start, text.find('丁').unwrap(), "");
    assert_eq!(out, "甲\r\n\r\n\\[\r\n乙\r\n\\]\r\n\r\n丁");
}

#[test]
fn heading_below_wrapped_block_backspace_never_corrupts_closing_wrapper() {
    for template in BLOCKS {
        let (open, close) = split_body(template);
        for sep in ["\n\n", "\n"] {
            // CommonMark 规定 `</details>` 结束标签后须空行才能开启新 Markdown 块，单换行后行属于 HTML 块正文。
            if template == BLOCKS[8] && sep == "\n" {
                continue;
            }
            // 非空块下方 ATX 标题：光标在 `|# 标题`（expand_simple_block 展开态）时绝不把标题拼到闭合符后。
            let text = format!("{open}正文{close}{sep}# 标题文字\n\n{INLINE}");
            let heading_start = text.find("# 标题文字").unwrap();
            let body_end = open.len() + "正文".len();
            for word in [false, true] {
                let (out, caret) = erase(&text, heading_start, false, word);
                assert_eq!(out, text, "{template:?} sep={sep:?} word={word}");
                assert_eq!(caret, body_end, "{template:?} sep={sep:?} word={word}");
                assert_inline(&out);
            }
            // 光标在 `# |标题文字` 时优先剥离 `# `，不越级跳入上方块。
            let after_hash = heading_start + "# ".len();
            let (stripped, caret) = erase(&text, after_hash, false, false);
            assert_eq!(
                stripped,
                format!("{open}正文{close}{sep}标题文字\n\n{INLINE}"),
                "{template:?} sep={sep:?}"
            );
            assert_eq!(caret, heading_start);
            assert_inline(&stripped);

            // 空块下方 ATX 标题：`|# 标题` 退格一步删空块；`# |标题` 退格先剥 `# ` 再删空块。
            let empty = format!("{open}{close}{sep}# 标题文字\n\n{INLINE}");
            let empty_heading_start = empty.find("# 标题文字").unwrap();
            let (out, caret) = erase(&empty, empty_heading_start, false, false);
            assert_eq!(out, format!("# 标题文字\n\n{INLINE}"), "{template:?} sep={sep:?}");
            assert_eq!(caret, "# ".len());
            assert_inline(&out);

            let (step1, caret1) = erase(&empty, empty_heading_start + "# ".len(), false, false);
            assert_eq!(
                step1,
                format!("{open}{close}{sep}标题文字\n\n{INLINE}"),
                "{template:?} sep={sep:?}"
            );
            assert_eq!(caret1, empty_heading_start);
            let (step2, caret2) = erase(&step1, caret1, false, false);
            assert_eq!(step2, format!("标题文字\n\n{INLINE}"), "{template:?} sep={sep:?}");
            assert_eq!(caret2, 0);
            assert_inline(&step2);
        }
    }
}

#[test]
fn prefixed_blocks_below_wrapped_block_unwrap_before_touching_wrapper() {
    let block = "```rust\n正文\n```";
    let empty_block = "```rust\n\n```";

    // 任务项 → 列表项 → 普通段 → 才进入/删除上方块。
    let task = format!("{empty_block}\n\n- [ ] 任务");
    let at = task.find("任务").unwrap();
    let (s1, c1) = erase(&task, at, false, false);
    assert_eq!(s1, format!("{empty_block}\n\n- 任务"));
    let (s2, c2) = erase(&s1, c1, false, false);
    assert_eq!(s2, format!("{empty_block}\n\n任务"));
    let (s3, c3) = erase(&s2, c2, false, false);
    assert_eq!(s3, "任务");
    assert_eq!(c3, 0);

    // 引用块优先解包 `> `，不越过引用边界触碰上方顶层块。
    let quote = format!("{empty_block}\n\n> 引用");
    let (q1, qc1) = erase(&quote, quote.find("引用").unwrap(), false, false);
    assert_eq!(q1, format!("{empty_block}\n\n引用"));
    let (q2, _) = erase(&q1, qc1, false, false);
    assert_eq!(q2, "引用");

    // Setext 标题首行退格优先剥离下划线转为普通段。
    let setext = format!("{empty_block}\n\n标题\n===");
    let (h1, hc1) = erase(&setext, setext.find("标题").unwrap(), false, false);
    assert_eq!(h1, format!("{empty_block}\n\n标题"));
    let (h2, _) = erase(&h1, hc1, false, false);
    assert_eq!(h2, "标题");

    // 物理行首 `|- 项` / `|> 引用` 位于非空块下方时也绝不拼到闭合围栏后。
    for tail in ["- 列表项", "> 引用段"] {
        let text = format!("{block}\n\n{tail}");
        let start = text.find(tail).unwrap();
        let (out, caret) = erase(&text, start, false, false);
        assert_eq!(out, text);
        assert_eq!(caret, "```rust\n正文".len());
    }
}

#[test]
fn quoted_empty_line_and_quoted_heading_below_wrapped_block_stay_safe() {
    // 引用内空引用行紧邻引用内非空代码块下方：退格删空引用行并落入块末正文（绝不落到 `> ```|`）。
    let text = "> ```rust\n> 正文\n> ```\n>\n> ";
    let (out, caret) = erase(text, text.len(), false, false);
    assert_eq!(out, "> ```rust\n> 正文\n> ```");
    assert_eq!(caret, "> ```rust\n> 正文".len());

    // 引用内 `> |# 标题` 退格安全落入上方引用块正文；`> # |标题` 先剥 `# `。
    let quoted_h = "> ```rust\n> 正文\n> ```\n>\n> # 标题";
    let hash_pos = quoted_h.find("# 标题").unwrap();
    let (out, caret) = erase(quoted_h, hash_pos, false, false);
    assert_eq!(out, quoted_h);
    assert_eq!(caret, "> ```rust\n> 正文".len());

    let (stripped, _) = erase(quoted_h, hash_pos + "# ".len(), false, false);
    assert_eq!(stripped, "> ```rust\n> 正文\n> ```\n>\n> 标题");

    // 引用内前向 Delete 遇非空块保护，遇空块一步移除。
    let q_nonempty = "> 上段\n>\n> ```rust\n> 正文\n> ```";
    let (out, caret) = erase(q_nonempty, "> 上段".len(), true, false);
    assert_eq!(out, q_nonempty);
    assert_eq!(caret, "> 上段".len());

    let q_empty = "> 上段\n>\n> ```rust\n> \n> ```";
    let (out, _) = erase(q_empty, "> 上段".len(), true, false);
    assert_eq!(out, "> 上段");
}

#[test]
fn empty_paragraph_and_setext_heading_above_wrapped_block_forward_delete() {
    // 文首可见空段位于非空代码块上方：Delete 删除该空段并落入块内正文。
    let bof_blank = "\n\n```rust\n正文\n```";
    let (out, caret) = erase(bof_blank, 0, true, false);
    assert_eq!(out, "```rust\n正文\n```");
    assert_eq!(caret, "```rust\n".len());

    // 段间可见空段位于非空代码块上方：Delete 可正常消除空段，不再被锁死。
    let mid_blank = "上段\n\n\n```rust\n正文\n```";
    let blank_at = "上段\n\n".len();
    let (out, caret) = erase(mid_blank, blank_at, true, false);
    assert_eq!(out, "上段\n\n```rust\n正文\n```");
    assert_eq!(caret, "上段\n\n```rust\n".len());

    // Setext 标题行尾前向 Delete：绝不把 `===` 拼到标题后。
    let setext_nonempty = "标题\n===\n\n```rust\n正文\n```";
    let (out, caret) = erase(setext_nonempty, "标题".len(), true, false);
    assert_eq!(out, setext_nonempty);
    assert_eq!(caret, "标题".len());

    let setext_empty = "标题\n===\n\n```rust\n\n```";
    let (out, _) = erase(setext_empty, "标题".len(), true, false);
    assert_eq!(out, "标题\n===");
}

#[test]
fn selection_touching_wrapper_outer_edges_never_glues_text_to_fences() {
    for template in BLOCKS.into_iter().filter(|t| *t != BLOCKS[6]) {
        let (open, close) = split_body(template);
        // 1. 选区恰好止于块开围栏起点：绝不拼出 `# 标题```rust` / `# 标题$$`。
        let text = format!("# 标题文字\n\n{open}正文{close}\n\n{INLINE}");
        let cut_from = "# 标题".len();
        let block_start = text.find(open).unwrap();
        let md = Markdown::parse_live(&text, MarkdownOptions::all(), None);
        assert!(
            super::is_wrapped_block_boundary_selection(
                &text,
                Selection {
                    anchor: cut_from,
                    head: block_start,
                },
                &md
            ),
            "{template:?}"
        );
        let (out, caret) = selection_edit(&text, block_start, cut_from, "");
        assert_eq!(out, format!("# 标题\n\n{open}正文{close}\n\n{INLINE}"), "{template:?}");
        assert_eq!(caret, cut_from);
        assert_inline(&out);

        let (out_ins, caret_ins) = selection_edit(&text, block_start, cut_from, "新");
        assert_eq!(
            out_ins,
            format!("# 标题新\n\n{open}正文{close}\n\n{INLINE}"),
            "{template:?}"
        );
        assert_eq!(caret_ins, cut_from + "新".len());
        assert_inline(&out_ins);

        // 2. 选区恰好起于块闭围栏终点：绝不拼出 ```` ```文字 ```` / `$$文字`。
        let after_text = format!("{open}正文{close}\n\n# 标题文字\n\n{INLINE}");
        let block_end = open.len() + "正文".len() + close.len();
        let cut_to = after_text.find("文字").unwrap();
        let (out2, caret2) = selection_edit(&after_text, block_end, cut_to, "");
        assert_eq!(
            out2,
            format!("{open}正文{close}\n\n# 文字\n\n{INLINE}"),
            "{template:?}"
        );
        assert_eq!(caret2, block_end + "\n\n# ".len());
        assert_inline(&out2);
    }

    // 3. 选区恰好选中两个包裹块之间的间隔文本：删除后仍保留双换行，不把两块围栏黏连。
    let between = "```rust\n甲\n```\n\n中间文字\n\n```rust\n乙\n```";
    let left_end = "```rust\n甲\n```".len();
    let right_start = between.rfind("```rust").unwrap();
    let md = Markdown::parse_live(between, MarkdownOptions::all(), None);
    let plan = plan_selection_erase(
        between,
        Selection {
            anchor: left_end,
            head: right_start,
        },
        &md,
        EditOptions::default(),
        "",
    )
    .unwrap();
    let (out, caret) = apply(between, plan);
    assert_eq!(out, "```rust\n甲\n```\n\n```rust\n乙\n```");
    assert_eq!(caret, out.find('乙').unwrap());

    // 4. 从 `# |标题文字` 拖选跨入下方代码块删除：同步回收空 `# `，不残留孤立 `# ` 行。
    let atx_cross = "# 标题文字\n\n```rust\n甲乙\n```\n\n下段";
    let (out_half, _) = selection_edit(atx_cross, "# ".len(), atx_cross.find('乙').unwrap(), "");
    assert_eq!(out_half, "```rust\n乙\n```\n\n下段");
    let (out_full, _) = selection_edit(
        atx_cross,
        "# ".len(),
        atx_cross.find("甲乙").unwrap() + "甲乙".len(),
        "",
    );
    assert_eq!(out_full, "下段");
}

#[test]
fn delete_edge_block_caret_avoids_hidden_fences_and_setext_underline() {
    // 删除文首空 Front Matter 后，若下一块是代码块，光标落入代码块正文而非 0（隐藏开围栏）。
    let fm_before_code = "---\n\n---\n\n```rust\n正文\n```";
    let (out, caret) = erase(fm_before_code, "---\n".len(), false, false);
    assert_eq!(out, "```rust\n正文\n```");
    assert_eq!(caret, "```rust\n".len());

    // 删除文末空代码块后，若前一块是 Setext 标题，光标落到标题正文末尾而非隐藏 `===`。
    let code_after_setext = "标题\n===\n\n```rust\n\n```";
    let (out, caret) = erase(
        code_after_setext,
        code_after_setext.find("```rust\n").unwrap() + "```rust\n".len(),
        false,
        false,
    );
    assert_eq!(out, "标题\n===");
    assert_eq!(caret, "标题".len());

    // 删除文末空代码块后，若前一块是表格，光标落到末格正文末尾而非表格外 `|`。
    let code_after_table = "| 列 |\n| --- |\n| 格 |\n\n```rust\n\n```";
    let (out, caret) = erase(
        code_after_table,
        code_after_table.find("```rust\n").unwrap() + "```rust\n".len(),
        false,
        false,
    );
    assert_eq!(out, "| 列 |\n| --- |\n| 格 |");
    assert!(caret < out.len());
    assert_eq!(&out[caret - '格'.len_utf8()..caret], "格");
}

#[test]
fn details_without_blank_line_and_adjacent_html_roots_behave_consistently() {
    // `<summary>` 后紧跟正文无空行的 `<details>` 同样支持两步完整删除。
    let compact = "<details>\n<summary>标题</summary>\n字\n</details>\n\n下段";
    let at = compact.find('字').unwrap() + '字'.len_utf8();
    let (empty, caret) = erase(compact, at, false, false);
    assert_eq!(empty, "<details>\n<summary>标题</summary>\n\n</details>\n\n下段");
    let (out, _) = erase(&empty, caret, false, false);
    assert_eq!(out, "下段");

    // 相邻多根 HTML 块在单光标空块删除和右键 DeleteBlock 中按各自根节点独立删除。
    let multi_html = "<div></div>\n<div>乙</div>";
    let (out, _) = erase(multi_html, "<div>".len(), false, false);
    assert_eq!(out, "<div>乙</div>");
}
