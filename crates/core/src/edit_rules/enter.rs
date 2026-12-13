//! 回车分块、自动闭合围栏/表格、列表续写与退出容器规则。

use super::{EditPlan, apply_renumber_tail, edit, replace};
use crate::{Continuation, Markdown, Selection, continuation, dedent_line, indent_step, parse_prefix};

pub fn plan_enter(text: &str, sel: Selection, md: &Markdown, soft: bool) -> EditPlan {
    let r = sel.range();
    let at = r.start;
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let line = text[start..end].trim_end_matches('\r');
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    // 元数据保留当前缩进，列表和引用标记均按 YAML 原文处理。
    if md.front_matter.as_ref().is_some_and(|block| block.contains(&at))
        && !md.front_matter_fence(start)
    {
        let indent: String = text[start..at]
            .chars()
            .take_while(|c| matches!(c, ' ' | '\t'))
            .collect();
        return replace(r, &format!("{nl}{indent}"));
    }
    if soft {
        // 引用的软换行延续当前引用层级，代码正文中的大于号保持字面含义。
        if md.quote_depth(start) > 0
            && md.code_block_at(at.saturating_sub(1)).is_none()
            && let Some(prefix) = parse_prefix(line)
        {
            return replace(r, &format!("{nl}{}", prefix.quote));
        }
        return replace(r, nl);
    }
    let t = line.trim();
    if at == start + line.len() && r.is_empty() {
        let fence = t
            .as_bytes()
            .first()
            .filter(|&&b| matches!(b, b'`' | b'~'))
            .map_or(0, |&b| t.bytes().take_while(|&c| c == b).count());
        let closing = if t == "---" && start == 0 || t == "$$" {
            Some(t)
        } else if fence >= 3
            && md
                .code_block_at(at.saturating_sub(1))
                .is_some_and(|b| b.open_line.start == start && b.close_line.is_none())
        {
            Some(&t[..fence])
        } else {
            None
        };
        if let Some(close) = closing {
            return edit(r, format!("{nl}{nl}{close}"), at + nl.len());
        }
    }
    if md
        .code_block_at(at.saturating_sub(1))
        .is_some_and(|b| b.content.start <= at && at <= b.content.end)
    {
        return replace(r, nl);
    }
    if at == start + line.len()
        && md.tables.iter().all(|v| !v.contains(&start))
        && let Some(inner) = t.strip_prefix('|').and_then(|v| v.strip_suffix('|'))
        && !inner.trim().is_empty()
    {
        let mut escaped = false;
        let mut count = 1;
        for ch in inner.chars() {
            if ch == '|' && !escaped {
                count += 1;
            }
            escaped = ch == '\\' && !escaped;
        }
        let rule = format!("|{}", " --- |".repeat(count));
        return edit(
            r,
            format!("{nl}{rule}{nl}|{}", "  |".repeat(count)),
            at + 2 * nl.len() + rule.len() + 2,
        );
    }
    if let Some(pre) = parse_prefix(line) {
        let content = &line[pre.content..];
        let task = content.starts_with("[ ] ")
            || content.starts_with("[x] ")
            || content.starts_with("[X] ");
        if !pre.has_content || task && content[4..].trim().is_empty() {
            if let Some((p, n)) = dedent_line(line, start, indent_step(line)) {
                return edit(p..p + n, "", at.saturating_sub(n));
            }
            // 空引用段退出时把前一行的引用分隔符还原为空行。
            if pre.marker.is_empty()
                && let Some(before) = text[..start].strip_suffix(nl)
            {
                let previous_start = before.rfind('\n').map_or(0, |i| i + 1);
                if before[previous_start..].trim_end() == pre.quote.trim_end() {
                    return replace(previous_start..start + line.len(), nl);
                }
            }
            let keep = if pre.marker.is_empty() {
                ""
            } else {
                &pre.quote
            };
            return replace(start..start + line.len(), keep);
        }
        // 引用内另起一段时，空的引用标记行分隔前后两段。
        if pre.marker.is_empty() && !pre.quote.is_empty() {
            return replace(
                r,
                &format!("{nl}{}{nl}{}", pre.quote.trim_end(), pre.quote),
            );
        }
        if let Some(Continuation::Prefix(next)) = continuation(line) {
            let mut plan = replace(r, &format!("{nl}{next}{}", if task { "[ ] " } else { "" }));
            if pre.ordered && plan.range.end <= start + line.len() {
                apply_renumber_tail(
                    text,
                    start + line.len(),
                    &pre,
                    pre.number.unwrap_or(1).saturating_add(2),
                    &mut plan,
                );
            }
            return plan;
        }
    }
    if at == md.live_content_start(start, line) && md.heading_prefix_range(start, line).is_some() {
        return edit(start..start, format!("{nl}{nl}"), start);
    }
    replace(r, &format!("{nl}{nl}"))
}
