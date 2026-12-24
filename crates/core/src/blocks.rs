//! 以源文字节区间组织递归容器，顶层条目直接对应虚拟列表。
use std::collections::BTreeSet;

use crate::{BlockKind, Markdown, Span};
/// 源码行与超长段落的分页共享字节步长，避免重复排版同一片文字。
pub const ROW_CHUNK_BYTES: usize = 768;
/// 单个列表分片最多保留的直接子项数。
pub const LIST_CHUNK_ITEMS: usize = 64;
/// 单个虚拟列表项允许的最大源文行数，超出时对列表、引用与展开详情块做递归拆分。
pub const CONTAINER_CHUNK_LINES: usize = 64;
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

impl BlockMetrics {
    /// 按文本缩放系数等比缩放全部垂直块间距，下限 0.25 避免间距塌缩。
    pub fn scaled(scale: f32) -> Self {
        let factor = if scale.is_finite() {
            scale.max(0.25)
        } else {
            1.0
        };
        let base = Self::default();
        Self {
            heading: base.heading * factor,
            paragraph: base.paragraph * factor,
            list_item: base.list_item * factor,
            code: base.code * factor,
            toc: base.toc * factor,
        }
    }
}

/// 判断 `<details ...>` 首行标签是否带有 `open` 布尔属性（大小写不敏感）。
pub fn details_has_open_attr(open_line: &str) -> bool {
    let trimmed = open_line.trim();
    let Some(rest) = trimmed.strip_prefix('<').and_then(|s| s.strip_suffix('>')) else {
        return false;
    };
    let mut parts = rest.split_ascii_whitespace();
    let Some(tag) = parts.next() else {
        return false;
    };
    if !tag.eq_ignore_ascii_case("details") {
        return false;
    }
    parts.any(|attr| {
        let name = attr.split('=').next().unwrap_or(attr);
        name.eq_ignore_ascii_case("open")
    })
}

/// 综合 HTML `open` 属性与用户切换集合（异或语义）计算 `<details>` 当前是否展开。
pub fn is_details_expanded(open_line: &str, start: usize, toggled: &BTreeSet<usize>) -> bool {
    details_has_open_attr(open_line) ^ toggled.contains(&start)
}

/// 按块类型与度量配置返回 `(段前外边距, 段后外边距)`。
pub fn margins_for(kind: TopBlockKind, metrics: &BlockMetrics) -> (f32, f32) {
    use TopBlockKind::*;
    match kind {
        // GitHub 主题对六级标题统一使用 1rem 上下外边距。
        Heading(_) | Rule => (metrics.heading, metrics.heading),
        // 对齐 Typora `.footnotes { margin-top: 1em; margin-bottom: 1em; }`（0.9rem 的 1em = 14.4px@16px）
        // 与 `.footnotes + .footnotes { margin-top: 0; }`（相邻折叠后仍保留前项 margin-bottom = 1em）。
        ListItem { .. } => (metrics.list_item, metrics.list_item),
        FootnoteDef | LinkDef => {
            let fn_gap = metrics.heading * 0.9;
            (fn_gap, fn_gap)
        }
        Code | CodeChunk { .. } | Math | Html => (metrics.code, metrics.code),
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
    QuoteChunk {
        alert: Option<AlertKind>,
        first: bool,
    },
    Code,
    Table,
    Rule,
    Empty,
    ListChunk { ordered: bool },
    CodeChunk {
        first: bool,
        last: bool,
    },
    Alert(AlertKind),
    Toc,
    FootnoteDef,
    /// 引用式链接定义 `[label]: dest "title"`（弱化小字号块）。
    LinkDef,
    Details,
    DetailsHeader,
    DetailsFooter,
    ImageBlock,
    Math,
    Html,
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
        Self::build_with_open_details(text, md, metrics, &BTreeSet::new())
    }

    pub fn build_with_open_details(
        text: &str,
        md: &Markdown,
        metrics: &BlockMetrics,
        open_details: &BTreeSet<usize>,
    ) -> Self {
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
                BlockKind::Quote => md
                    .alert_for_quote(b.range.start)
                    .map_or(K::Quote, |a| K::Alert(a.kind)),
                BlockKind::FootnoteDef => K::FootnoteDef,
                BlockKind::LinkDef => K::LinkDef,
                BlockKind::Paragraph if raw.eq_ignore_ascii_case("[toc]") => K::Toc,
                BlockKind::Paragraph if raw.starts_with("[^") && raw.contains("]:") => {
                    K::FootnoteDef
                }
                BlockKind::Math => K::Math,
                BlockKind::Html => K::Html,
                BlockKind::Paragraph if md.is_block_picture_line(b.range.start, b.range.end) => {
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
        for n in roots {
            for i in next..n.first_line {
                // 首尾分隔行已由块间距表示，无需额外的空节点。
                let separator = (next > 0 && i == next)
                    || (i + 1 == n.first_line && (next == 0 || n.first_line - next >= 3));
                if !separator || !text[pos(i)..pos(i + 1)].trim().is_empty() {
                    items.push(node(K::Empty, i, i));
                }
            }
            next = n.last_line + 1;
            items.push(n);
        }
        for i in next..starts.len() {
            let empty_slice = text[pos(i)..pos(i + 1)].trim().is_empty();
            // 文末单个换行符不产生幽灵 Empty 块；纯换行文档 `"\n"` 仅保留首行供输入。
            if i + 1 == starts.len()
                && text[pos(i)..].is_empty()
                && ((next > 0 && starts.len() == next + 1) || (next == 0 && i == 1))
            {
                continue;
            }
            // 文末首个空行是分隔符；全空文档保留首行供输入。
            if i + 1 < starts.len()
                && ((next > 0 && i == next) || (next == 0 && i == 1))
                && empty_slice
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
            let is_open_details = raw.len() >= 9
                && raw.starts_with('<')
                && raw.ends_with('>')
                && raw[1..].len() >= 7
                && raw.as_bytes()[1..8].eq_ignore_ascii_case(b"details")
                && matches!(raw.as_bytes().get(8), Some(b'>' | b' ' | b'\t'));
            if is_open_details && item.first_line + 1 < starts.len() {
                let summary = text[pos(item.first_line + 1)..pos(item.first_line + 2)]
                    .trim()
                    .to_ascii_lowercase();
                opening = (summary.starts_with("<summary") && summary.ends_with("</summary>"))
                    .then_some(index);
            } else if raw.eq_ignore_ascii_case("</details>") && let Some(start) = opening.take() {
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
                    // 脚注定义内部多段落与内嵌块保持适中且均衡的垂直间距。
                    (Some(K::FootnoteDef), K::Paragraph) => {
                        (metrics.list_item, metrics.list_item)
                    }
                    (Some(K::FootnoteDef), K::Code) => {
                        (metrics.paragraph, metrics.list_item)
                    }
                    _ => margins_for(n.kind, metrics),
                };
                n.gap_before = match (parent_kind, previous) {
                    (Some(K::ListItem { .. } | K::FootnoteDef), None)
                        if n.first_line > parent_first_line =>
                    {
                        metrics.list_item
                    }
                    (_, Some(p)) => f32::max(p, before),
                    (_, None) => 0.,
                };
                previous = Some(after);
                gaps(&mut n.children, Some(n.kind), n.first_line, metrics);
            }
        }
        // 先在完整语义树上计算节点间距，再做容器拆分与扁平化，避免拆散后丢失父子排版语义。
        gaps(&mut items, None, 0, metrics);

        struct BuildCtx<'a> {
            text: &'a str,
            md: &'a Markdown,
            starts: &'a [usize],
            open_details: &'a BTreeSet<usize>,
        }
        impl<'a> BuildCtx<'a> {
            fn pos(&self, i: usize) -> usize {
                self.starts.get(i).copied().unwrap_or(self.text.len())
            }
            fn line_node(&self, kind: TopBlockKind, first_line: usize, last_line: usize) -> TopBlock {
                TopBlock {
                    kind,
                    first_line,
                    last_line,
                    range: self.pos(first_line)..self.pos(last_line + 1),
                    gap_before: 0.,
                    children: vec![],
                }
            }
        }

        fn span_lines(node: &TopBlock) -> usize {
            node.last_line.saturating_sub(node.first_line) + 1
        }

        fn emit_gap_lines(
            from: usize,
            to: usize,
            pending_gap: &mut Option<f32>,
            ctx: &BuildCtx<'_>,
            out: &mut Vec<TopBlock>,
        ) {
            for line in from..to {
                let range = ctx.pos(line)..ctx.pos(line + 1);
                let kind = if ctx.text.get(range.clone()).is_some_and(|s| s.trim().is_empty()) {
                    TopBlockKind::Empty
                } else {
                    TopBlockKind::Paragraph
                };
                let mut block = ctx.line_node(kind, line, line);
                block.range = range;
                block.gap_before = pending_gap.take().unwrap_or(0.);
                out.push(block);
            }
        }

        fn emit_container_children(
            parent: TopBlock,
            inherited_gap: f32,
            ctx: &BuildCtx<'_>,
            out: &mut Vec<TopBlock>,
        ) {
            let parent_start = parent.range.start;
            let parent_first = parent.first_line;
            let parent_last = parent.last_line;
            let mut next_line = parent_first;
            let mut pending_gap = Some(inherited_gap);
            for mut child in parent.children {
                if next_line < child.first_line {
                    emit_gap_lines(next_line, child.first_line, &mut pending_gap, ctx, out);
                    next_line = child.first_line;
                }
                if child.first_line == parent_first
                    && next_line == parent_first
                    && child.range.start > parent_start
                {
                    child.range.start = parent_start;
                }
                let child_last = child.last_line;
                let extra = pending_gap.take().unwrap_or(0.);
                emit_node(child, extra, ctx, out);
                next_line = next_line.max(child_last + 1);
            }
            if next_line <= parent_last {
                emit_gap_lines(next_line, parent_last + 1, &mut pending_gap, ctx, out);
            }
        }

        fn flush_list_batch(
            ordered: bool,
            batch: &mut Vec<TopBlock>,
            batch_gap: &mut Option<f32>,
            ctx: &BuildCtx<'_>,
            out: &mut Vec<TopBlock>,
        ) {
            if batch.is_empty() {
                return;
            }
            let children = std::mem::take(batch);
            let first_line = children[0].first_line;
            let last_line = children.last().unwrap().last_line;
            let mut chunk = ctx.line_node(TopBlockKind::ListChunk { ordered }, first_line, last_line);
            chunk.gap_before = batch_gap
                .take()
                .unwrap_or(0.)
                .max(children[0].gap_before);
            chunk.children = children;
            chunk.children[0].gap_before = 0.;
            out.push(chunk);
        }

        fn emit_code(mut n: TopBlock, effective_gap: f32, ctx: &BuildCtx<'_>, out: &mut Vec<TopBlock>) {
            let code = ctx
                .md
                .code_block_at(n.range.start)
                .or_else(|| ctx.md.code_block_at(ctx.pos(n.first_line + 1).saturating_sub(1)));
            // Mermaid 图表与 ` ```math ` 公式块需要按完整块统一渲染，不能按 128 行拆成多个 CodeChunk。
            let is_atomic_special = code.is_some_and(|c| {
                c.is_math_fence()
                    || c.language
                        .as_deref()
                        .is_some_and(|lang| lang.eq_ignore_ascii_case("mermaid"))
            });
            let open = usize::from(code.is_some_and(|c| c.fenced));
            let close = usize::from(code.is_some_and(|c| c.close_line.is_some()));
            let begin = n.first_line + open;
            let end = (n.last_line + 1).saturating_sub(close);
            if is_atomic_special || end.saturating_sub(begin) <= 128 {
                n.gap_before = effective_gap;
                out.push(n);
                return;
            }
            for (ix, body) in (begin..end).step_by(128).enumerate() {
                let is_first = ix == 0;
                let is_last = body + 128 >= end;
                let first = if is_first { n.first_line } else { body };
                let last = if is_last {
                    n.last_line
                } else {
                    body + 127
                };
                let mut chunk = ctx.line_node(
                    TopBlockKind::CodeChunk {
                        first: is_first,
                        last: is_last,
                    },
                    first,
                    last,
                );
                if is_first {
                    chunk.gap_before = effective_gap;
                }
                out.push(chunk);
            }
        }

        fn emit_paragraph(mut n: TopBlock, effective_gap: f32, ctx: &BuildCtx<'_>, out: &mut Vec<TopBlock>) {
            if n.children.is_empty() && n.range.len() > ROW_CHUNK_BYTES * 4 {
                let mut start = n.range.start;
                let mut first = true;
                while start < n.range.end {
                    let line = ctx.starts.partition_point(|p| *p <= start).saturating_sub(1);
                    let next = ctx.pos(line + 1).min(n.range.end);
                    let mut end = (ctx.pos(line)
                        + ((start - ctx.pos(line)) / ROW_CHUNK_BYTES + 4) * ROW_CHUNK_BYTES)
                        .min(next);
                    while !ctx.text.is_char_boundary(end) {
                        end -= 1;
                    }
                    let mut page = ctx.line_node(n.kind, line, line);
                    page.range = start..end;
                    if first {
                        page.gap_before = effective_gap;
                        first = false;
                    }
                    out.push(page);
                    start = end;
                }
            } else {
                n.gap_before = effective_gap;
                out.push(n);
            }
        }

        fn emit_quote(mut n: TopBlock, effective_gap: f32, ctx: &BuildCtx<'_>, out: &mut Vec<TopBlock>) {
            let alert = match n.kind {
                TopBlockKind::Alert(a) => Some(a),
                _ => None,
            };
            if span_lines(&n) <= CONTAINER_CHUNK_LINES {
                n.gap_before = effective_gap;
                out.push(n);
                return;
            }
            let quote_first = n.first_line;
            let quote_last = n.last_line;
            let quote_start = n.range.start;
            let quote_end = n.range.end;
            // 把引用内可能超大的子块先拆平，再按行数上限聚合为连续 QuoteChunk，保持左边框无缝衔接。
            let mut inner_flat = Vec::new();
            let children = std::mem::take(&mut n.children);
            for child in children {
                let gap = child.gap_before;
                emit_node(child, gap, ctx, &mut inner_flat);
            }
            let mut chunks: Vec<Vec<TopBlock>> = Vec::new();
            let mut cur: Vec<TopBlock> = Vec::new();
            let mut cur_first = quote_first;
            for item in inner_flat {
                let next_span = item.last_line.saturating_sub(cur_first) + 1;
                if !cur.is_empty() && next_span > CONTAINER_CHUNK_LINES {
                    cur_first = item.first_line;
                    chunks.push(std::mem::take(&mut cur));
                }
                if cur.is_empty() {
                    cur_first = item.first_line;
                }
                cur.push(item);
            }
            if !cur.is_empty() {
                chunks.push(cur);
            }
            if chunks.is_empty() {
                for first_line in (quote_first..=quote_last).step_by(CONTAINER_CHUNK_LINES) {
                    let last_line = (first_line + CONTAINER_CHUNK_LINES - 1).min(quote_last);
                    let first = first_line == quote_first;
                    let mut chunk = ctx.line_node(
                        TopBlockKind::QuoteChunk { alert, first },
                        first_line,
                        last_line,
                    );
                    if first {
                        chunk.range.start = quote_start;
                        chunk.gap_before = effective_gap;
                    }
                    if last_line == quote_last {
                        chunk.range.end = quote_end;
                    }
                    out.push(chunk);
                }
                return;
            }
            let total = chunks.len();
            let mut prev_end_line = quote_first;
            for (ix, children) in chunks.into_iter().enumerate() {
                let first = ix == 0;
                let last = ix + 1 == total;
                let first_line = if first { quote_first } else { prev_end_line };
                let last_line = if last {
                    quote_last
                } else {
                    children.last().unwrap().last_line
                };
                prev_end_line = last_line + 1;
                let mut chunk = ctx.line_node(
                    TopBlockKind::QuoteChunk { alert, first },
                    first_line,
                    last_line,
                );
                if first {
                    chunk.range.start = quote_start;
                    chunk.gap_before = effective_gap;
                }
                if last {
                    chunk.range.end = quote_end;
                }
                chunk.children = children;
                out.push(chunk);
            }
        }

        fn emit_node(
            mut n: TopBlock,
            inherited_gap: f32,
            ctx: &BuildCtx<'_>,
            out: &mut Vec<TopBlock>,
        ) {
            use TopBlockKind as K;
            let effective_gap = inherited_gap.max(n.gap_before);
            let lines = span_lines(&n);
            match n.kind {
                K::List { ordered } | K::ListChunk { ordered } => {
                    if n.children.is_empty()
                        || (n.children.len() <= LIST_CHUNK_ITEMS && lines <= CONTAINER_CHUNK_LINES)
                    {
                        n.gap_before = effective_gap;
                        out.push(n);
                        return;
                    }
                    let children = std::mem::take(&mut n.children);
                    let mut batch: Vec<TopBlock> = Vec::new();
                    let mut batch_lines = 0usize;
                    let mut batch_gap = Some(effective_gap);
                    for item in children {
                        let item_lines = span_lines(&item);
                        if item_lines > CONTAINER_CHUNK_LINES {
                            flush_list_batch(ordered, &mut batch, &mut batch_gap, ctx, out);
                            batch_lines = 0;
                            let item_gap = batch_gap.take().unwrap_or(0.).max(item.gap_before);
                            emit_container_children(item, item_gap, ctx, out);
                        } else {
                            if !batch.is_empty()
                                && (batch.len() >= LIST_CHUNK_ITEMS
                                    || batch_lines + item_lines > CONTAINER_CHUNK_LINES)
                            {
                                flush_list_batch(ordered, &mut batch, &mut batch_gap, ctx, out);
                                batch_lines = 0;
                            }
                            if batch.is_empty() && batch_gap.is_none() {
                                batch_gap = Some(item.gap_before);
                            }
                            batch_lines += item_lines;
                            batch.push(item);
                        }
                    }
                    flush_list_batch(ordered, &mut batch, &mut batch_gap, ctx, out);
                }
                K::ListItem { .. } => {
                    if n.children.is_empty() || lines <= CONTAINER_CHUNK_LINES {
                        n.gap_before = effective_gap;
                        out.push(n);
                    } else {
                        emit_container_children(n, effective_gap, ctx, out);
                    }
                }
                K::Quote | K::Alert(_) => emit_quote(n, effective_gap, ctx, out),
                K::Details => {
                    let open_line = &ctx.text[ctx.pos(n.first_line)..ctx.pos(n.first_line + 1)];
                    if !is_details_expanded(open_line, n.range.start, ctx.open_details)
                        || lines <= CONTAINER_CHUNK_LINES
                    {
                        n.gap_before = effective_gap;
                        out.push(n);
                        return;
                    }
                    let header_last = (n.first_line + 1).min(n.last_line);
                    let mut header = ctx.line_node(K::DetailsHeader, n.first_line, header_last);
                    header.range.start = n.range.start;
                    header.gap_before = effective_gap;
                    out.push(header);
                    let body_first = n.first_line + 2;
                    let closing_line = n.last_line;
                    let closing_end = n.range.end;
                    let mut next_line = body_first;
                    for child in std::mem::take(&mut n.children) {
                        if next_line < child.first_line {
                            let mut none_gap = None;
                            emit_gap_lines(next_line, child.first_line, &mut none_gap, ctx, out);
                        }
                        let child_last = child.last_line;
                        emit_node(child, 0., ctx, out);
                        next_line = next_line.max(child_last + 1);
                    }
                    if next_line < closing_line {
                        let mut none_gap = None;
                        emit_gap_lines(next_line, closing_line, &mut none_gap, ctx, out);
                    }
                    let mut footer = ctx.line_node(K::DetailsFooter, closing_line, closing_line);
                    footer.range.end = closing_end;
                    out.push(footer);
                }
                K::Code => emit_code(n, effective_gap, ctx, out),
                K::Empty | K::Paragraph => emit_paragraph(n, effective_gap, ctx, out),
                _ => {
                    n.gap_before = effective_gap;
                    out.push(n);
                }
            }
        }

        let ctx = BuildCtx {
            text,
            md,
            starts: &starts,
            open_details,
        };
        let mut flat = Vec::with_capacity(items.len());
        for n in items {
            let gap = n.gap_before;
            emit_node(n, gap, &ctx, &mut flat);
        }
        let mut items = flat;
        for i in 1..items.len() {
            let (prev, cur) = items.split_at_mut(i);
            let p = &prev[i - 1];
            let n = &mut cur[0];
            // 连续同组切片或同行分片无缝衔接；真实文末空段保留段前间距。
            if p.last_line == n.first_line
                || (matches!(n.kind, K::CodeChunk { first: false, .. })
                    && matches!(p.kind, K::CodeChunk { .. })
                    && p.range.end == n.range.start)
                || matches!(n.kind, K::QuoteChunk { first: false, .. })
                || n.kind == K::DetailsFooter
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

    /// 大文档快速首开建树：可选复用前缀已解析结果，其余部分仅按 `\n` 线性扫描切块（不经 `pulldown_cmark`）。
    pub fn build_fast_plain(
        text: &str,
        prefix: Option<(&Markdown, usize)>,
        metrics: &BlockMetrics,
        open_details: &BTreeSet<usize>,
    ) -> Self {
        use TopBlockKind as K;

        let mut items = Vec::new();
        let (tail_start, mut line, mut pending_gap, mut in_paragraph) =
            if let Some((md, cut)) = prefix.filter(|(_, c)| *c > 0 && *c <= text.len()) {
                let mut prefix_tree =
                    Self::build_with_open_details(&text[..cut], md, metrics, open_details);
                let prefix_lines = text[..cut].bytes().filter(|&b| b == b'\n').count();
                if prefix_tree.items.last().is_some_and(|b| {
                    b.kind == K::Empty && b.range == (cut..cut) && b.first_line == prefix_lines
                }) {
                    prefix_tree.items.pop();
                }
                let gap = (!prefix_tree.items.is_empty()).then_some(metrics.paragraph);
                items = prefix_tree.items;
                (cut, prefix_lines, gap, false)
            } else {
                (0, 0, None, false)
            };

        if text.is_empty() {
            items.push(TopBlock {
                range: 0..0,
                first_line: 0,
                last_line: 0,
                gap_before: 0.0,
                kind: K::Empty,
                children: Vec::new(),
            });
            return Self { items };
        }

        let mut pos = tail_start;
        let mut iter = text[tail_start..].split_inclusive('\n').peekable();
        while let Some(raw) = iter.next() {
            let line_start = pos;
            let line_end = pos + raw.len();
            pos = line_end;
            let is_blank = raw.trim().is_empty();
            if is_blank {
                let next_nonblank = iter.peek().is_some_and(|n| !n.trim().is_empty());
                if in_paragraph && next_nonblank {
                    in_paragraph = false;
                    pending_gap = Some(pending_gap.unwrap_or(0.0).max(metrics.paragraph));
                } else {
                    in_paragraph = false;
                    items.push(TopBlock {
                        range: line_start..line_end,
                        first_line: line,
                        last_line: line,
                        gap_before: pending_gap.take().unwrap_or(0.0),
                        kind: K::Empty,
                        children: Vec::new(),
                    });
                }
            } else {
                in_paragraph = true;
                Self::push_plain_line_chunks(
                    text,
                    line,
                    line_start..line_end,
                    pending_gap.take().unwrap_or(0.0),
                    &mut items,
                );
            }
            line += 1;
        }
        if (text.ends_with("\n\n") || text.ends_with("\r\n\r\n"))
            && items.last().is_none_or(|b| b.range.end < text.len())
        {
            items.push(TopBlock {
                range: text.len()..text.len(),
                first_line: line,
                last_line: line,
                gap_before: metrics.paragraph,
                kind: K::Empty,
                children: Vec::new(),
            });
        }
        Self { items }
    }

    fn push_plain_line_chunks(
        text: &str,
        line: usize,
        span: Span,
        first_gap: f32,
        out: &mut Vec<TopBlock>,
    ) {
        let chunk_cap = ROW_CHUNK_BYTES * 4;
        if span.len() <= chunk_cap {
            out.push(TopBlock {
                range: span,
                first_line: line,
                last_line: line,
                gap_before: first_gap,
                kind: TopBlockKind::Paragraph,
                children: Vec::new(),
            });
            return;
        }
        let mut start = span.start;
        let mut first = true;
        while start < span.end {
            let mut end = (start + chunk_cap).min(span.end);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            out.push(TopBlock {
                range: start..end,
                first_line: line,
                last_line: line,
                gap_before: if first { first_gap } else { 0.0 },
                kind: TopBlockKind::Paragraph,
                children: Vec::new(),
            });
            first = false;
            start = end;
        }
    }

    /// 巨型文档行级增量更新：仅重建 `[first_line..=new_last_line]` 涉及的纯文本块，返回 `(旧替换区间, 新条目数)`，避免整篇重解析与克隆。
    pub fn splice_plain_lines(
        &mut self,
        old_first_line: usize,
        old_last_line: usize,
        doc: &crate::Document,
        new_last_line: usize,
        byte_delta: isize,
        line_delta: isize,
        metrics: &BlockMetrics,
    ) -> (Span, usize) {
        let start_ix = self
            .items
            .partition_point(|b| b.last_line < old_first_line);
        let mut end_ix = start_ix;
        while end_ix < self.items.len() && self.items[end_ix].first_line <= old_last_line {
            end_ix += 1;
        }
        // 尽量回退/覆盖同组首行前一个兄弟块，保证超长行分块完整。
        let cover_first = self
            .items
            .get(start_ix)
            .map_or(old_first_line, |b| b.first_line.min(old_first_line));
        let cover_last = end_ix
            .checked_sub(1)
            .and_then(|i| self.items.get(i))
            .map_or(new_last_line, |b| {
                let shifted_last = b.last_line.saturating_add_signed(line_delta);
                shifted_last.max(new_last_line)
            });

        let mut replacement = Vec::new();
        let prev_nonempty = start_ix
            .checked_sub(1)
            .and_then(|i| self.items.get(i))
            .is_some_and(|b| b.kind != TopBlockKind::Empty);
        let mut pending_gap = None;
        let doc_lines = doc.line_count();
        for line in cover_first..=cover_last.min(doc_lines.saturating_sub(1)) {
            let line_start = doc.line_start(line);
            let line_end = if line + 1 < doc_lines {
                doc.line_start(line + 1)
            } else {
                doc.len()
            };
            if line_start == line_end {
                replacement.push(TopBlock {
                    range: line_start..line_end,
                    first_line: line,
                    last_line: line,
                    gap_before: 0.0,
                    kind: TopBlockKind::Empty,
                    children: Vec::new(),
                });
            } else if doc.is_blank_line(line) {
                if line == cover_first && prev_nonempty {
                    pending_gap = Some(metrics.paragraph);
                } else {
                    replacement.push(TopBlock {
                        range: line_start..line_end,
                        first_line: line,
                        last_line: line,
                        gap_before: pending_gap.take().unwrap_or(0.0),
                        kind: TopBlockKind::Empty,
                        children: Vec::new(),
                    });
                }
            } else {
                let text = doc.slice(line_start..line_end);
                let gap = pending_gap.take().unwrap_or(0.0);
                let base = replacement.len();
                Self::push_plain_line_chunks(&text, line, 0..text.len(), gap, &mut replacement);
                for item in &mut replacement[base..] {
                    item.range.start += line_start;
                    item.range.end += line_start;
                }
            }
        }

        fn shift_node(node: &mut TopBlock, byte_delta: isize, line_delta: isize) {
            node.range.start = node.range.start.saturating_add_signed(byte_delta);
            node.range.end = node.range.end.saturating_add_signed(byte_delta);
            node.first_line = node.first_line.saturating_add_signed(line_delta);
            node.last_line = node.last_line.saturating_add_signed(line_delta);
            for child in &mut node.children {
                shift_node(child, byte_delta, line_delta);
            }
        }
        for tail in &mut self.items[end_ix..] {
            shift_node(tail, byte_delta, line_delta);
        }
        let new_count = replacement.len();
        self.items.splice(start_ix..end_ix, replacement);
        (start_ix..end_ix, new_count)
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
    fn giant_single_list_item_is_flattened_for_virtual_list() {
        let mut text = String::from("- <role>\n  intro\n\n");
        for i in 0..40 {
            text.push_str(&format!(
                "  ## Section {i}\n\n  Paragraph {i}\n\n  - sub a\n  - sub b\n\n  ```css\n  .a {{ color: red; }}\n  ```\n\n"
            ));
        }
        let tree = BlockTree::build(&text, &Markdown::parse(&text));
        assert!(tree.items.len() > 80, "items={}", tree.items.len());
        assert_eq!(tree.items[0].range.start, 0);
        for pair in tree.items.windows(2) {
            assert!(pair[0].range.start <= pair[1].range.start);
            assert!(pair[0].last_line <= pair[1].first_line);
        }
        let mid = text.find("## Section 20").unwrap();
        let idx = tree.item_for_offset(mid);
        assert_eq!(tree.items[idx].kind, TopBlockKind::Heading(2));
        assert!(tree.items[idx].gap_before >= 16.0);
    }

    #[test]
    fn large_quote_and_expanded_details_and_nested_code_chunk() {
        let mut quote = String::from("> [!NOTE]\n");
        for i in 0..45 {
            quote.push_str(&format!("> paragraph {i}\n>\n"));
        }
        let tq = BlockTree::build(&quote, &Markdown::parse(&quote));
        assert!(tq.items.len() >= 2);
        assert_eq!(
            tq.items[0].kind,
            TopBlockKind::QuoteChunk {
                alert: Some(AlertKind::Note),
                first: true
            }
        );
        assert_eq!(
            tq.items[1].kind,
            TopBlockKind::QuoteChunk {
                alert: Some(AlertKind::Note),
                first: false
            }
        );
        assert_eq!(tq.items[1].gap_before, 0.0);

        let mut details = String::from("<details>\n<summary>展开</summary>\n\n");
        for i in 0..40 {
            details.push_str(&format!("段落 {i}\n\n"));
        }
        details.push_str("</details>");
        let md_details = Markdown::parse(&details);
        let collapsed = BlockTree::build(&details, &md_details);
        assert_eq!(collapsed.items.len(), 1);
        assert_eq!(collapsed.items[0].kind, TopBlockKind::Details);

        let mut open = BTreeSet::new();
        open.insert(0);
        let expanded = BlockTree::build_with_open_details(
            &details,
            &md_details,
            &BlockMetrics::default(),
            &open,
        );
        assert!(expanded.items.len() > 20);
        assert_eq!(expanded.items[0].kind, TopBlockKind::DetailsHeader);
        assert_eq!(expanded.items.last().unwrap().kind, TopBlockKind::DetailsFooter);

        let nested_code = format!("- title\n\n  ```rust\n{}  ```\n", "  let x = 1;\n".repeat(130));
        let tc = BlockTree::build(&nested_code, &Markdown::parse(&nested_code));
        let code_chunks: Vec<_> = tc
            .items
            .iter()
            .filter(|n| matches!(n.kind, TopBlockKind::CodeChunk { .. }))
            .collect();
        assert_eq!(code_chunks.len(), 2);
        assert_eq!(
            code_chunks[0].kind,
            TopBlockKind::CodeChunk {
                first: true,
                last: false,
            }
        );
        assert_eq!(
            code_chunks[1].kind,
            TopBlockKind::CodeChunk {
                first: false,
                last: true,
            }
        );
        assert_eq!(code_chunks[1].gap_before, 0.0);

        // 超过 256 行的顶层代码块应拆出首/中/尾三段连续分片且相邻分片零间距。
        let huge_code = format!("```rust\n{}```\n", "let x = 1;\n".repeat(300));
        let th = BlockTree::build(&huge_code, &Markdown::parse(&huge_code));
        let huge_chunks: Vec<_> = th
            .items
            .iter()
            .filter(|n| matches!(n.kind, TopBlockKind::CodeChunk { .. }))
            .collect();
        assert_eq!(huge_chunks.len(), 3);
        assert_eq!(
            huge_chunks[0].kind,
            TopBlockKind::CodeChunk {
                first: true,
                last: false,
            }
        );
        assert_eq!(
            huge_chunks[1].kind,
            TopBlockKind::CodeChunk {
                first: false,
                last: false,
            }
        );
        assert_eq!(huge_chunks[1].gap_before, 0.0);
        assert_eq!(
            huge_chunks[2].kind,
            TopBlockKind::CodeChunk {
                first: false,
                last: true,
            }
        );
        assert_eq!(huge_chunks[2].gap_before, 0.0);

        let long_mermaid = format!(
            "```mermaid\ngraph TD\n{}```",
            "    A --> B\n".repeat(140)
        );
        let tm = BlockTree::build(&long_mermaid, &Markdown::parse(&long_mermaid));
        assert_eq!(tm.items.len(), 1);
        assert_eq!(tm.items[0].kind, TopBlockKind::Code);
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

    #[test]
    fn scaled_block_metrics_preserve_proportions_and_guard_bounds() {
        let base = BlockMetrics::default();
        let doubled = BlockMetrics::scaled(2.0);
        assert_eq!(doubled.heading, base.heading * 2.0);
        assert_eq!(doubled.paragraph, base.paragraph * 2.0);
        assert_eq!(doubled.list_item, base.list_item * 2.0);
        assert_eq!(doubled.code, base.code * 2.0);
        assert_eq!(doubled.toc, base.toc * 2.0);

        let tiny = BlockMetrics::scaled(0.0);
        assert_eq!(tiny.heading, base.heading * 0.25);
        assert_eq!(BlockMetrics::scaled(f32::NAN), base);
    }

    #[test]
    fn fast_plain_and_splice_plain_lines_preserve_offsets() {
        let mut src = String::from("# 标题\n\n");
        for i in 0..50 {
            src.push_str(&format!("line {i}\n"));
        }
        src.push_str("\n\nlast line\n");
        let cut = crate::prefix_boundary(&src, 32).max(0);
        let prefix_md = (cut > 0).then(|| crate::Markdown::parse(&src[..cut]));
        let prefix = prefix_md.as_ref().map(|md| (md, cut));
        let metrics = BlockMetrics::default();
        let mut tree = BlockTree::build_fast_plain(&src, prefix, &metrics, &BTreeSet::new());
        assert!(!tree.items.is_empty());
        assert_eq!(tree.items[0].range.start, 0);
        assert_eq!(tree.items.last().unwrap().range.end, src.len());
        for w in tree.items.windows(2) {
            assert!(w[0].range.end <= w[1].range.start);
            assert!(w[0].last_line <= w[1].first_line);
        }

        // 在第 10 行插入一行，仅局部重算受影响行并正确平移后续偏移。
        let mut doc = crate::Document::new(&src);
        let line10 = doc.line_start(10);
        doc.edit(
            line10..line10,
            "inserted\n",
            crate::Selection::caret(line10),
            crate::Selection::caret(line10 + 9),
        );
        let (old_splice, new_count) =
            tree.splice_plain_lines(10, 10, &doc, 11, 9, 1, &metrics);
        assert_eq!(old_splice.len(), 1);
        assert_eq!(new_count, 2);
        assert_eq!(tree.items.last().unwrap().range.end, doc.len());
        for w in tree.items.windows(2) {
            assert!(w[0].range.end <= w[1].range.start);
            assert!(w[0].last_line <= w[1].first_line);
        }
    }

    #[test]
    fn blank_lines_and_eof_newline_map_one_to_one() {
        let count_empty = |t: &BlockTree| {
            t.items
                .iter()
                .filter(|b| b.kind == TopBlockKind::Empty)
                .count()
        };

        // 文末单个换行符不生成多余幽灵 Empty 块
        let single_nl = BlockTree::build("第一段\n", &Markdown::parse("第一段\n"));
        assert_eq!(single_nl.items.len(), 1);
        assert_eq!(count_empty(&single_nl), 0);

        // 文末两个换行符产生 1 个真实可编辑 Empty 块并保留段前距
        let two_nl = BlockTree::build("第一段\n\n", &Markdown::parse("第一段\n\n"));
        assert_eq!(two_nl.items.len(), 2);
        assert_eq!(two_nl.items[1].kind, TopBlockKind::Empty);
        assert_eq!(two_nl.items[1].gap_before, PARAGRAPH_GAP);

        // 文末三个换行符产生 2 个真实 Empty 块
        let three_nl = BlockTree::build("第一段\n\n\n", &Markdown::parse("第一段\n\n\n"));
        assert_eq!(count_empty(&three_nl), 2);
        assert_eq!(three_nl.items[1].gap_before, PARAGRAPH_GAP);
        assert_eq!(three_nl.items[2].gap_before, PARAGRAPH_GAP);

        // 段间空行精确 1:1
        assert_eq!(count_empty(&BlockTree::build("A\n\nB", &Markdown::parse("A\n\nB"))), 0);
        assert_eq!(
            count_empty(&BlockTree::build("A\n\n\n\nB", &Markdown::parse("A\n\n\n\nB"))),
            1
        );
        assert_eq!(
            count_empty(&BlockTree::build(
                "A\n\n\n\n\nB",
                &Markdown::parse("A\n\n\n\n\nB")
            )),
            2
        );

        // 全空 / 纯换行文档
        assert_eq!(count_empty(&BlockTree::build("", &Markdown::parse(""))), 1);
        assert_eq!(count_empty(&BlockTree::build("\n", &Markdown::parse("\n"))), 1);
        assert_eq!(count_empty(&BlockTree::build("\n\n", &Markdown::parse("\n\n"))), 2);

        // 快速建树在单换行结尾时不追加幽灵空块
        let metrics = BlockMetrics::default();
        let fast_single = BlockTree::build_fast_plain("第一段\n", None, &metrics, &BTreeSet::new());
        assert_eq!(count_empty(&fast_single), 0);
        let fast_double =
            BlockTree::build_fast_plain("第一段\n\n", None, &metrics, &BTreeSet::new());
        assert_eq!(count_empty(&fast_double), 1);
    }
}
