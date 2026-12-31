//! 列表与引用的统一编辑核心引擎：
//!
//! - `model`: 单一规范行模型（引用/缩进/列表/任务复选框一等公民、CommonMark 列宽、`ListDoc`）；
//! - `visibility`: Live 模式可见空段不变量引擎（顶层 `\n\n` 与引用层 `>\n> `）；
//! - `renumber`: 松散列表感知的有序编号重排与进位子树缩进补偿；
//! - `indent`: `Tab` / `Shift+Tab` 缩进与一级项安全拆段反缩进；
//! - `ops`: 回车退出/拆段、引用退出、`Ctrl+Enter` 原地拆段、续行一步退格、跨空段收拢合并、带子项前向删除与格式切换。

mod indent;
mod model;
pub(crate) mod ops;
mod renumber;
mod visibility;

pub use indent::{
    dedent_line, dedent_line_with, indent_line, indent_line_with, indent_step, indent_step_with,
    plan_list_indent, plan_list_outdent,
};
pub use model::{
    Continuation, IndentOptions, IndentSize, LinePrefix, ListEdit, ListItemKind, TaskMarker,
    continuation, continuation_with, continuation_with_style, format_ol_prefix,
    format_quote_prefix, format_task_prefix, format_task_prefix_with, format_ul_prefix,
    format_ul_prefix_with, indent_columns_cm, indent_preview_text, is_pure_quote_blank_line,
    parse_prefix, parse_task_marker, quote_depth_of,
};
pub use renumber::{renumber, renumber_following};
pub use visibility::{
    is_live_hidden_quote_separator_line, is_quote_separator_visible_in_run,
    plan_exit_to_visible_empty_paragraph,
};

pub(crate) use model::{
    ListDoc, ListItemPosition, classify_list_item_position, indent_columns_cm_from,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Selection;
    use crate::markdown::{OrderedListStyle, UnorderedListStyle};

    #[test]
    fn parses_quote_indent_markers_and_first_class_task_checkbox() {
        let bullet = parse_prefix("- 甲").unwrap();
        assert_eq!(bullet.marker, "- ");
        assert_eq!(bullet.content, 2);
        assert!(!bullet.ordered);
        assert!(bullet.has_content);
        assert!(bullet.task.is_none());

        let ordered = parse_prefix("  12) 乙").unwrap();
        assert_eq!(ordered.indent, "  ");
        assert_eq!(ordered.marker, "12) ");
        assert!(ordered.ordered);
        assert_eq!(ordered.number, Some(12));
        assert_eq!(ordered.delimiter, ')');

        let quote = parse_prefix("> > - 丙").unwrap();
        assert_eq!(quote.quote, "> > ");
        assert_eq!(quote.marker, "- ");
        assert_eq!(quote.content, 6);
        assert_eq!(quote.quote_depth(), 2);

        let task = parse_prefix("- [x] 已完成").unwrap();
        assert_eq!(
            task.task,
            Some(TaskMarker {
                checked: true,
                has_trailing_space: true,
                byte_len: 4
            })
        );
        assert_eq!(task.body_start(), 6);
        assert!(!task.is_empty_item("- [x] 已完成"));

        let bare_task = parse_prefix("- [ ]").unwrap();
        assert_eq!(
            bare_task.task,
            Some(TaskMarker {
                checked: false,
                has_trailing_space: false,
                byte_len: 3
            })
        );
        assert!(bare_task.is_empty_item("- [ ]"));
        assert!(parse_prefix("- [ ]foo").unwrap().task.is_none());

        assert!(parse_prefix("普通段落").is_none());
        assert!(parse_prefix("    ").is_none());
    }

    #[test]
    fn continuation_keeps_level_and_bumps_ordered_number() {
        assert_eq!(
            continuation("- 甲"),
            Some(Continuation::Prefix("- ".into()))
        );
        assert_eq!(
            continuation("1. 甲"),
            Some(Continuation::Prefix("2. ".into()))
        );
        assert_eq!(
            continuation("> 9) 甲"),
            Some(Continuation::Prefix("> 10) ".into()))
        );
        assert_eq!(
            continuation("> - 甲"),
            Some(Continuation::Prefix("> - ".into()))
        );
    }

    #[test]
    fn empty_item_exits_list_but_keeps_quote() {
        assert_eq!(continuation("- "), Some(Continuation::Exit(String::new())));
        assert_eq!(continuation("1. "), Some(Continuation::Exit(String::new())));
        assert_eq!(
            continuation("- [ ] "),
            Some(Continuation::Exit(String::new()))
        );
        assert_eq!(
            continuation("> > "),
            Some(Continuation::Exit("> > ".into()))
        );
        assert_eq!(continuation("普通段落"), None);
    }

    #[test]
    fn indent_helpers_only_touch_list_lines() {
        assert_eq!(indent_step("- 甲"), 2);
        assert_eq!(indent_step("1. 甲"), 3);
        assert_eq!(dedent_line("  - 甲", 0, 2), Some((0, 2)));
        assert_eq!(dedent_line("- 甲", 0, 2), None);
        assert_eq!(dedent_line("普通段落", 0, 2), None);
    }

    #[test]
    fn indent_preview_respects_tab_auto_and_pretty_alignment() {
        let tab_plain = indent_preview_text(IndentSize::Tab, false);
        assert_eq!(tab_plain, indent_preview_text(IndentSize::Tab, true));
        assert!(tab_plain.contains("\t1. sub-bullet"));

        for pretty in [false, true] {
            assert_eq!(
                indent_preview_text(IndentSize::Auto, pretty),
                indent_preview_text(IndentSize::Spaces2, pretty)
            );
        }

        // Spaces3..=5 在 pretty=true 时额外对齐引用/列表前缀，pretty=false 时保持基础前缀。
        for size in [IndentSize::Spaces3, IndentSize::Spaces4, IndentSize::Spaces5] {
            assert_ne!(
                indent_preview_text(size, false),
                indent_preview_text(size, true)
            );
        }
        assert!(
            indent_preview_text(IndentSize::Spaces4, true)
                .starts_with(">   Quote\n-   List item\n    1.  sub-bullet")
        );
    }

    #[test]
    fn indent_options_format_prefixes_tab_and_pretty_continuation() {
        let s4_pretty = IndentOptions {
            size: IndentSize::Spaces4,
            pretty: true,
        };
        assert_eq!(format_quote_prefix(s4_pretty), ">   ");
        assert_eq!(format_ul_prefix(s4_pretty), "-   ");
        assert_eq!(format_ol_prefix(1, '.', s4_pretty), "1.  ");
        assert_eq!(format_task_prefix(false, s4_pretty), "-   [ ] ");
        assert_eq!(format_task_prefix(true, s4_pretty), "-   [x] ");

        let tab_opts = IndentOptions {
            size: IndentSize::Tab,
            pretty: true,
        };
        assert_eq!(format_quote_prefix(tab_opts), "> ");
        assert_eq!(format_ul_prefix(tab_opts), "- ");
        assert_eq!(format_ol_prefix(1, '.', tab_opts), "1. ");
        assert_eq!(dedent_line_with("\t- 甲", 0, tab_opts), Some((0, 1)));
        assert_eq!(dedent_line_with(">     - 甲", 0, s4_pretty), Some((2, 4)));

        let pretty_q = parse_prefix(">   -   [ ] 任务").unwrap();
        assert_eq!(pretty_q.quote, "> ");
        assert_eq!(pretty_q.indent, "  ");
        assert_eq!(pretty_q.marker, "-   ");
        assert_eq!(&">   -   [ ] 任务"[pretty_q.content..], "[ ] 任务");
        assert!(pretty_q.task.is_some());
        let pretty_plain_q = parse_prefix(">   引用").unwrap();
        assert_eq!(pretty_plain_q.quote, "> ");
        assert_eq!(pretty_plain_q.indent, "  ");
        assert_eq!(&">   引用"[pretty_plain_q.content..], "引用");

        assert_eq!(
            continuation_with("1.  首项", s4_pretty),
            Some(Continuation::Prefix("2.  ".into()))
        );
        assert_eq!(
            continuation_with("-   首项", s4_pretty),
            Some(Continuation::Prefix("-   ".into()))
        );
    }

    #[test]
    fn plan_list_indent_guards_first_item_and_adapts_parent_marker_width() {
        let opts = IndentOptions::default();
        let first_ul = "- 甲";
        let edit = plan_list_indent(
            first_ul,
            Selection::caret(2),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        assert_eq!(edit.replacement, "");
        assert_eq!(edit.selection, Selection::caret(2));

        let ol = "1. 甲\n2. 乙\n3. 丙";
        let at_b = ol.find('乙').unwrap();
        let edit = plan_list_indent(
            ol,
            Selection::caret(at_b),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut applied = ol.to_owned();
        applied.replace_range(edit.range, &edit.replacement);
        assert_eq!(applied, "1. 甲\n   1. 乙\n2. 丙");

        let ol10 = "10. 十\n11. 十一";
        let at_11 = ol10.find("十一").unwrap();
        let edit = plan_list_indent(
            ol10,
            Selection::caret(at_11),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut applied10 = ol10.to_owned();
        applied10.replace_range(edit.range, &edit.replacement);
        assert_eq!(applied10, "10. 十\n    1. 十一");
    }

    #[test]
    fn plan_list_indent_single_line_promotes_direct_children_and_selection_moves_subtree() {
        let opts = IndentOptions::default();
        let single_ul = "- a\n- b\n  - sub";
        let at_b = single_ul.find('b').unwrap();
        let edit_ul = plan_list_indent(
            single_ul,
            Selection::caret(at_b),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out_ul = single_ul.to_owned();
        out_ul.replace_range(edit_ul.range, &edit_ul.replacement);
        assert_eq!(out_ul, "- a\n  - b\n  - sub");

        let single_ol = "1. 父\n   1. 子一\n2. 待缩进\n   1. 原孙一\n   2. 原孙二\n3. 后续";
        let at_ol = single_ol.find("待缩进").unwrap();
        let edit_ol = plan_list_indent(
            single_ol,
            Selection::caret(at_ol),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out_ol = single_ol.to_owned();
        out_ol.replace_range(edit_ol.range, &edit_ol.replacement);
        assert_eq!(
            out_ol,
            "1. 父\n   1. 子一\n   2. 待缩进\n   3. 原孙一\n   4. 原孙二\n2. 后续"
        );

        let same = "1. 父\n   1. 子一\n2. 待缩进\n   - 孙子\n3. 后续";
        let sel_start = same.find("待缩进").unwrap();
        let sel_end = same.find("孙子").unwrap() + "孙子".len();
        let edit = plan_list_indent(
            same,
            Selection {
                anchor: sel_start,
                head: sel_end,
            },
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out = same.to_owned();
        out.replace_range(edit.range, &edit.replacement);
        assert_eq!(out, "1. 父\n   1. 子一\n   2. 待缩进\n      - 孙子\n2. 后续");

        let mixed = "- 父\n  1. 有序子\n- 无序兄弟";
        let at_m = mixed.find("无序兄弟").unwrap();
        let edit = plan_list_indent(
            mixed,
            Selection::caret(at_m),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out_m = mixed.to_owned();
        out_m.replace_range(edit.range, &edit.replacement);
        assert_eq!(out_m, "- 父\n  1. 有序子\n  - 无序兄弟");

        let task_mixed = "- 父\n  - 普通子\n- [ ] 任务兄弟";
        let at_t = task_mixed.find("任务兄弟").unwrap();
        let edit = plan_list_indent(
            task_mixed,
            Selection::caret(at_t),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out_t = task_mixed.to_owned();
        out_t.replace_range(edit.range, &edit.replacement);
        assert_eq!(out_t, "- 父\n  - 普通子\n  - [ ] 任务兄弟");
    }

    #[test]
    fn renumber_widening_9_to_10_pads_child_indents_and_commonmark_tab_clamps() {
        let mut src = String::new();
        for i in 1..=9 {
            src.push_str(&format!("{i}. item {i}\n"));
        }
        src.push_str("   - child of 9\n     - grand of 9\n");
        let full = format!("1. inserted\n{src}");
        let (span, rebuilt) = renumber_following(
            &full,
            "1. inserted".len(),
            &parse_prefix("1. inserted").unwrap(),
            2,
        )
        .expect("应重排 2..=10 并补齐第 10 项子项缩进");
        let mut applied = full.clone();
        applied.replace_range(span, &rebuilt);
        assert!(applied.contains("10. item 9\n    - child of 9\n      - grand of 9"));
        let md = crate::Markdown::parse(&applied);
        let child_pos = applied.find("- child of 9").unwrap();
        assert_eq!(md.item_depth(child_pos), 2, "进位后子项仍须保持 2 级嵌套");

        let tab_opts = IndentOptions {
            size: IndentSize::Tab,
            pretty: false,
        };
        let ol100 = "100. 百\n101. 下一项";
        let at_next = ol100.find("下一项").unwrap();
        let edit = plan_list_indent(
            ol100,
            Selection::caret(at_next),
            tab_opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out100 = ol100.to_owned();
        out100.replace_range(edit.range, &edit.replacement);
        assert_eq!(out100, "100. 百\n\t\t1. 下一项");
        let md100 = crate::Markdown::parse(&out100);
        assert_eq!(md100.item_depth(out100.find("1. 下一项").unwrap()), 2);

        let s5 = IndentOptions {
            size: IndentSize::Spaces5,
            pretty: false,
        };
        let ul = "- a\n- b";
        let edit5 = plan_list_indent(
            ul,
            Selection::caret(ul.find('b').unwrap()),
            s5,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out5 = ul.to_owned();
        out5.replace_range(edit5.range, &edit5.replacement);
        assert_eq!(out5, "- a\n     - b");
        let md5 = crate::Markdown::parse(&out5);
        assert!(md5.code_blocks.is_empty(), "Spaces5 缩进不得误成缩进代码块");
        assert_eq!(md5.item_depth(out5.find("- b").unwrap()), 2);
    }

    #[test]
    fn deep_empty_list_and_empty_task_items_indent_and_outdent_cleanly() {
        let opts = IndentOptions::default();
        let mut doc = String::from("- [ ] root\n");
        for depth in 1..=7 {
            doc.push_str(&"  ".repeat(depth));
            doc.push_str(&format!("- [ ] L{depth}\n"));
        }
        doc.push_str(&"  ".repeat(7));
        doc.push_str("- [ ] ");
        let caret = doc.len();
        let ind = plan_list_indent(
            &doc,
            Selection::caret(caret),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut after_ind = doc.clone();
        after_ind.replace_range(ind.range, &ind.replacement);
        assert!(after_ind.ends_with(&format!("{}- [ ] ", "  ".repeat(8))));
        assert_eq!(ind.selection.head, after_ind.len());

        let out = plan_list_outdent(&after_ind, ind.selection, opts, OrderedListStyle::Increment)
            .unwrap();
        let mut back = after_ind.clone();
        back.replace_range(out.range, &out.replacement);
        assert_eq!(back, doc);
        assert_eq!(out.selection.head, back.len());

        let bare = "- [ ] a\n- [ ]";
        let ind_bare = plan_list_indent(
            bare,
            Selection::caret(bare.len()),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out_bare = bare.to_owned();
        out_bare.replace_range(ind_bare.range, &ind_bare.replacement);
        assert_eq!(out_bare, "- [ ] a\n  - [ ]");
        assert_eq!(ind_bare.selection.head, out_bare.len());
    }

    #[test]
    fn plan_list_indent_paragraph_after_list_becomes_continuation() {
        let opts = IndentOptions::default();
        let text = "1. 第一项\n\n续段正文";
        let at = text.find("续段").unwrap();
        let edit = plan_list_indent(
            text,
            Selection::caret(at),
            opts,
            OrderedListStyle::Increment,
            UnorderedListStyle::Dash,
        )
        .unwrap();
        let mut out = text.to_owned();
        out.replace_range(edit.range, &edit.replacement);
        assert_eq!(out, "1. 第一项\n\n   续段正文");
    }

    #[test]
    fn plan_list_outdent_lifts_subtree_renumbers_and_separates_top_level_paragraphs() {
        let opts = IndentOptions::default();
        let nested = "1. 父\n   1. 子一\n      - 孙子\n   2. 子二\n2. 外层二";
        let at = nested.find("子一").unwrap();
        let edit = plan_list_outdent(
            nested,
            Selection::caret(at),
            opts,
            OrderedListStyle::Increment,
        )
        .unwrap();
        let mut out = nested.to_owned();
        out.replace_range(edit.range, &edit.replacement);
        assert_eq!(out, "1. 父\n2. 子一\n   - 孙子\n   1. 子二\n3. 外层二");

        // 一级任务项 Shift+Tab：剥离标记与复选框，补齐 `\n\n` 段落分隔并提升子项为一级列表。
        let top_task = "- [ ] 任务项\n  - 子项";
        let edit = plan_list_outdent(
            top_task,
            Selection::caret(6),
            opts,
            OrderedListStyle::Increment,
        )
        .unwrap();
        let mut out_top = top_task.to_owned();
        out_top.replace_range(edit.range, &edit.replacement);
        assert_eq!(out_top, "任务项\n\n- 子项");

        // 一级列表中段 Shift+Tab：前后补 `\n\n` 分隔且下方有序列表重置为 `1.`。
        let mid_ol = "1. 甲\n2. 乙\n3. 丙";
        let edit_mid = plan_list_outdent(
            mid_ol,
            Selection::caret(mid_ol.find('乙').unwrap()),
            opts,
            OrderedListStyle::Increment,
        )
        .unwrap();
        let mut out_mid = mid_ol.to_owned();
        out_mid.replace_range(edit_mid.range, &edit_mid.replacement);
        assert_eq!(out_mid, "1. 甲\n\n乙\n\n1. 丙");
        assert_eq!(edit_mid.selection.head, out_mid.find('乙').unwrap());

        // 纯引用行 Shift+Tab：剥离一层 `> `。
        let quote = "> 引用正文";
        let edit = plan_list_outdent(
            quote,
            Selection::caret(2),
            opts,
            OrderedListStyle::Increment,
        )
        .unwrap();
        let mut out_q = quote.to_owned();
        out_q.replace_range(edit.range, &edit.replacement);
        assert_eq!(out_q, "引用正文");
    }

    #[test]
    fn visibility_helpers_enforce_top_and_quote_invariants() {
        assert!(is_quote_separator_visible_in_run(0, 0, 1, 0, 1));
        assert!(!is_quote_separator_visible_in_run(1, 1, 2, 0, 2));
        assert!(!is_quote_separator_visible_in_run(1, 1, 3, 0, 3));
        assert!(is_quote_separator_visible_in_run(2, 1, 3, 0, 3));
        assert!(!is_quote_separator_visible_in_run(1, 1, 4, 0, 5));
        assert!(is_quote_separator_visible_in_run(2, 1, 4, 0, 5));
        assert!(is_quote_separator_visible_in_run(3, 1, 4, 0, 5));

        let eof = plan_exit_to_visible_empty_paragraph("- a\n- ", 4..6, "", "\n");
        let mut out_eof = String::from("- a\n- ");
        out_eof.replace_range(eof.range, &eof.replacement);
        assert_eq!(out_eof, "- a\n\n");
        assert_eq!(eof.selection, Selection::caret(5));

        let mid = plan_exit_to_visible_empty_paragraph("- a\n- \n- b", 4..6, "", "\n");
        let mut out_mid = String::from("- a\n- \n- b");
        out_mid.replace_range(mid.range, &mid.replacement);
        assert_eq!(out_mid, "- a\n\n\n- b");
        assert_eq!(mid.selection, Selection::caret(5));

        let q_mid = plan_exit_to_visible_empty_paragraph("> - a\n> - \n> - b", 6..10, "> ", "\n");
        let mut out_q = String::from("> - a\n> - \n> - b");
        out_q.replace_range(q_mid.range, &q_mid.replacement);
        assert_eq!(out_q, "> - a\n>\n> \n> - b");
        assert_eq!(q_mid.selection, Selection::caret("> - a\n>\n> ".len()));
    }

    #[test]
    fn loose_list_four_space_subitem_outdent_and_parent_lookup() {
        let opts = IndentOptions::default();
        let loose = "- 宽松项 1 第一段\n\n  宽松项 1 第二段\n\n    - 缩进 4 空格的子项";
        let sub_body = loose.find("缩进 4 空格的子项").unwrap();

        // 1. Shift+Tab 退级到一级兄弟项（不误当顶层剥离 `- `）。
        let out = plan_list_outdent(
            loose,
            Selection::caret(sub_body),
            opts,
            OrderedListStyle::Increment,
        )
        .expect("4 空格子项应识别外层父项并退级");
        let mut out_text = loose.to_owned();
        out_text.replace_range(out.range, &out.replacement);
        assert_eq!(
            out_text,
            "- 宽松项 1 第一段\n\n  宽松项 1 第二段\n\n- 缩进 4 空格的子项"
        );

        // 2. 行首 Backspace 识别为 NestedFirst，严格按 Typora upStream 解包为父项松散子段落。
        let md = crate::Markdown::parse(loose);
        let erase = crate::plan_erase(loose, Selection::caret(sub_body), &md, false)
            .expect("行首退格应解包 4 空格子项为父项子段");
        let mut erased = loose.to_owned();
        erased.replace_range(erase.range, &erase.replacement);
        assert_eq!(
            erased,
            "- 宽松项 1 第一段\n\n  宽松项 1 第二段\n\n  缩进 4 空格的子项"
        );

        // 3. 空 4 空格子项按 Enter 严格按 Typora upStream 先变为父项可见空子段，再按 Enter 升为一级空项。
        let empty_sub = "- 宽松项 1 第一段\n\n  宽松项 1 第二段\n\n    - ";
        let md_empty = crate::Markdown::parse(empty_sub);
        let enter1 = crate::plan_enter(empty_sub, Selection::caret(empty_sub.len()), &md_empty, false);
        let mut entered1 = empty_sub.to_owned();
        entered1.replace_range(enter1.range, &enter1.replacement);
        assert_eq!(entered1, "- 宽松项 1 第一段\n\n  宽松项 1 第二段\n\n  ");
        let md_empty2 = crate::Markdown::parse(&entered1);
        let enter2 = crate::plan_enter(&entered1, enter1.selection, &md_empty2, false);
        let mut entered2 = entered1.clone();
        entered2.replace_range(enter2.range, &enter2.replacement);
        assert_eq!(entered2, "- 宽松项 1 第一段\n\n  宽松项 1 第二段\n- ");

        // 4. 从深层嵌套退回一级续段后再起 4 空格子项：父项是一级而非已结束的二级。
        let deep_return = "- L1\n  - L2\n    - L3\n\n  L1 续段\n\n    - 子项";
        let deep_pos = deep_return.find("子项").unwrap();
        let out_deep = plan_list_outdent(
            deep_return,
            Selection::caret(deep_pos),
            opts,
            OrderedListStyle::Increment,
        )
        .unwrap();
        let mut out_deep_text = deep_return.to_owned();
        out_deep_text.replace_range(out_deep.range, &out_deep.replacement);
        assert_eq!(
            out_deep_text,
            "- L1\n  - L2\n    - L3\n\n  L1 续段\n\n- 子项"
        );

        // 5. 被 0 缩进普通段落隔开的顶层 2 空格列表项仍无父项（Shift+Tab 退出为普通段落）。
        let detached = "- 旧项\n\n普通段落\n\n  - 顶层缩进项";
        let det_pos = detached.find("顶层缩进项").unwrap();
        let out_det = plan_list_outdent(
            detached,
            Selection::caret(det_pos),
            opts,
            OrderedListStyle::Increment,
        )
        .unwrap();
        let mut out_det_text = detached.to_owned();
        out_det_text.replace_range(out_det.range, &out_det.replacement);
        assert_eq!(out_det_text, "- 旧项\n\n普通段落\n\n顶层缩进项");
    }
}
