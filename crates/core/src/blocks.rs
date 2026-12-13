//! 以源文字节区间组织递归容器，顶层条目直接对应虚拟列表。
use crate::{BlockKind, Markdown, Span};
/// 源码行与超长段落的分页共享字节步长，避免重复排版同一片文字。
pub const ROW_CHUNK_BYTES: usize = 768;
/// 相邻段落之间的默认间距（Typora 默认主题为 0.8em）。
pub const PARAGRAPH_GAP: f32 = 12.8;
/// 列表项之间的默认垂直间距（对齐 Typora `li p { margin: 0.5rem 0; }`）。
pub const LIST_ITEM_GAP: f32 = 8.0;

/// 块级垂直外边距配置，默认对齐 Typora GitHub 主题像素值。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlockMetrics {
    pub heading: f32,
    pub paragraph: f32,
    pub list_item: f32,
    pub code: f32,
    pub toc: f32,
}

impl Default for BlockMetrics {
    fn default() -> Self {
        Self {
            heading: 16.0,
            paragraph: PARAGRAPH_GAP,
            list_item: LIST_ITEM_GAP,
            code: 15.0,
            toc: 20.0,
        }
    }
}

/// 按块类型与度量配置返回 `(段前外边距, 段后外边距)`。
pub fn margins_for(kind: TopBlockKind, metrics: &BlockMetrics) -> (f32, f32) {
    use TopBlockKind::*;
    match kind {
        // GitHub 主题对六级标题统一使用 1rem 上下外边距。
        Heading(_) | Rule => (metrics.heading, metrics.heading),
        // 对齐 Typora `li p { margin: 0.5rem 0; }`：列表项间距 8px。
        ListItem { .. } | FootnoteDef => (metrics.list_item, metrics.list_item),
        Code | CodeChunk | MathPlaceholder => (metrics.code, metrics.code),
        Toc => (metrics.toc, metrics.toc),
        FrontMatter => (0., metrics.heading),
        // 可编辑空段沿用正文间距，输入首字时保持原位。
        Empty | _ => (metrics.paragraph, metrics.paragraph),
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopBlockKind {
    FrontMatter,
    Heading(u8),
    Paragraph,
    List { ordered: bool },
    ListItem { ordered: bool },
    Quote,
    Code,
    Table,
    Rule,
    Empty,
    ListChunk { ordered: bool },
    CodeChunk,
    Alert(AlertKind),
    Toc,
    FootnoteDef,
    Details,
    ImageBlock,
    MathPlaceholder,
}
#[derive(Debug, Clone)]
pub struct TopBlock {
    pub range: Span,
    pub first_line: usize,
    pub last_line: usize,
    pub gap_before: f32,
    pub kind: TopBlockKind,
    pub children: Vec<TopBlock>,
}
#[derive(Default, Debug, Clone)]
pub struct BlockTree {
    pub items: Vec<TopBlock>,
}
impl TopBlockKind {
    #[allow(dead_code)]
    fn margins(self) -> (f32, f32) {
        margins_for(self, &BlockMetrics::default())
    }
}
impl BlockTree {
    /// 在已解析结构上平移组合区间，预编辑文本本身不会改变容器种类。
    pub fn shift_edit(
        &mut self,
        range: Span,
        inserted: usize,
        first: usize,
        last: usize,
        added_lines: usize,
    ) {
        let bytes = inserted as isize - range.len() as isize;
        let lines = added_lines as isize - (last - first) as isize;
        fn shift(
            nodes: &mut [TopBlock],
            r: &Span,
            bytes: isize,
            first: usize,
            last: usize,
            lines: isize,
        ) {
            let index = nodes.partition_point(|n| n.range.end < r.start);
            for n in &mut nodes[index..] {
                let map = |x: usize| {
                    if x >= r.end {
                        x.saturating_add_signed(bytes)
                    } else {
                        x.min(r.start)
                    }
                };
                if n.range.start > r.start {
                    n.range.start = map(n.range.start);
                }
                let end = n.range.end;
                n.range.end = if end >= r.start {
                    map(end).max(n.range.start)
                } else {
                    end
                };
                if n.first_line > last {
                    n.first_line = n.first_line.saturating_add_signed(lines);
                } else if n.first_line > first {
                    n.first_line = first;
                }
                if n.last_line >= last {
                    n.last_line = n.last_line.saturating_add_signed(lines).max(n.first_line);
                } else if n.last_line > first {
                    n.last_line = first;
                }
                shift(&mut n.children, r, bytes, first, last, lines);
            }
        }
        shift(&mut self.items, &range, bytes, first, last, lines);
    }
    pub fn item_for_offset(&self, offset: usize) -> usize {
        self.items
            .partition_point(|b| b.range.start <= offset)
            .saturating_sub(1)
    }
    pub fn build(text: &str, md: &Markdown) -> Self {
        Self::build_with_metrics(text, md, &BlockMetrics::default())
    }

    pub fn build_with_metrics(text: &str, md: &Markdown, metrics: &BlockMetrics) -> Self {
        use TopBlockKind as K;
        let starts: Vec<_> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(p, _)| p + 1))
            .collect();
        let pos = |i: usize| starts.get(i).copied().unwrap_or(text.len());
        let node = |kind, first_line, last_line| TopBlock {
            kind,
            first_line,
            last_line,
            range: pos(first_line)..pos(last_line + 1),
            gap_before: 0.,
            children: vec![],
        };
        let mut nodes = Vec::new();
        for b in &md.blocks {
            let Some(raw) = text.get(b.range.clone()) else {
                continue;
            };
            let raw = raw.trim();
            let kind = match b.kind {
                BlockKind::Heading(n) => K::Heading(n),
                BlockKind::FrontMatter => K::FrontMatter,
                BlockKind::List { ordered } => K::List { ordered },
                BlockKind::ListItem { ordered } => K::ListItem { ordered },
                BlockKind::Code => K::Code,
                BlockKind::Rule => K::Rule,
                BlockKind::Table => K::Table,
                BlockKind::Quote => {
                    match raw
                        .lines()
                        .next()
                        .unwrap_or("")
                        .trim_start_matches('>')
                        .trim()
                    {
                        "[!NOTE]" => K::Alert(AlertKind::Note),
                        "[!TIP]" => K::Alert(AlertKind::Tip),
                        "[!IMPORTANT]" => K::Alert(AlertKind::Important),
                        "[!WARNING]" => K::Alert(AlertKind::Warning),
                        "[!CAUTION]" => K::Alert(AlertKind::Caution),
                        _ => K::Quote,
                    }
                }
                BlockKind::Paragraph if raw.eq_ignore_ascii_case("[toc]") => K::Toc,
                BlockKind::Paragraph if raw.starts_with("[^") && raw.contains("]:") => {
                    K::FootnoteDef
                }
                BlockKind::Paragraph if raw.starts_with("$$") && raw.ends_with("$$") => {
                    K::MathPlaceholder
                }
                BlockKind::Paragraph
                    if raw.starts_with("![")
                        && md.is_block_picture_line(b.range.start, b.range.end) =>
                {
                    K::ImageBlock
                }
                _ => K::Paragraph,
            };
            let mut n = node(kind, b.first_line, b.last_line);
            n.range = b.range.clone();
            nodes.push(n);
        }
        nodes.sort_by_key(|n| {
            (
                n.range.start,
                std::cmp::Reverse(n.range.end),
                match n.kind {
                    K::Quote | K::Alert(_) | K::FootnoteDef => 0,
                    K::List { .. } => 1,
                    K::ListItem { .. } => 2,
                    _ => 3,
                },
            )
        });
        let mut stack: Vec<TopBlock> = vec![];
        let mut roots = vec![];
        fn pop(stack: &mut Vec<TopBlock>, roots: &mut Vec<TopBlock>) {
            let child = stack.pop().unwrap();
            if let Some(parent) = stack.last_mut() {
                parent.children.push(child)
            } else {
                roots.push(child)
            }
        }
        for n in nodes {
            while stack
                .last()
                .is_some_and(|p| p.range.end <= n.range.start || p.range.end < n.range.end)
            {
                pop(&mut stack, &mut roots);
            }
            stack.push(n);
        }
        while !stack.is_empty() {
            pop(&mut stack, &mut roots);
        }
        let mut items = vec![];
        let mut next = 0;
        for mut n in roots {
            for i in next..n.first_line {
                // 首尾分隔行已由块间距表示，无需额外的空节点。
                let separator = (next > 0 && i == next)
                    || (i + 1 == n.first_line && (next == 0 || n.first_line - next >= 3));
                if !separator || !text[pos(i)..pos(i + 1)].trim().is_empty() {
                    items.push(node(K::Empty, i, i));
                }
            }
            next = n.last_line + 1;
            match n.kind {
                K::List { ordered } if n.children.len() > 64 => {
                    let children = std::mem::take(&mut n.children);
                    let mut iter = children.into_iter().peekable();
                    while iter.peek().is_some() {
                        let children: Vec<_> = iter.by_ref().take(64).collect();
                        let mut chunk = node(
                            K::ListChunk { ordered },
                            children[0].first_line,
                            children.last().unwrap().last_line,
                        );
                        chunk.children = children;
                        items.push(chunk);
                    }
                }
                K::Code => {
                    let code = md.code_block_at(n.range.start);
                    let open = usize::from(code.is_some_and(|c| c.fenced));
                    let close = usize::from(code.is_some_and(|c| c.close_line.is_some()));
                    let begin = n.first_line + open;
                    let end = (n.last_line + 1).saturating_sub(close);
                    if end.saturating_sub(begin) <= 128 {
                        items.push(n);
                        continue;
                    }
                    for body in (begin..end).step_by(128) {
                        let first = if body == begin { n.first_line } else { body };
                        let last = if body + 128 >= end {
                            n.last_line
                        } else {
                            body + 127
                        };
                        items.push(node(K::CodeChunk, first, last));
                    }
                }
                _ => items.push(n),
            }
        }
        for i in next..starts.len() {
            // 文末首个空行是分隔符；全空文档保留首行供输入。
            if i + 1 < starts.len() && ((next > 0 && i == next) || (next == 0 && i == 1))
                && text[pos(i)..pos(i + 1)].trim().is_empty()
            {
                continue;
            }
            items.push(node(K::Empty, i, i));
        }
        // 仅组合带独立 summary 行且闭合的详情块，代码围栏保持普通代码。
        let mut groups = Vec::new();
        let mut opening = None;
        for (index, item) in items.iter().enumerate() {
            if !matches!(item.kind, K::Paragraph | K::Empty) { continue; }
            let raw = text[pos(item.first_line)..pos(item.first_line + 1)].trim();
            if raw == "<details>" {
                let summary = text[pos(item.first_line + 1)..pos(item.first_line + 2)].trim();
                opening = (summary.starts_with("<summary>") && summary.ends_with("</summary>")).then_some(index);
            } else if raw == "</details>" && let Some(start) = opening.take() {
                groups.push((start, index));
            }
        }
        for (start, end) in groups.into_iter().rev() {
            let mut group = node(K::Details, items[start].first_line, items[end].last_line);
            let first_body = group.first_line + 2;
            group.children = items[start..=end].iter().filter(|child| {
                child.first_line >= first_body && child.last_line < group.last_line
            }).cloned().collect();
            items.splice(start..=end, [group]);
        }
        fn gaps(
            nodes: &mut [TopBlock],
            parent_kind: Option<TopBlockKind>,
            parent_first_line: usize,
            metrics: &BlockMetrics,
        ) {
            let mut previous = None;
            for n in nodes {
                let (before, after) = match (parent_kind, n.kind) {
                    // 列表项内部的段落与嵌套列表遵循 Typora `li p { margin: 0.5rem 0 }` / `li>ul { margin: 0 }`。
                    (Some(K::ListItem { .. }), K::Paragraph) => {
                        (metrics.list_item, metrics.list_item)
                    }
                    (Some(K::ListItem { .. }), K::List { .. }) => (0., 0.),
                    _ => margins_for(n.kind, metrics),
                };
                n.gap_before = match (parent_kind, previous) {
                    (Some(K::ListItem { .. }), None) if n.first_line > parent_first_line => {
                        metrics.list_item
                    }
                    (_, Some(p)) => f32::max(p, before),
                    (_, None) => 0.,
                };
                previous = Some(after);
                gaps(&mut n.children, Some(n.kind), n.first_line, metrics);
            }
        }
        // 压力样本可能把整份文档放在同一段内。每页最多放四个长行片段。
        let mut pages = Vec::with_capacity(items.len());
        for n in items {
            if matches!(n.kind, K::Empty | K::Paragraph)
                && n.children.is_empty()
                && n.range.len() > ROW_CHUNK_BYTES * 4
            {
                let mut start = n.range.start;
                while start < n.range.end {
                    let line = starts.partition_point(|p| *p <= start).saturating_sub(1);
                    let next = pos(line + 1).min(n.range.end);
                    let mut end = (pos(line)
                        + ((start - pos(line)) / ROW_CHUNK_BYTES + 4) * ROW_CHUNK_BYTES)
                        .min(next);
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    let mut page = node(n.kind, line, line);
                    page.range = start..end;
                    pages.push(page);
                    start = end;
                }
            } else {
                pages.push(n);
            }
        }
        let mut items = pages;
        gaps(&mut items, None, 0, metrics);
        for i in 1..items.len() {
            let (prev, cur) = items.split_at_mut(i);
            let p = &prev[i - 1];
            let n = &mut cur[0];
            // 文末一个换行是段内续行，无需段前距。
            if (n.kind == K::Empty && n.range.is_empty() && n.first_line == p.last_line + 1)
                || p.last_line == n.first_line
                || (n.kind == K::CodeChunk && p.kind == n.kind && p.range.end == n.range.start)
            {
                n.gap_before = 0.;
            } else if matches!(n.kind, K::ListChunk { .. })
                && p.kind == n.kind
                && p.range.end == n.range.start
            {
                n.gap_before = metrics.list_item;
            }
        }
        Self { items }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_and_chunked() {
        let text = "> - item\n>   - child\n\ntext";
        let t = BlockTree::build(text, &Markdown::parse(text));
        assert_eq!(t.items.len(), 2);
        assert!(!t.items[0].children.is_empty());

        let nested = "* a\n* b\n  * b1\n  * b2\n* c";
        let t = BlockTree::build(nested, &Markdown::parse(nested));
        let outer = &t.items[0].children;
        assert_eq!(outer[0].gap_before, 0.);
        assert_eq!(outer[1].gap_before, 8.);
        assert_eq!(outer[1].children[0].gap_before, 8.);
        assert_eq!(outer[1].children[0].children[0].gap_before, 0.);
        assert_eq!(outer[1].children[0].children[1].gap_before, 8.);
        assert_eq!(outer[2].gap_before, 8.);

        let text = "- abc\n".repeat(130);
        let t = BlockTree::build(&text, &Markdown::parse(&text));
        assert_eq!(t.items[1].children.len(), 64);
        assert_eq!(t.items[1].gap_before, 8.);
        assert_eq!(t.item_for_offset(64 * 6), 1);
    }

    #[test]
    fn custom_block_metrics_override_collapsed_gaps() {
        let metrics = BlockMetrics {
            heading: 24.0,
            paragraph: 10.0,
            list_item: 6.0,
            code: 18.0,
            toc: 28.0,
        };
        let text = "# 标题\n\n正文\n\n```\ncode\n```\n";
        let tree = BlockTree::build_with_metrics(text, &Markdown::parse(text), &metrics);
        assert_eq!(tree.items[0].gap_before, 0.0);
        assert_eq!(tree.items[1].gap_before, 24.0);
        assert_eq!(tree.items[2].gap_before, 18.0);
        assert_eq!(margins_for(TopBlockKind::Toc, &metrics), (28.0, 28.0));
        assert_eq!(
            margins_for(TopBlockKind::Empty, &BlockMetrics::default()),
            (PARAGRAPH_GAP, PARAGRAPH_GAP)
        );
    }
}
