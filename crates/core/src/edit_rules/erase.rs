//! 退格与前向删除：成对定界符消除、字素边界剥离与块首标记退回。

use unicode_segmentation::UnicodeSegmentation;

use super::{EditOptions, EditPlan, apply_renumber_tail, edit, replace};
use crate::list::{ListItemPosition, classify_list_item_position, trim_indent_step};
use crate::{
    BlockKind, Markdown, OrderedListStyle, Selection, dedent_line_with, indent_step_with,
    parse_prefix, word_boundary_in_str,
};

pub fn plan_erase(text: &str, sel: Selection, md: &Markdown, forward: bool) -> Option<EditPlan> {
    plan_erase_with(
        text,
        sel,
        md,
        forward,
        EditOptions {
            auto_pair_brackets: true,
            auto_pair_markdown: true,
            inline_math: true,
            ..EditOptions::default()
        },
    )
}

/// 按给定编辑选项规划退格/前向删除（成对符号消除受括号/Markdown/行内公式开关控制）。
pub fn plan_erase_with(
    text: &str,
    sel: Selection,
    md: &Markdown,
    forward: bool,
    opts: EditOptions,
) -> Option<EditPlan> {
    let r = sel.range();
    let at = r.start;
    if !r.is_empty() {
        return Some(replace(r, ""));
    }
    if let Some(body) = md.front_matter_body() {
        let content = &text[body.clone()];
        let end = body.start
            + content
                .strip_suffix("\r\n")
                .or_else(|| content.strip_suffix('\n'))
                .unwrap_or(content)
                .len();
        if (!forward && at == body.start) || (forward && at == end) {
            // 空块整体删除；非空块边缘保护隐藏围栏。
            return Some(if end == body.start {
                edit(md.front_matter.clone()?, "", 0)
            } else {
                edit(at..at, "", at)
            });
        }
    }
    let in_code_block = md
        .code_block_at(at)
        .or_else(|| at.checked_sub(1).and_then(|p| md.code_block_at(p)))
        .is_some_and(|b| {
            if b.content.is_empty() {
                b.fenced && b.close_line.is_some() && at == b.content.start
            } else {
                b.content.start <= at && at <= b.editable_content_end(text)
            }
        });
    let before = &text[..at];
    let after = &text[at..];
    if !forward {
        // 代码块内部禁用 Markdown 成对语法自动消除，仅保留括号/引号成对消除（对齐 Typora CodeMirror）。
        if !in_code_block && opts.effective_auto_pair_markdown() {
            for (left, right) in [
                ("**", "**"),
                ("~~", "~~"),
                ("==", "=="),
                ("`", "`"),
                ("*", "*"),
                ("_", "_"),
                ("^", "^"),
                ("~", "~"),
            ] {
                if before.ends_with(left) && after.starts_with(right) {
                    return Some(replace(at - left.len()..at + right.len(), ""));
                }
            }
            if opts.inline_math && before.ends_with('$') && after.starts_with('$') {
                return Some(replace(at - 1..at + 1, ""));
            }
        }
        if opts.auto_pair_brackets {
            for (left, right) in [
                ("(", ")"),
                ("[", "]"),
                ("{", "}"),
                ("\"", "\""),
                ("'", "'"),
                ("（", "）"),
                ("【", "】"),
                ("「", "」"),
                ("《", "》"),
                ("“", "”"),
                ("‘", "’"),
            ] {
                if before.ends_with(left) && after.starts_with(right) {
                    return Some(replace(at - left.len()..at + right.len(), ""));
                }
            }
        }
    }
    // 贴近折叠态 Emoji 边界时将其视为整体字素删除。
    if let Some(emoji) = md.emojis.iter().find(|e| {
        if forward {
            e.range.start == at
        } else {
            e.range.end == at
        }
    }) {
        return Some(replace(emoji.range.clone(), ""));
    }
    // 折叠边缘先删除内容中的一个完整字素，保留两端标记；
    // 若外层包含嵌套行内样式（如 `***abc***`），向内钻取到共享同侧边缘的真实正文容器。
    let boundary = md
        .inline_spans
        .iter()
        .filter(|s| {
            if forward {
                s.owner.start == at
            } else {
                s.owner.end == at
            }
        })
        .min_by_key(|s| s.owner.len());
    if let Some(outer) = boundary {
        let mut inner = outer;
        while let Some(nested) = md
            .inline_spans
            .iter()
            .filter(|s| {
                s.owner.start >= inner.content.start
                    && s.owner.end <= inner.content.end
                    && if forward {
                        s.owner.start == inner.content.start
                    } else {
                        s.owner.end == inner.content.end
                    }
            })
            .min_by_key(|s| s.owner.len())
        {
            inner = nested;
        }
        let content = &text[inner.content.clone()];
        let g = if forward {
            content.graphemes(true).next()
        } else {
            content.graphemes(true).next_back()
        };
        let n = g.map_or(0, str::len);
        if n == content.len() {
            let remove = if outer.content == inner.owner
                || (outer.content.start == inner.owner.start
                    && outer.content.end == inner.owner.end)
            {
                outer.owner.clone()
            } else {
                inner.owner.clone()
            };
            return Some(replace(remove, ""));
        }
        let erased = if forward {
            inner.content.start..inner.content.start + n
        } else {
            inner.content.end - n..inner.content.end
        };
        let mut p = edit(erased, "", if forward { at } else { at - n });
        p.expand_owner = Some(outer.owner.start..outer.owner.end - n);
        return Some(p);
    }
    if forward {
        if let Some(code) = md.code_blocks.iter().find(|b| {
            b.fenced
                && b.close_line.is_some()
                && at >= b.content.start
                && at <= b.content.end
        }) {
            let content_end = code.editable_content_end(text);
            if at == content_end {
                if code.is_single_empty(text) {
                    return Some(replace(code.range.clone(), ""));
                }
                return Some(edit(at..at, "", at));
            }
        }
    }
    if !forward {
        if let Some(code) = md
            .code_blocks
            .iter()
            .find(|b| b.fenced && b.close_line.is_some() && at == b.content.start)
        {
            if code.is_single_empty(text) {
                return Some(replace(code.range.clone(), ""));
            }
            return Some(edit(at..at, "", at));
        }
        // 代码块正文内禁用列表/引用/标题前缀剥离及 `\n\n` 双换行合并，退格严格只删单个字素或换行符。
        if !in_code_block {
            let start = before.rfind('\n').map_or(0, |i| i + 1);
            let line = text[start..].split('\n').next().unwrap_or("");
            let parsed_prefix = parse_prefix(line);
            if parsed_prefix
                .as_ref()
                .is_none_or(|p| p.marker.is_empty())
                && let Some(hide) = md.list_indent_hide_range(start, line)
                && at == hide.end
            {
                let step = md
                    .item_mark_at(hide.end)
                    .map_or_else(|| indent_step_with(line, opts.indent), |mark| mark.marker.len().max(2));
                let removed = trim_indent_step(&text[hide.clone()], step);
                if removed > 0 {
                    return Some(edit(hide.start..hide.start + removed, "", at - removed));
                }
            }
            if let Some(p) = parsed_prefix {
                let body = &line[p.content..];
                if at == start + p.content + 4
                    && ["[ ] ", "[x] ", "[X] "]
                        .iter()
                        .any(|s| body.starts_with(s))
                {
                    return Some(replace(at - 4..at, ""));
                }
                if at == start + p.content {
                    if !p.marker.is_empty() {
                        match classify_list_item_position(text, start, opts.indent) {
                            Some(ListItemPosition::NonFirst {
                                prev_content_indent,
                            }) => {
                                let replace_from = start + p.quote.len();
                                let new_caret = replace_from + prev_content_indent.len();
                                let mut plan =
                                    edit(replace_from..at, prev_content_indent, new_caret);
                                if p.ordered && opts.ol_style == OrderedListStyle::Increment {
                                    apply_renumber_tail(
                                        text,
                                        start + line.trim_end_matches('\r').len(),
                                        &p,
                                        p.number.unwrap_or(1),
                                        &mut plan,
                                    );
                                }
                                return Some(plan);
                            }
                            Some(ListItemPosition::NestedFirst) => {
                                if let Some(outdented) =
                                    crate::plan_list_outdent(text, sel, opts.indent, opts.ol_style)
                                {
                                    return Some(EditPlan {
                                        range: outdented.range,
                                        replacement: outdented.replacement,
                                        selection: outdented.selection,
                                        expand_owner: None,
                                    });
                                }
                            }
                            _ => {}
                        }
                        if let Some((pos, n)) = dedent_line_with(line, start, opts.indent) {
                            return Some(edit(pos..pos + n, "", at - n));
                        }
                        let mut plan = replace(at - p.marker.len()..at, "");
                        if p.ordered && opts.ol_style == OrderedListStyle::Increment {
                            apply_renumber_tail(
                                text,
                                start + line.trim_end_matches('\r').len(),
                                &p,
                                p.number.unwrap_or(1),
                                &mut plan,
                            );
                        }
                        return Some(plan);
                    }
                    if let Some((pos, n)) = dedent_line_with(line, start, opts.indent) {
                        return Some(edit(pos..pos + n, "", at - n));
                    }
                    if let Some(i) = p.quote.rfind('>') {
                        return Some(replace(start + i..at, ""));
                    }
                }
            }
            if let Some(prefix) = md.heading_prefix_range(start, line)
                && at == prefix.end
            {
                return Some(replace(prefix, ""));
            }
            // Setext 标题首行行首退格：剥离下方 `===` / `---` 下划线行转为普通段落。
            if at == start
                && let Some(h) = md.headings.iter().find(|h| {
                    h.underline
                        .as_ref()
                        .is_some_and(|ul| h.range.start <= at && at < ul.start)
                })
                && let Some(ul) = h.underline.as_ref()
            {
                let ul_line_start = text[..ul.start].rfind('\n').map_or(ul.start, |i| i + 1);
                let cut_start = if ul_line_start >= 2
                    && text[..ul_line_start].ends_with("\r\n")
                {
                    ul_line_start - 2
                } else if ul_line_start >= 1 && text[..ul_line_start].ends_with('\n') {
                    ul_line_start - 1
                } else {
                    ul_line_start
                };
                let cut_end = ul.end.min(text.len());
                if cut_start < cut_end && cut_start >= at {
                    return Some(edit(cut_start..cut_end, "", at));
                }
            }
            // 1:1 空段退格（含水平分割线紧随空段清理、两段间唯一空段收拢与多空段逐个递减）。
            if at == start && line.trim_end_matches('\r').is_empty() {
                let before_nl = if before.ends_with("\r\n") {
                    "\r\n"
                } else if before.ends_with('\n') {
                    "\n"
                } else {
                    ""
                };
                let after_nl = if after.starts_with("\r\n") {
                    "\r\n"
                } else if after.starts_with('\n') {
                    "\n"
                } else {
                    ""
                };
                if !before_nl.is_empty() {
                    let nl_len = before_nl.len();
                    let double_before =
                        before.len() >= nl_len * 2 && before.ends_with(&before_nl.repeat(2));
                    let triple_before =
                        before.len() >= nl_len * 3 && before.ends_with(&before_nl.repeat(3));
                    let double_after =
                        !after_nl.is_empty() && after.starts_with(&after_nl.repeat(2));

                    // 若上一非空块是水平分割线 `---`，退格直接删除分割线及其分隔换行。
                    if double_before {
                        let prev_block_end = before.len() - nl_len * 2;
                        let prev_line_start = before[..prev_block_end]
                            .rfind('\n')
                            .map_or(0, |i| i + 1);
                        if md.blocks.iter().any(|b| {
                            b.kind == BlockKind::Rule
                                && b.range.start <= prev_line_start
                                && prev_line_start < b.range.end
                        }) {
                            let del_end = if !after_nl.is_empty()
                                && after.starts_with(after_nl)
                                && after.len() == after_nl.len()
                            {
                                at + after_nl.len()
                            } else {
                                at
                            };
                            return Some(edit(prev_line_start..del_end, "", prev_line_start));
                        }
                    }

                    // 两段之间的唯一空段（`A\n\n|\n\nB`）：单次退格收拢为 `A\n\nB`，光标落回 `A` 行尾。
                    if double_before && !triple_before && double_after {
                        let prev_tail = &before[..before.len() - nl_len * 2];
                        let prev_non_blank = !prev_tail.is_empty() && {
                            let ps = prev_tail.rfind('\n').map_or(0, |i| i + 1);
                            !prev_tail[ps..].trim().is_empty()
                        };
                        let next_tail = &after[after_nl.len() * 2..];
                        let next_non_blank = !next_tail.is_empty() && {
                            let ne = next_tail.find('\n').unwrap_or(next_tail.len());
                            !next_tail[..ne].trim().is_empty()
                        };
                        if prev_non_blank && next_non_blank {
                            return Some(edit(
                                at - nl_len..at + after_nl.len(),
                                "",
                                at - nl_len * 2,
                            ));
                        }
                    }

                    // 多个连续空段：单次退格仅删 1 个换行，精确减少 1 个可见空段。
                    if triple_before {
                        return Some(edit(at - nl_len..at, "", at - nl_len));
                    }

                    // 文末唯一空段（`A\n\n|`）或双换行合并。
                    if double_before {
                        return Some(replace(at - nl_len * 2..at, ""));
                    }
                }
            }
            if at == start && before.ends_with("\r\n\r\n") {
                return Some(replace(at - 4..at, ""));
            }
            if at == start && before.ends_with("\n\n") {
                return Some(replace(at - 2..at, ""));
            }
        }
    }
    // 在正文内部删去最后一个字素时，两个标记要一起消失。
    if let Some(span) = md
        .inline_spans
        .iter()
        .filter(|s| {
            if forward {
                s.content.start == at
            } else {
                s.content.end == at
            }
        })
        .min_by_key(|s| s.content.len())
        && text[span.content.clone()].graphemes(true).count() == 1
    {
        return Some(replace(span.owner.clone(), ""));
    }
    let n = if forward {
        after.graphemes(true).next()?
    } else {
        before.graphemes(true).next_back()?
    }
    .len();
    Some(replace(if forward { at..at + n } else { at - n..at }, ""))
}

pub fn plan_backspace(text: &str, sel: Selection, md: &Markdown) -> Option<EditPlan> {
    plan_erase(text, sel, md, false)
}

pub fn plan_delete(text: &str, sel: Selection, md: &Markdown) -> Option<EditPlan> {
    plan_erase(text, sel, md, true)
}

/// 按词删除（`Ctrl+Backspace` / `Ctrl+Delete`），实时模式下自动钳制在 `live_content_start` 内不误删隐藏前缀。
pub fn plan_erase_word_with(
    text: &str,
    sel: Selection,
    md: &Markdown,
    forward: bool,
    opts: EditOptions,
) -> Option<EditPlan> {
    let r = sel.range();
    if !r.is_empty() {
        return Some(replace(r, ""));
    }
    let at = r.start;
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line_raw_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let line = text[line_start..line_raw_end].trim_end_matches('\r');
    let line_end = line_start + line.len();
    let in_literal = md.code_block_at(at).is_some()
        || md.front_matter.as_ref().is_some_and(|b| b.contains(&at))
        || md.html_block_at(at).is_some();
    let min_col = if in_literal {
        line_start
    } else {
        md.live_content_start(line_start, line)
    };

    if !forward {
        if at <= min_col {
            return plan_erase_with(text, sel, md, false, opts);
        }
        let target = word_boundary_in_str(text, at, false).max(min_col);
        if target < at {
            return Some(replace(target..at, ""));
        }
        plan_erase_with(text, sel, md, false, opts)
    } else {
        if at >= line_end {
            return plan_erase_with(text, sel, md, true, opts);
        }
        let target = word_boundary_in_str(text, at, true).min(line_end);
        if target > at {
            return Some(replace(at..target, ""));
        }
        plan_erase_with(text, sel, md, true, opts)
    }
}
