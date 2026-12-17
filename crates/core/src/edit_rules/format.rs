//! 行内与块级格式化命令状态机。

use super::{EditPlan, edit, inline::plain_text_slice, replace, wrap};
use crate::{AlertKind, BlockKind, Markdown, Selection, Span, Style, parse_prefix};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatCmd {
    Bold,
    Italic,
    Underline,
    Code,
    Strike,
    Highlight,
    Superscript,
    Subscript,
    Link,
    ClearFormat,
    Heading(u8),
    Paragraph,
    PromoteHeading,
    DemoteHeading,
    Quote,
    OrderedList,
    UnorderedList,
    TaskList,
    CodeFence,
    Table,
    HorizontalRule,
    Alert(AlertKind),
    InsertParagraphBefore,
    InsertParagraphAfter,
    DeleteBlock,
}

fn alert_tag(kind: AlertKind) -> &'static str {
    match kind {
        AlertKind::Note => "[!NOTE]",
        AlertKind::Tip => "[!TIP]",
        AlertKind::Important => "[!IMPORTANT]",
        AlertKind::Warning => "[!WARNING]",
        AlertKind::Caution => "[!CAUTION]",
    }
}

fn parse_alert_tag(trimmed: &str) -> Option<AlertKind> {
    match trimmed {
        "[!NOTE]" => Some(AlertKind::Note),
        "[!TIP]" => Some(AlertKind::Tip),
        "[!IMPORTANT]" => Some(AlertKind::Important),
        "[!WARNING]" => Some(AlertKind::Warning),
        "[!CAUTION]" => Some(AlertKind::Caution),
        _ => None,
    }
}

fn strip_task_checkbox(body: &str) -> Option<&str> {
    if body.starts_with("[ ] ") || body.starts_with("[x] ") || body.starts_with("[X] ") {
        Some(&body[4..])
    } else if matches!(body, "[ ]" | "[x]" | "[X]") {
        Some("")
    } else {
        None
    }
}

/// 定位光标所在的顶层块完整行区间（不含末尾行尾换行符）。
fn enclosing_top_block_range(text: &str, md: &Markdown, at: usize) -> Span {
    let mut best: Option<Span> = None;
    for b in &md.blocks {
        let ends_nl = b.range.end > b.range.start
            && text.as_bytes().get(b.range.end - 1) == Some(&b'\n');
        let contains = if ends_nl {
            b.range.start <= at && at < b.range.end
        } else {
            b.range.start <= at && at <= b.range.end
        };
        if contains {
            match &best {
                Some(cur) if cur.len() >= b.range.len() => {}
                _ => best = Some(b.range.clone()),
            }
        }
    }
    if let Some(span) = best {
        let block_start = text[..span.start].rfind('\n').map_or(0, |p| p + 1);
        let mut block_end = span.end.min(text.len());
        if block_end > block_start && text.as_bytes()[block_end - 1] == b'\n' {
            block_end -= 1;
            if block_end > block_start && text.as_bytes()[block_end - 1] == b'\r' {
                block_end -= 1;
            }
        } else if block_end < text.len()
            && !matches!(text.as_bytes()[block_end], b'\n' | b'\r')
        {
            block_end = text[block_end..]
                .find('\n')
                .map_or(text.len(), |i| block_end + i);
            if block_end > block_start && text.as_bytes()[block_end - 1] == b'\r' {
                block_end -= 1;
            }
        }
        block_start..block_end
    } else {
        let line_start = text[..at].rfind('\n').map_or(0, |p| p + 1);
        let mut line_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
        if line_end > line_start && text.as_bytes()[line_end - 1] == b'\r' {
            line_end -= 1;
        }
        line_start..line_end
    }
}

fn plan_horizontal_rule(text: &str, start: usize, end: usize, nl: &str) -> EditPlan {
    let value = &text[start..end];
    if value.trim().is_empty() {
        let prev_non_empty = start > 0 && {
            let before = text[..start].strip_suffix('\n').unwrap_or(&text[..start]);
            let before = before.strip_suffix('\r').unwrap_or(before);
            let prev_start = before.rfind('\n').map_or(0, |p| p + 1);
            !before[prev_start..].trim().is_empty()
        };
        let prefix = if prev_non_empty { nl } else { "" };
        let replacement = format!("{prefix}---{nl}{nl}");
        let caret = start + replacement.len();
        return edit(start..end, replacement, caret);
    }
    let replacement = format!("{nl}{nl}---{nl}{nl}");
    let caret = end + replacement.len();
    edit(end..end, replacement, caret)
}

fn plan_alert(
    text: &str,
    md: &Markdown,
    at: usize,
    start: usize,
    end: usize,
    nl: &str,
    kind: AlertKind,
) -> EditPlan {
    let tag = alert_tag(kind);
    let mut quote_block: Option<Span> = None;
    for b in &md.blocks {
        if b.kind != BlockKind::Quote {
            continue;
        }
        let ends_nl = b.range.end > b.range.start
            && text.as_bytes().get(b.range.end - 1) == Some(&b'\n');
        let contains = if ends_nl {
            b.range.start <= at && at < b.range.end
        } else {
            b.range.start <= at && at <= b.range.end
        };
        if contains {
            match &quote_block {
                Some(cur) if cur.len() <= b.range.len() => {}
                _ => quote_block = Some(b.range.clone()),
            }
        }
    }
    if let Some(qb) = quote_block {
        let first_line_end = text[qb.start..qb.end]
            .find('\n')
            .map_or(qb.end, |i| qb.start + i);
        let first_raw = &text[qb.start..first_line_end];
        let first_no_cr = first_raw.strip_suffix('\r').unwrap_or(first_raw);
        let first_cr = if first_raw.ends_with('\r') { "\r" } else { "" };
        let header_trimmed = first_no_cr.trim_start_matches('>').trim();
        if let Some(existing_kind) = parse_alert_tag(header_trimmed) {
            if existing_kind == kind {
                // 再次点击当前已激活的警告块类型：移除首行 `[!KIND]` 标记，保留正文引用。
                let remove_end = if first_line_end < qb.end
                    && text.as_bytes().get(first_line_end) == Some(&b'\n')
                {
                    first_line_end + 1
                } else {
                    first_line_end
                };
                return edit(qb.start..remove_end, "", qb.start);
            }
            let replacement = format!("> {tag}{first_cr}");
            let caret = qb.start + replacement.len();
            return edit(qb.start..first_line_end, replacement, caret);
        }
        let prefix = format!("> {tag}{nl}");
        let caret = at.saturating_add(prefix.len());
        return edit(qb.start..qb.start, prefix, caret);
    }

    let value = &text[start..end];
    if value.trim().is_empty() {
        let replacement = format!("> {tag}{nl}> ");
        let caret = start + replacement.len();
        return edit(start..end, replacement, caret);
    }
    let mut out = format!("> {tag}{nl}");
    for (idx, row) in value.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str("> ");
        out.push_str(row);
    }
    let caret = start + out.len();
    edit(start..end, out, caret)
}

fn plan_insert_paragraph_before(text: &str, md: &Markdown, at: usize, nl: &str) -> EditPlan {
    let block = enclosing_top_block_range(text, md, at);
    if block.start == 0 {
        return edit(0..0, format!("{nl}{nl}"), 0);
    }
    let double_nl = format!("{nl}{nl}");
    if text[..block.start].ends_with(&double_nl) {
        edit(block.start..block.start, double_nl, block.start)
    } else {
        let replacement = format!("{nl}{nl}{nl}");
        edit(
            block.start..block.start,
            replacement,
            block.start + nl.len(),
        )
    }
}

fn plan_insert_paragraph_after(text: &str, md: &Markdown, at: usize, nl: &str) -> EditPlan {
    let block = enclosing_top_block_range(text, md, at);
    let tail = &text[block.end..];
    if tail.is_empty() {
        let replacement = format!("{nl}{nl}");
        let caret = block.end + replacement.len();
        return edit(block.end..block.end, replacement, caret);
    }
    let double_nl = format!("{nl}{nl}");
    if tail.starts_with(&double_nl) {
        let caret = block.end + double_nl.len();
        return edit(block.end..block.end, double_nl, caret);
    }
    if tail == nl {
        let end = text.len();
        return edit(end..end, nl, end + nl.len());
    }
    let replacement = format!("{nl}{nl}{nl}");
    let caret = block.end + nl.len() * 2;
    edit(block.end..block.end, replacement, caret)
}

fn plan_delete_block(text: &str, md: &Markdown, at: usize, nl: &str) -> EditPlan {
    let block = enclosing_top_block_range(text, md, at);
    let has_before = block.start > 0;
    let tail_after = &text[block.end..];
    let has_after = !tail_after.trim().is_empty();

    if !has_before && !has_after {
        return edit(0..text.len(), "", 0);
    }
    if has_after {
        // 优先向后吞掉当前块自带换行及最多一行空行分隔符。
        let mut del_end = block.end;
        if text[del_end..].starts_with(nl) {
            del_end += nl.len();
            if text[del_end..].starts_with(nl) {
                del_end += nl.len();
            }
        } else if text[del_end..].starts_with('\n') {
            del_end += 1;
            if text[del_end..].starts_with('\n') {
                del_end += 1;
            }
        }
        return edit(block.start..del_end, "", block.start);
    }
    // 最后一个块：向前收拢分隔空行与前块换行，保留文末已有的单个换行符。
    let mut del_start = block.start;
    for _ in 0..2 {
        if text[..del_start].ends_with(nl) {
            del_start -= nl.len();
        } else if text[..del_start].ends_with('\n') {
            del_start -= 1;
        } else {
            break;
        }
    }
    edit(del_start..block.end, "", del_start)
}

/// 优先编辑光标所在的语法元素，命令产生的文本与选区一起进入撤销历史。
pub fn plan_format(text: &str, sel: Selection, md: &Markdown, cmd: FormatCmd) -> EditPlan {
    use FormatCmd::*;
    let selected = sel.range();
    let at = selected.start;
    let mut r = selected.clone();
    let markup = match cmd {
        Bold => Some(("**", "**", Style::Strong)),
        Italic => Some(("*", "*", Style::Emphasis)),
        Underline => Some(("<u>", "</u>", Style::Underline)),
        Code => Some(("`", "`", Style::Code)),
        Strike => Some(("~~", "~~", Style::Strike)),
        Highlight => Some(("==", "==", Style::Highlight)),
        Superscript => Some(("^", "^", Style::Superscript)),
        Subscript => Some(("~", "~", Style::Subscript)),
        Link => Some(("[", "]()", Style::Link)),
        _ => None,
    };
    if let Some((a, b, kind)) = markup {
        if let Some(span) = md
            .inline_spans
            .iter()
            .filter(|s| s.kind == kind && s.owner.start <= at && selected.end <= s.owner.end)
            .min_by_key(|s| s.owner.len())
        {
            if cmd == Link && text[span.close.clone()].starts_with("](") {
                let start = span.close.start + 2;
                let mut p = edit(start..start, "", start);
                p.selection.head = span.close.end - 1;
                return p;
            }
            let body = &text[span.content.clone()];
            let mut p = replace(span.owner.clone(), body);
            let map = |off: usize| {
                span.owner.start + off.clamp(span.content.start, span.content.end)
                    - span.content.start
            };
            p.selection = Selection {
                anchor: map(sel.anchor),
                head: map(sel.head),
            };
            return p;
        }
        if r.is_empty() {
            for c in text[..at]
                .chars()
                .rev()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
            {
                r.start -= c.len_utf8();
            }
            for c in text[at..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
            {
                r.end += c.len_utf8();
            }
        }
        if cmd == Code {
            let value = &text[r.clone()];
            let width = value
                .split(|ch| ch != char::from(96))
                .map(str::len)
                .max()
                .unwrap_or(0)
                + 1;
            let fence = char::from(96).to_string().repeat(width);
            let pad = if value.starts_with(char::from(96)) || value.ends_with(char::from(96)) {
                " "
            } else {
                ""
            };
            return wrap(
                text,
                sel,
                r,
                &format!("{fence}{pad}"),
                &format!("{pad}{fence}"),
            );
        }
        let mut p = wrap(text, sel, r.clone(), a, b);
        if cmd == Link {
            p.selection = Selection::caret(r.end + 3);
        }
        return p;
    }
    if cmd == ClearFormat {
        for s in &md.inline_spans {
            if s.owner.start <= at && selected.end <= s.owner.end {
                r.start = r.start.min(s.owner.start);
                r.end = r.end.max(s.owner.end);
            }
        }
        return replace(r.clone(), &plain_text_slice(text, md, r));
    }
    let start = text[..at].rfind('\n').map_or(0, |p| p + 1);
    let last = if !selected.is_empty() && text[..selected.end].ends_with('\n') {
        selected.end - 1
    } else {
        selected.end
    };
    let end = text[last..].find('\n').map_or(text.len(), |i| last + i);
    let value = &text[start..end];
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    if cmd == CodeFence {
        let fence = "```";
        return edit(
            start..end,
            format!("{fence}{nl}{value}{nl}{fence}"),
            start + fence.len() + nl.len(),
        );
    }
    if cmd == Table {
        let table = ["|  |  |", "| --- | --- |", "|  |  |"].join(nl);
        return edit(selected, table, at + 2);
    }
    if cmd == HorizontalRule {
        return plan_horizontal_rule(text, start, end, nl);
    }
    if let Alert(kind) = cmd {
        return plan_alert(text, md, at, start, end, nl, kind);
    }
    if cmd == InsertParagraphBefore {
        return plan_insert_paragraph_before(text, md, at, nl);
    }
    if cmd == InsertParagraphAfter {
        return plan_insert_paragraph_after(text, md, at, nl);
    }
    if cmd == DeleteBlock {
        return plan_delete_block(text, md, at, nl);
    }
    let mut result = String::new();
    for (idx, row) in value.split('\n').enumerate() {
        if idx > 0 {
            result.push('\n');
        }
        let cr = if row.ends_with('\r') { "\r" } else { "" };
        let line = row.strip_suffix('\r').unwrap_or(row);
        let level = line.bytes().take_while(|b| *b == b'#').count();
        let level = if level <= 6 && line.as_bytes().get(level) == Some(&b' ') {
            level
        } else {
            0
        };
        let body = if level > 0 { &line[level + 1..] } else { line };
        match cmd {
            Heading(_) | Paragraph | PromoteHeading | DemoteHeading => {
                let n = match cmd {
                    Heading(n) => n.min(6) as usize,
                    PromoteHeading => {
                        if level == 0 {
                            1
                        } else {
                            level.saturating_sub(1).max(1)
                        }
                    }
                    DemoteHeading => (level + 1).min(6),
                    _ => 0,
                };
                if n > 0 {
                    result.push_str(&"#".repeat(n));
                    result.push(' ');
                }
                result.push_str(body);
                result.push_str(cr);
            }
            Quote => {
                if let Some(rest) = line.strip_prefix("> ") {
                    result.push_str(rest);
                } else {
                    result.push_str("> ");
                    result.push_str(line);
                }
                result.push_str(cr);
            }
            OrderedList | UnorderedList | TaskList => {
                let pre = parse_prefix(line);
                let existing = pre.as_ref().filter(|p| !p.marker.is_empty());
                let raw_body = existing.map_or(line, |p| &line[p.content..]);
                let task_body = existing
                    .filter(|p| !p.ordered)
                    .and_then(|_| strip_task_checkbox(raw_body));
                let is_task = task_body.is_some();
                let item_body = task_body.unwrap_or(raw_body);
                let prefix_keep =
                    existing.map_or("", |p| &line[..p.quote.len() + p.indent.len()]);
                result.push_str(prefix_keep);
                match cmd {
                    OrderedList => {
                        if !existing.is_some_and(|p| p.ordered) {
                            result.push_str(&format!("{}. ", idx + 1));
                        }
                    }
                    UnorderedList => {
                        if !existing.is_some_and(|p| !p.ordered) || is_task {
                            result.push_str("- ");
                        }
                    }
                    TaskList => {
                        if !is_task {
                            result.push_str("- [ ] ");
                        }
                    }
                    _ => unreachable!(),
                }
                result.push_str(item_body);
                result.push_str(cr);
            }
            _ => unreachable!(),
        }
    }
    replace(start..end, &result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(text: &str, sel: Selection, cmd: FormatCmd) -> (String, Selection) {
        let md = Markdown::parse(text);
        let plan = plan_format(text, sel, &md, cmd);
        let mut out = text.to_owned();
        out.replace_range(plan.range, &plan.replacement);
        (out, plan.selection)
    }

    #[test]
    fn task_list_converts_and_toggles_with_other_lists() {
        let (out, _) = apply("待办", Selection::caret(0), FormatCmd::TaskList);
        assert_eq!(out, "- [ ] 待办");

        // 任务列表再次触发则取消列表。
        let (out, _) = apply("- [ ] 待办", Selection::caret(6), FormatCmd::TaskList);
        assert_eq!(out, "待办");
        let (out, _) = apply("- [x] 完成", Selection::caret(6), FormatCmd::TaskList);
        assert_eq!(out, "完成");

        // 无序/有序列表与任务列表互转。
        let (out, _) = apply("- 项", Selection::caret(2), FormatCmd::TaskList);
        assert_eq!(out, "- [ ] 项");
        let (out, _) = apply("1. 项", Selection::caret(3), FormatCmd::TaskList);
        assert_eq!(out, "- [ ] 项");
        let (out, _) = apply("- [ ] 项", Selection::caret(6), FormatCmd::UnorderedList);
        assert_eq!(out, "- 项");
        let (out, _) = apply("- [ ] 项", Selection::caret(6), FormatCmd::OrderedList);
        assert_eq!(out, "1. 项");
    }

    #[test]
    fn horizontal_rule_avoids_setext_heading() {
        let (out, sel) = apply("", Selection::caret(0), FormatCmd::HorizontalRule);
        assert_eq!(out, "---\n\n");
        assert_eq!(sel, Selection::caret(out.len()));

        let (out, _) = apply("正文\n", Selection::caret("正文\n".len()), FormatCmd::HorizontalRule);
        assert_eq!(out, "正文\n\n---\n\n");

        let (out, _) = apply("正文", Selection::caret(0), FormatCmd::HorizontalRule);
        assert_eq!(out, "正文\n\n---\n\n");
    }

    #[test]
    fn alert_inserts_switches_and_toggles() {
        // 空行插入警告块并将光标放入正文行。
        let (out, sel) = apply("", Selection::caret(0), FormatCmd::Alert(AlertKind::Note));
        assert_eq!(out, "> [!NOTE]\n> ");
        assert_eq!(sel, Selection::caret(out.len()));

        // 普通段落包裹为警告块。
        let (out, _) = apply("提醒内容", Selection::caret(0), FormatCmd::Alert(AlertKind::Tip));
        assert_eq!(out, "> [!TIP]\n> 提醒内容");

        // 已有警告块切换类型。
        let tip = "> [!TIP]\n> 提醒内容";
        let (out, _) = apply(
            tip,
            Selection::caret(tip.find("提醒").unwrap()),
            FormatCmd::Alert(AlertKind::Warning),
        );
        assert_eq!(out, "> [!WARNING]\n> 提醒内容");

        // 再次点击同类型移除 `[!WARNING]` 头行。
        let warn = "> [!WARNING]\n> 提醒内容";
        let (out, _) = apply(
            warn,
            Selection::caret(warn.find("提醒").unwrap()),
            FormatCmd::Alert(AlertKind::Warning),
        );
        assert_eq!(out, "> 提醒内容");

        // 普通引用升级为警告块。
        let (out, _) = apply("> 引用文本", Selection::caret(2), FormatCmd::Alert(AlertKind::Caution));
        assert_eq!(out, "> [!CAUTION]\n> 引用文本");
    }

    #[test]
    fn insert_paragraph_before_and_after_top_blocks() {
        let (out, sel) = apply("# 标题", Selection::caret(2), FormatCmd::InsertParagraphBefore);
        assert_eq!(out, "\n\n# 标题");
        assert_eq!(sel, Selection::caret(0));

        let (out, sel) = apply("# 标题", Selection::caret(2), FormatCmd::InsertParagraphAfter);
        assert_eq!(out, "# 标题\n\n");
        assert_eq!(sel, Selection::caret(out.len()));

        // 多行代码块下方插入段落时跳过整块而不是插进代码中间。
        let code = "```rust\nlet a = 1;\n```\n\n下一段";
        let (out, sel) = apply(code, Selection::caret(10), FormatCmd::InsertParagraphAfter);
        assert_eq!(out, "```rust\nlet a = 1;\n```\n\n\n\n下一段");
        assert_eq!(sel, Selection::caret("```rust\nlet a = 1;\n```\n\n".len()));
    }

    #[test]
    fn delete_block_removes_multiline_blocks_and_collapses_gaps() {
        // 中间代码块整体删除并收拢空行。
        let doc = "前段\n\n```rust\nfn main() {}\n```\n\n后段";
        let caret_in_code = doc.find("main").unwrap();
        let (out, sel) = apply(doc, Selection::caret(caret_in_code), FormatCmd::DeleteBlock);
        assert_eq!(out, "前段\n\n后段");
        assert_eq!(sel, Selection::caret("前段\n\n".len()));

        // 首块删除后光标落到文首。
        let (out, sel) = apply("# 首块\n\n正文", Selection::caret(2), FormatCmd::DeleteBlock);
        assert_eq!(out, "正文");
        assert_eq!(sel, Selection::caret(0));

        // 末块删除后向前收拢空行。
        let (out, sel) = apply("前段\n\n> 引用\n> 第二行", Selection::caret(10), FormatCmd::DeleteBlock);
        assert_eq!(out, "前段");
        assert_eq!(sel, Selection::caret("前段".len()));

        // 唯一块删除后清空文档。
        let (out, sel) = apply("| A | B |\n| --- | --- |\n| 1 | 2 |", Selection::caret(4), FormatCmd::DeleteBlock);
        assert_eq!(out, "");
        assert_eq!(sel, Selection::caret(0));
    }
}
