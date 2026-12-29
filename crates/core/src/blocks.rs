//! 以源文字节区间组织递归容器，顶层条目直接对应虚拟列表。
use std::collections::BTreeSet;

use crate::{BlockKind, Markdown, Span};
/// 源码行与超长段落的分页共享字节步长（8 KiB），避免常见 base64/长链接被拆块，同时限制极端巨型单行的排版开销。
pub const ROW_CHUNK_BYTES: usize = 8192;
/// 单个列表分片最多保留的直接子项数。
pub const LIST_CHUNK_ITEMS: usize = 64;
/// 单个虚拟列表项允许的最大源文行数，超出时对列表、引用与展开详情块做递归拆分。
pub const CONTAINER_CHUNK_LINES: usize = 64;
/// 超过该源文行数的 GFM 表格自动按行拆分为连续 `TableChunk` 接入虚拟列表。
pub const TABLE_CHUNK_THRESHOLD: usize = 40;
/// 单个 `TableChunk` 承载的数据行数（首片额外包含表头行）。
pub const TABLE_CHUNK_ROWS: usize = 32;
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

/// 唯一单一事实来源：判断处于连续空行区间 `first..end`（总行数 `total_lines`）内的第 `line` 行
/// 在实时模式下是否为**可见的独立空段**（线性 `k - 1` 模型：每个连续空行段扣除 1 行段落分隔符，其余全为可见空段）。
///
/// - 全空文档（`first == 0 && end == total_lines`）：`""` 与 `"\n"` 均显示 1 个空段，`"\n\n"` 显示 2 个，`"\n\n\n"` 显示 3 个；
/// - 文档头部空行（`first == 0 && end < total_lines`）：保留末尾 1 行作分隔，`k` 个空行显示 `k - 1` 个（`"\nB"`→0，`"\n\nB"`→1，`"\n\n\nB"`→2）；
/// - 文档尾部空行（`first > 0 && end == total_lines`）：隐藏首行作分隔，`k` 个空行显示 `k - 1` 个（`"A\n"`→0，`"A\n\n"`→1，`"A\n\n\n"`→2）；
/// - 两块之间空行（`first > 0 && end < total_lines`）：隐藏首行作分隔，`k` 个空行显示 `k - 1` 个
///   （`"A\n\nB"`→0，`"A\n\n\nB"`→1，`"A\n\n\n\nB"`→2，`"A\n\n\n\n\n\n\nB"`→5）。
#[inline]
pub fn is_blank_line_visible_in_run(
    line: usize,
    first: usize,
    end: usize,
    total_lines: usize,
) -> bool {
    if line < first || line >= end || total_lines == 0 {
        return false;
    }
    match (first == 0, end == total_lines) {
        (true, true) => line == 0 || line + 1 < end,
        (true, false) => line + 1 < end,
        (false, true) | (false, false) => line > first,
    }
}

/// 判断第 `line` 行是否为实时模式下应隐藏的「块间/文首/文末分隔空行」。
///
/// 仅向前后扫描当前连续空行边界，时间复杂度为 O(当前连续空行数)，无堆分配；
/// 供 `BlockTree` 与桌面端 `layout::is_live_hidden_line` 共用，保证 100% 逐行一致。
/// 非空行始终返回 `false`；字面块（代码块/公式块/HTML 块/FrontMatter）内部行由调用方豁免。
pub fn is_live_separator_blank_line(
    is_blank: impl Fn(usize) -> bool,
    line: usize,
    total_lines: usize,
) -> bool {
    if line >= total_lines || !is_blank(line) {
        return false;
    }
    let run = blank_line_run(&is_blank, line, total_lines);
    !is_blank_line_visible_in_run(line, run.start, run.end, total_lines)
}

/// 判断一行在剥离可选引用前缀后是否为带前导缩进空白的列表空续行（区别于顶层 `""` 或纯引用空行 `"> "`）。
pub fn is_indented_list_blank_line(raw: &str) -> bool {
    let body = raw.trim_end_matches(['\r', '\n']);
    if body.is_empty() {
        return false;
    }
    if body.bytes().all(|b| b == b' ' || b == b'\t') {
        return true;
    }
    crate::list::parse_prefix(body)
        .is_some_and(|pre| pre.marker.is_empty() && !pre.quote.is_empty() && !pre.indent.is_empty() && !pre.has_content)
}

/// 判断处于连续空行段内的活跃/可见空行是否应呈现新段落段距（线性 `k - 1` 步进）：
/// - 首空行（`line == first`，如第 1 次 `Shift+Enter` 软换行）返回 `false`（紧贴上一可见行，`0px`）；
/// - 第 2 行及之后（`line > first`）均返回 `true`（呈现标准段落段距）。
pub fn active_blank_needs_paragraph_gap(
    is_blank: impl Fn(usize) -> bool,
    line: usize,
    total_lines: usize,
) -> bool {
    if line >= total_lines || !is_blank(line) {
        return false;
    }
    let first = blank_line_run(&is_blank, line, total_lines).start;
    blank_gap_parity(line, first)
}

fn blank_gap_parity(line: usize, first: usize) -> bool {
    line > first
}

fn blank_line_run(is_blank: &impl Fn(usize) -> bool, line: usize, total_lines: usize) -> Span {
    let mut first = line;
    while first > 0 && is_blank(first - 1) {
        first -= 1;
    }
    let mut end = line + 1;
    while end < total_lines && is_blank(end) {
        end += 1;
    }
    first..end
}

/// 顺序遍历时，同一连续空行段只扫描一次边界。
pub(crate) fn live_separator_lines(
    is_blank: impl Fn(usize) -> bool,
    lines: Span,
    total_lines: usize,
) -> impl Iterator<Item = (usize, bool)> {
    live_blank_line_layout(is_blank, lines, total_lines).map(|(line, hidden, _)| (line, hidden))
}

/// 顺序遍历同一段空行时复用区间，同时给出可见性与段距奇偶。
pub(crate) fn live_blank_line_layout(
    is_blank: impl Fn(usize) -> bool,
    lines: Span,
    total_lines: usize,
) -> impl Iterator<Item = (usize, bool, bool)> {
    let mut run = 0..0;
    lines.map(move |line| {
        let (hidden, paragraph_gap) = blank_line_layout_at(&is_blank, line, total_lines, &mut run);
        (line, hidden, paragraph_gap)
    })
}

fn blank_line_layout_at(
    is_blank: &impl Fn(usize) -> bool,
    line: usize,
    total_lines: usize,
    run: &mut Span,
) -> (bool, bool) {
    if !run.contains(&line) {
        if line >= total_lines || !is_blank(line) {
            return (false, false);
        }
        *run = blank_line_run(is_blank, line, total_lines);
    }
    let hidden = !is_blank_line_visible_in_run(line, run.start, run.end, total_lines);
    (hidden, blank_gap_parity(line, run.start))
}

/// 顺序查找容器中的可见空段，连续分隔行共用一次边界扫描。
pub(crate) fn visible_gap_lines<'a>(
    text: &'a str,
    starts: &'a [usize],
    gap: Span,
    bounds: Span,
    quote_depth: usize,
) -> impl Iterator<Item = usize> + 'a {
    let first = bounds.start;
    let lines = gap.start.saturating_sub(first)..gap.end.min(bounds.end).saturating_sub(first);
    let is_gap = move |line: usize| {
        let line = first + line;
        let end = starts.get(line + 1).copied().unwrap_or(text.len());
        let raw = &text[starts[line]..end];
        if quote_depth == 0 {
            raw.trim().is_empty()
        } else {
            crate::list::is_pure_quote_blank_line(raw)
                && crate::list::quote_depth_of(raw) == quote_depth
        }
    };
    live_separator_lines(is_gap, lines, bounds.len())
        .filter_map(move |(line, hidden)| (!hidden && is_gap(line)).then_some(first + line))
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
    TableChunk {
        first: bool,
        last: bool,
        row_start: usize,
        row_end: usize,
    },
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
        Self::build_with_active_blank(text, md, metrics, open_details, None)
    }

    /// 结合已展开 `<details>` 集合与当前活跃软换行空行（`Shift+Enter` 刚创建的待输入续行）构建顶层块树。
    pub fn build_with_active_blank(
        text: &str,
        md: &Markdown,
        metrics: &BlockMetrics,
        open_details: &BTreeSet<usize>,
        active_blank_line: Option<usize>,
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
        // 防御性归并同容器内相邻无序列表（兼容大文档局部补丁尚未触发全量解析的中间帧）。
        fn merge_adjacent_unordered_top_blocks(
            nodes: &mut Vec<TopBlock>,
            text: &str,
            starts: &[usize],
            in_quote: bool,
            active_blank_line: Option<usize>,
        ) {
            let total_lines = starts.len();
            let pos = |i: usize| starts.get(i).copied().unwrap_or(text.len());
            let line_is_blank = |i: usize| text[pos(i)..pos(i + 1)].trim().is_empty();
            let line_is_pure_quote_sep = |i: usize| {
                let trimmed = text[pos(i)..pos(i + 1)].trim();
                trimmed.contains('>') && trimmed.bytes().all(|b| matches!(b, b'>' | b' ' | b'\t'))
            };
            let mut merged: Vec<TopBlock> = Vec::with_capacity(nodes.len());
            for mut cur in nodes.drain(..) {
                let child_in_quote = in_quote || matches!(cur.kind, K::Quote | K::Alert(_));
                if !cur.children.is_empty() {
                    merge_adjacent_unordered_top_blocks(
                        &mut cur.children,
                        text,
                        starts,
                        child_in_quote,
                        active_blank_line,
                    );
                }
                if cur.kind == (K::List { ordered: false })
                    && let Some(prev) = merged.last_mut()
                    && prev.kind == (K::List { ordered: false })
                {
                    let gap_start = prev.last_line + 1;
                    let gap_end = cur.first_line;
                    let has_active_blank =
                        active_blank_line.is_some_and(|l| l >= gap_start && l < gap_end);
                    let can_merge = !has_active_blank
                        && if gap_start >= gap_end {
                            true
                        } else if in_quote {
                            gap_end - gap_start == 1 && line_is_pure_quote_sep(gap_start)
                        } else {
                            live_separator_lines(line_is_blank, gap_start..gap_end, total_lines)
                                .all(|(_, hidden)| hidden)
                        };
                    if can_merge {
                        prev.range.end = prev.range.end.max(cur.range.end);
                        prev.last_line = prev.last_line.max(cur.last_line);
                        prev.children.extend(cur.children);
                        continue;
                    }
                }
                merged.push(cur);
            }
            *nodes = merged;
        }
        merge_adjacent_unordered_top_blocks(&mut roots, text, &starts, false, active_blank_line);

        // 在间距计算前将包含可见空段的松散列表拆为 `[List, Empty, List]`，
        // 同时为引用块内的可见空引用段显式补发 `Empty` 子节点，保证 Live 渲染段距与键入文字后完全一致。
        #[derive(Clone, Copy)]
        struct QuoteCtx {
            first_line: usize,
            end_line: usize,
            depth: usize,
        }

        fn visible_gap_lines_in(
            gap_first: usize,
            gap_end: usize,
            quote_ctx: Option<QuoteCtx>,
            text: &str,
            starts: &[usize],
            active_blank_line: Option<usize>,
        ) -> Vec<usize> {
            if gap_first >= gap_end {
                return Vec::new();
            }
            let (bounds, depth) = quote_ctx.map_or((0..starts.len(), 0), |q| {
                (q.first_line..q.end_line, q.depth)
            });
            let mut out: Vec<usize> =
                visible_gap_lines(text, starts, gap_first..gap_end, bounds, depth).collect();
            if let Some(active) = active_blank_line
                && active >= gap_first
                && active < gap_end
                && !out.contains(&active)
            {
                let end = starts.get(active + 1).copied().unwrap_or(text.len());
                let raw = &text[starts[active]..end];
                let matches_gap = if depth == 0 {
                    raw.trim().is_empty()
                } else {
                    crate::list::is_pure_quote_blank_line(raw)
                        && crate::list::quote_depth_of(raw) == depth
                };
                if matches_gap {
                    let ins = out.partition_point(|&l| l < active);
                    out.insert(ins, active);
                }
            }
            out
        }

        fn split_lists_and_quote_empties(
            nodes: Vec<TopBlock>,
            quote_ctx: Option<QuoteCtx>,
            text: &str,
            starts: &[usize],
            active_blank_line: Option<usize>,
        ) -> Vec<TopBlock> {
            use TopBlockKind as K;
            let pos = |i: usize| starts.get(i).copied().unwrap_or(text.len());
            let make_empty = |line: usize| TopBlock {
                kind: K::Empty,
                first_line: line,
                last_line: line,
                range: pos(line)..pos(line + 1),
                gap_before: 0.,
                children: Vec::new(),
            };
            let gap_is_list_continuation = |gap_first: usize, gap_end: usize| -> bool {
                if gap_first >= gap_end {
                    return false;
                }
                let mut has_indented = false;
                let mut bare_run = 0usize;
                for l in gap_first..gap_end {
                    let raw = &text[pos(l)..pos(l + 1)];
                    if is_indented_list_blank_line(raw) {
                        has_indented = true;
                        bare_run = 0;
                    } else {
                        let is_bare_gap = if let Some(q) = quote_ctx {
                            crate::list::is_pure_quote_blank_line(raw)
                                && crate::list::quote_depth_of(raw) == q.depth
                        } else {
                            raw.trim().is_empty()
                        };
                        if !is_bare_gap {
                            return false;
                        }
                        bare_run += 1;
                        if bare_run >= 3 {
                            return false;
                        }
                    }
                }
                has_indented
            };
            let mut out = Vec::with_capacity(nodes.len());
            for mut n in nodes {
                match n.kind {
                    K::Quote | K::Alert(_) => {
                        let inner_ctx = QuoteCtx {
                            first_line: n.first_line,
                            end_line: n.last_line + 1,
                            depth: quote_ctx.map_or(1, |q| q.depth + 1),
                        };
                        if !n.children.is_empty() {
                            let children = split_lists_and_quote_empties(
                                std::mem::take(&mut n.children),
                                Some(inner_ctx),
                                text,
                                starts,
                                active_blank_line,
                            );
                            let mut expanded = Vec::with_capacity(children.len());
                            let mut next_line = n.first_line;
                            for child in children {
                                for vis in visible_gap_lines_in(
                                    next_line,
                                    child.first_line,
                                    Some(inner_ctx),
                                    text,
                                    starts,
                                    active_blank_line,
                                ) {
                                    expanded.push(make_empty(vis));
                                }
                                next_line = next_line.max(child.last_line + 1);
                                expanded.push(child);
                            }
                            for vis in visible_gap_lines_in(
                                next_line,
                                n.last_line + 1,
                                Some(inner_ctx),
                                text,
                                starts,
                                active_blank_line,
                            ) {
                                expanded.push(make_empty(vis));
                            }
                            n.children = expanded;
                        }
                        out.push(n);
                    }
                    K::List { ordered } => {
                        for child in &mut n.children {
                            if !child.children.is_empty() {
                                let inner_children = split_lists_and_quote_empties(
                                    std::mem::take(&mut child.children),
                                    quote_ctx,
                                    text,
                                    starts,
                                    active_blank_line,
                                );
                                // 为列表项内部子块之间（如段落与嵌套子列表之间的 `- p\n\n  \n\n  - c2`）的可见缩进空子段补发 Empty 节点。
                                let mut expanded = Vec::with_capacity(inner_children.len());
                                let mut next_line = child.first_line;
                                for sub in inner_children {
                                    if next_line < sub.first_line
                                        && gap_is_list_continuation(next_line, sub.first_line)
                                    {
                                        for vis in visible_gap_lines_in(
                                            next_line,
                                            sub.first_line,
                                            quote_ctx,
                                            text,
                                            starts,
                                            active_blank_line,
                                        ) {
                                            if is_indented_list_blank_line(
                                                &text[pos(vis)..pos(vis + 1)],
                                            ) {
                                                expanded.push(make_empty(vis));
                                            }
                                        }
                                    }
                                    next_line = next_line.max(sub.last_line + 1);
                                    expanded.push(sub);
                                }
                                child.children = expanded;
                            }
                        }
                        // 预先记录哪些相邻项之间属于带缩进空子段的列表内续行间隙，
                        // 避免前驱项吞入缩进空子段后，尾随的单个裸分隔行在线性 k-1 模型下误把列表拆为两段。
                        let cont_gaps: Vec<bool> = (0..n.children.len().saturating_sub(1))
                            .map(|i| {
                                gap_is_list_continuation(
                                    n.children[i].last_line + 1,
                                    n.children[i + 1].first_line,
                                )
                            })
                            .collect();
                        // 将紧随某列表项后的可见缩进空子段（如 `- a\n\n  \n\n- b`）挂载到前驱项尾部，避免列表分裂并保留 list_item 段距。
                        for i in 0..n.children.len().saturating_sub(1) {
                            let gap_first = n.children[i].last_line + 1;
                            let gap_end = n.children[i + 1].first_line;
                            if cont_gaps[i] {
                                let vis_indented: Vec<usize> = visible_gap_lines_in(
                                    gap_first,
                                    gap_end,
                                    quote_ctx,
                                    text,
                                    starts,
                                    active_blank_line,
                                )
                                .into_iter()
                                .filter(|&l| is_indented_list_blank_line(&text[pos(l)..pos(l + 1)]))
                                .collect();
                                if let Some(&last_vis) = vis_indented.last() {
                                    let prev_item = &mut n.children[i];
                                    if !prev_item.children.is_empty() {
                                        for vis in vis_indented {
                                            prev_item.children.push(make_empty(vis));
                                        }
                                    }
                                    prev_item.last_line = prev_item.last_line.max(last_vis);
                                    prev_item.range.end = prev_item.range.end.max(pos(last_vis + 1));
                                }
                            }
                        }
                        if n.children.len() < 2 {
                            out.push(n);
                            continue;
                        }
                        let mut has_split = false;
                        for (i, pair) in n.children.windows(2).enumerate() {
                            let gap_first = pair[0].last_line + 1;
                            let gap_end = pair[1].first_line;
                            // 列表项之间的纯缩进续行空行归属当前列表项内部，绝不把列表拆成两段顶层列表。
                            if !cont_gaps[i]
                                && !gap_is_list_continuation(gap_first, gap_end)
                                && !visible_gap_lines_in(
                                    gap_first,
                                    gap_end,
                                    quote_ctx,
                                    text,
                                    starts,
                                    None,
                                )
                                .is_empty()
                            {
                                has_split = true;
                                break;
                            }
                        }
                        if !has_split {
                            out.push(n);
                            continue;
                        }
                        let mut batch: Vec<TopBlock> = Vec::new();
                        let flush_batch = |batch: &mut Vec<TopBlock>, out: &mut Vec<TopBlock>| {
                            if batch.is_empty() {
                                return;
                            }
                            let children = std::mem::take(batch);
                            let first_line = children[0].first_line;
                            let last_line = children.last().unwrap().last_line;
                            let range =
                                children[0].range.start..children.last().unwrap().range.end;
                            out.push(TopBlock {
                                kind: K::List { ordered },
                                first_line,
                                last_line,
                                range,
                                gap_before: 0.,
                                children,
                            });
                        };
                        for (child_idx, child) in n.children.into_iter().enumerate() {
                            if let Some(prev) = batch.last() {
                                let gap_first = prev.last_line + 1;
                                let gap_end = child.first_line;
                                let vis_lines = if cont_gaps[child_idx - 1]
                                    || gap_is_list_continuation(gap_first, gap_end)
                                {
                                    Vec::new()
                                } else {
                                    visible_gap_lines_in(
                                        gap_first,
                                        gap_end,
                                        quote_ctx,
                                        text,
                                        starts,
                                        None,
                                    )
                                };
                                if !vis_lines.is_empty() {
                                    flush_batch(&mut batch, &mut out);
                                    for vis in vis_lines {
                                        out.push(make_empty(vis));
                                    }
                                }
                            }
                            batch.push(child);
                        }
                        flush_batch(&mut batch, &mut out);
                    }
                    _ => {
                        if !n.children.is_empty() {
                            n.children = split_lists_and_quote_empties(
                                std::mem::take(&mut n.children),
                                quote_ctx,
                                text,
                                starts,
                                active_blank_line,
                            );
                        }
                        out.push(n);
                    }
                }
            }
            out
        }

        roots = split_lists_and_quote_empties(roots, None, text, &starts, active_blank_line);
        let total_lines = starts.len();
        let line_is_blank = |i: usize| text[pos(i)..pos(i + 1)].trim().is_empty();
        // 已拆开的列表间空段会将同一连续空行段分成多个间隙，跨间隙保留扫描范围。
        let mut blank_run = 0..0;
        let mut append_empty_blocks = |lines: Span, items: &mut Vec<TopBlock>| {
            for line in lines {
                let (hidden, _) =
                    blank_line_layout_at(&line_is_blank, line, total_lines, &mut blank_run);
                if !hidden || active_blank_line == Some(line) {
                    items.push(node(K::Empty, line, line));
                }
            }
        };
        let mut items = vec![];
        let mut next = 0;
        for n in roots {
            append_empty_blocks(next..n.first_line, &mut items);
            next = n.last_line + 1;
            items.push(n);
        }
        append_empty_blocks(next..total_lines, &mut items);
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
        #[allow(clippy::too_many_arguments)]
        fn gaps(
            nodes: &mut [TopBlock],
            parent_kind: Option<TopBlockKind>,
            parent_first_line: usize,
            quote_ctx: Option<QuoteCtx>,
            text: &str,
            starts: &[usize],
            metrics: &BlockMetrics,
            active_blank_line: Option<usize>,
        ) {
            let pos = |i: usize| starts.get(i).copied().unwrap_or(text.len());
            let (bounds, depth) =
                quote_ctx.map_or((0..starts.len(), 0), |q| (q.first_line..q.end_line, q.depth));
            let is_blank = |line: usize| {
                let line = line + bounds.start;
                let raw = &text[pos(line)..pos(line + 1)];
                if depth == 0 {
                    raw.trim().is_empty()
                } else {
                    crate::list::is_pure_quote_blank_line(raw)
                        && crate::list::quote_depth_of(raw) == depth
                }
            };
            let mut blank_run = 0..0;
            let mut previous = None;
            let mut prev_active_blank: Option<usize> = None;
            for n in nodes {
                let raw_first = &text[pos(n.first_line)..pos(n.first_line + 1)];
                let is_indented_list_empty =
                    n.kind == K::Empty && is_indented_list_blank_line(raw_first);
                let is_soft_break_empty =
                    n.kind == K::Empty && active_blank_line == Some(n.first_line);
                let empty_needs_para_gap = if is_indented_list_empty || is_soft_break_empty {
                    let line = n.first_line - bounds.start;
                    if !blank_run.contains(&line) && is_blank(line) {
                        blank_run = blank_line_run(&is_blank, line, bounds.len());
                    }
                    blank_run.contains(&line) && blank_gap_parity(line, blank_run.start)
                } else {
                    false
                };
                let (before, after) = match (parent_kind, n.kind) {
                    // 列表项内部的段落与嵌套列表统一使用列表项间距，避免相邻子列表塌缩为 0px。
                    (Some(K::ListItem { .. }), K::Paragraph)
                    | (Some(K::ListItem { .. }), K::List { .. })
                    | (Some(K::ListItem { .. }), K::Empty) => {
                        (metrics.list_item, metrics.list_item)
                    }
                    // 脚注定义内部多段落与内嵌块保持适中且均衡的垂直间距。
                    (Some(K::FootnoteDef), K::Paragraph) => {
                        (metrics.list_item, metrics.list_item)
                    }
                    (Some(K::FootnoteDef), K::Code) => {
                        (metrics.paragraph, metrics.list_item)
                    }
                    _ => margins_for(n.kind, metrics),
                };
                // 活跃空行（刚删空正文或 Shift+Enter 驻留行）紧邻下一正文段落时，
                // 吸收紧随段落的段前距，避免删字瞬间产生“空行 + 段距”的下推跳动；光标离开后平滑展开。
                let suppress_after_active = prev_active_blank
                    .is_some_and(|prev_line| n.kind == K::Paragraph && n.first_line == prev_line + 1);
                n.gap_before = if suppress_after_active {
                    0.
                } else if is_indented_list_empty {
                    // 列表内纯缩进空续行：首行（第 1 次 Shift+Enter）紧贴（0px），第 2+ 行均呈列表段距（8px）。
                    if empty_needs_para_gap {
                        metrics.list_item
                    } else {
                        0.
                    }
                } else if is_soft_break_empty {
                    // 非列表活跃空行：首行紧贴（0px），第 2+ 行呈段落段距。
                    if empty_needs_para_gap {
                        match (parent_kind, previous) {
                            (Some(K::ListItem { .. } | K::FootnoteDef), None)
                                if n.first_line > parent_first_line =>
                            {
                                metrics.list_item
                            }
                            (_, Some(p)) => f32::max(p, before),
                            (_, None) => 0.,
                        }
                    } else {
                        0.
                    }
                } else {
                    match (parent_kind, previous) {
                        (Some(K::ListItem { .. } | K::FootnoteDef), None)
                            if n.first_line > parent_first_line =>
                        {
                            metrics.list_item
                        }
                        (_, Some(p)) => f32::max(p, before),
                        (_, None) => 0.,
                    }
                };
                previous = Some(if is_indented_list_empty {
                    metrics.list_item
                } else {
                    after
                });
                prev_active_blank = is_soft_break_empty.then_some(n.last_line);
                let child_quote_ctx = match n.kind {
                    K::Quote | K::Alert(_) => Some(QuoteCtx {
                        first_line: n.first_line,
                        end_line: n.last_line + 1,
                        depth: quote_ctx.map_or(1, |q| q.depth + 1),
                    }),
                    _ => quote_ctx,
                };
                gaps(
                    &mut n.children,
                    Some(n.kind),
                    n.first_line,
                    child_quote_ctx,
                    text,
                    starts,
                    metrics,
                    active_blank_line,
                );
            }
        }
        // 先在完整语义树上计算节点间距，再做容器拆分与扁平化，避免拆散后丢失父子排版语义。
        gaps(
            &mut items,
            None,
            0,
            None,
            text,
            &starts,
            metrics,
            active_blank_line,
        );

        struct BuildCtx<'a> {
            text: &'a str,
            md: &'a Markdown,
            starts: &'a [usize],
            open_details: &'a BTreeSet<usize>,
            metrics: &'a BlockMetrics,
            active_blank_line: Option<usize>,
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
            let total_lines = ctx.starts.len();
            let line_is_blank = |i: usize| {
                ctx.text
                    .get(ctx.pos(i)..ctx.pos(i + 1))
                    .is_some_and(|s| s.trim().is_empty())
            };
            for (line, hidden, needs_gap) in
                live_blank_line_layout(line_is_blank, from..to, total_lines)
            {
                let range = ctx.pos(line)..ctx.pos(line + 1);
                let is_blank = line_is_blank(line);
                let is_active_blank = is_blank && ctx.active_blank_line == Some(line);
                if hidden && !is_active_blank {
                    continue;
                }
                let kind = if is_blank {
                    TopBlockKind::Empty
                } else {
                    TopBlockKind::Paragraph
                };
                let mut block = ctx.line_node(kind, line, line);
                block.range = range;
                block.gap_before = if is_blank {
                    let raw = ctx.text.get(ctx.pos(line)..ctx.pos(line + 1)).unwrap_or("");
                    if is_indented_list_blank_line(raw) {
                        pending_gap.take();
                        if needs_gap {
                            ctx.metrics.list_item
                        } else {
                            0.
                        }
                    } else if is_active_blank {
                        if needs_gap {
                            pending_gap.take().unwrap_or(ctx.metrics.paragraph)
                        } else {
                            pending_gap.take();
                            0.
                        }
                    } else {
                        pending_gap.take().unwrap_or(0.)
                    }
                } else {
                    pending_gap.take().unwrap_or(0.)
                };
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

        fn emit_table(
            mut n: TopBlock,
            effective_gap: f32,
            ctx: &BuildCtx<'_>,
            out: &mut Vec<TopBlock>,
        ) {
            let total_lines = span_lines(&n);
            if total_lines <= TABLE_CHUNK_THRESHOLD {
                n.gap_before = effective_gap;
                out.push(n);
                return;
            }
            let total_rows = total_lines.saturating_sub(1);
            let first_body_rows = TABLE_CHUNK_ROWS.min(total_rows.saturating_sub(1));
            let first_last_line = (n.first_line + 1 + first_body_rows).min(n.last_line);
            let first_is_last = first_last_line == n.last_line;
            let first_row_end = 1 + first_last_line.saturating_sub(n.first_line + 1);
            let mut first_chunk = ctx.line_node(
                TopBlockKind::TableChunk {
                    first: true,
                    last: first_is_last,
                    row_start: 0,
                    row_end: first_row_end,
                },
                n.first_line,
                first_last_line,
            );
            first_chunk.range.start = n.range.start;
            if first_is_last {
                first_chunk.range.end = n.range.end;
            }
            first_chunk.gap_before = effective_gap;
            out.push(first_chunk);

            let mut line = first_last_line + 1;
            let mut row = first_row_end;
            while line <= n.last_line {
                let chunk_last = (line + TABLE_CHUNK_ROWS - 1).min(n.last_line);
                let chunk_rows = chunk_last - line + 1;
                let is_last = chunk_last == n.last_line;
                let mut chunk = ctx.line_node(
                    TopBlockKind::TableChunk {
                        first: false,
                        last: is_last,
                        row_start: row,
                        row_end: row + chunk_rows,
                    },
                    line,
                    chunk_last,
                );
                if is_last {
                    chunk.range.end = n.range.end;
                }
                chunk.gap_before = 0.;
                out.push(chunk);
                line = chunk_last + 1;
                row += chunk_rows;
            }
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
                K::Table => emit_table(n, effective_gap, ctx, out),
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
            metrics,
            active_blank_line,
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
                || (matches!(n.kind, K::TableChunk { first: false, .. })
                    && matches!(p.kind, K::TableChunk { .. })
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

        if text.is_empty() {
            return Self {
                items: vec![TopBlock {
                    range: 0..0,
                    first_line: 0,
                    last_line: 0,
                    gap_before: 0.0,
                    kind: K::Empty,
                    children: Vec::new(),
                }],
            };
        }

        let total_lines = text.bytes().filter(|&b| b == b'\n').count() + 1;
        let mut items = Vec::new();
        let (tail_start, mut line, mut pending_gap, mut pre_cut_blanks) =
            if let Some((md, cut)) = prefix.filter(|(_, c)| *c > 0 && *c <= text.len()) {
                let mut prefix_tree =
                    Self::build_with_open_details(&text[..cut], md, metrics, open_details);
                let prefix_lines = text[..cut].bytes().filter(|&b| b == b'\n').count();
                if prefix_tree.items.last().is_some_and(|b| {
                    b.kind == K::Empty && b.range == (cut..cut) && b.first_line == prefix_lines
                }) {
                    prefix_tree.items.pop();
                }
                // 统计紧邻 cut 之前属于同一连续空行段的空行数，使跨 cut 空行段与全局判定完全一致。
                let mut back_blanks = 0usize;
                let mut scan = cut;
                while scan > 0 {
                    let prev_nl = scan - 1;
                    let prev_start = text[..prev_nl].rfind('\n').map_or(0, |p| p + 1);
                    if text[prev_start..prev_nl].trim().is_empty() {
                        back_blanks += 1;
                        scan = prev_start;
                    } else {
                        break;
                    }
                }
                let gap = (!prefix_tree.items.is_empty()).then_some(metrics.paragraph);
                items = prefix_tree.items;
                (cut, prefix_lines, gap, back_blanks)
            } else {
                (0, 0, None, 0)
            };

        let flush_blank_run = |run: &mut Vec<(usize, Span)>,
                               pre_blanks: &mut usize,
                               pending_gap: &mut Option<f32>,
                               items: &mut Vec<TopBlock>| {
            if run.is_empty() {
                *pre_blanks = 0;
                return;
            }
            let run_first = run[0].0.saturating_sub(*pre_blanks);
            let run_end = run.last().unwrap().0 + 1;
            *pre_blanks = 0;
            for (l, span) in run.drain(..) {
                if is_blank_line_visible_in_run(l, run_first, run_end, total_lines) {
                    items.push(TopBlock {
                        range: span,
                        first_line: l,
                        last_line: l,
                        gap_before: pending_gap.take().unwrap_or(0.0),
                        kind: K::Empty,
                        children: Vec::new(),
                    });
                    *pending_gap = Some(metrics.paragraph);
                } else {
                    *pending_gap = Some(pending_gap.unwrap_or(0.0).max(metrics.paragraph));
                }
            }
        };

        let mut blank_run: Vec<(usize, Span)> = Vec::new();
        let mut pos = tail_start;
        for raw in text[tail_start..].split_inclusive('\n') {
            let line_start = pos;
            let line_end = pos + raw.len();
            pos = line_end;
            if raw.trim().is_empty() {
                blank_run.push((line, line_start..line_end));
            } else {
                flush_blank_run(&mut blank_run, &mut pre_cut_blanks, &mut pending_gap, &mut items);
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
        if text.ends_with('\n') {
            blank_run.push((line, text.len()..text.len()));
        }
        flush_blank_run(&mut blank_run, &mut pre_cut_blanks, &mut pending_gap, &mut items);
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
    /// 活跃软换行即使落在分隔空行上，也暂时保留可供光标停留的条目。
    #[allow(clippy::too_many_arguments)]
    pub fn splice_plain_lines(
        &mut self,
        old_first_line: usize,
        old_last_line: usize,
        doc: &crate::Document,
        new_last_line: usize,
        byte_delta: isize,
        line_delta: isize,
        metrics: &BlockMetrics,
        active_blank_line: Option<usize>,
    ) -> (Span, usize) {
        let doc_lines = doc.line_count();
        // 若边界紧邻空行段，同步扩展覆盖范围，保证同段内空行的奇偶可见性与全局一致。
        let mut eff_old_first = old_first_line;
        while eff_old_first > 0 && doc.is_blank_line(eff_old_first - 1) {
            eff_old_first -= 1;
        }
        let mut eff_new_last = new_last_line.min(doc_lines.saturating_sub(1));
        while eff_new_last + 1 < doc_lines && doc.is_blank_line(eff_new_last + 1) {
            eff_new_last += 1;
        }
        // 空行段末紧邻下一非空行时一并纳入重建，保证活跃分隔空行切换时同步刷新其段前距。
        if eff_new_last < doc_lines
            && doc.is_blank_line(eff_new_last)
            && eff_new_last + 1 < doc_lines
        {
            eff_new_last += 1;
        }
        let eff_old_last = old_last_line.max(
            eff_new_last.saturating_add_signed(-line_delta),
        );

        let start_ix = self
            .items
            .partition_point(|b| b.last_line < eff_old_first);
        let mut end_ix = start_ix;
        while end_ix < self.items.len() && self.items[end_ix].first_line <= eff_old_last {
            end_ix += 1;
        }
        // 尽量回退/覆盖同组首行前一个兄弟块，保证超长行分块完整。
        let cover_first = self
            .items
            .get(start_ix)
            .map_or(eff_old_first, |b| b.first_line.min(eff_old_first));
        let cover_last = end_ix
            .checked_sub(1)
            .and_then(|i| self.items.get(i))
            .map_or(eff_new_last, |b| {
                let shifted_last = b.last_line.saturating_add_signed(line_delta);
                shifted_last.max(eff_new_last)
            });

        let mut replacement = Vec::new();
        let mut pending_gap = (start_ix > 0 && cover_first > 0 && doc.is_blank_line(cover_first))
            .then_some(metrics.paragraph);
        let lines = cover_first..(cover_last + 1).min(doc_lines);
        for (line, hidden, needs_gap) in
            live_blank_line_layout(|l| doc.is_blank_line(l), lines, doc_lines)
        {
            let line_start = doc.line_start(line);
            let line_end = if line + 1 < doc_lines {
                doc.line_start(line + 1)
            } else {
                doc.len()
            };
            if doc.is_blank_line(line) {
                if hidden && active_blank_line != Some(line) {
                    pending_gap = Some(pending_gap.unwrap_or(0.0).max(metrics.paragraph));
                } else {
                    let gap_before = if active_blank_line == Some(line) {
                        if needs_gap {
                            pending_gap.take().unwrap_or(metrics.paragraph)
                        } else {
                            pending_gap.take();
                            0.0
                        }
                    } else {
                        pending_gap.take().unwrap_or(0.0)
                    };
                    replacement.push(TopBlock {
                        range: line_start..line_end,
                        first_line: line,
                        last_line: line,
                        gap_before,
                        kind: TopBlockKind::Empty,
                        children: Vec::new(),
                    });
                    // 活跃空行临时占位时若紧贴下一非空行，不叠加段后距；后方若仍有隐藏空行则会自动恢复段距。
                    pending_gap = if active_blank_line == Some(line) {
                        None
                    } else {
                        Some(metrics.paragraph)
                    };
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
    fn long_blank_run_is_scanned_once() {
        let total = 10_001;
        let checks = std::cell::Cell::new(0);
        let is_blank = |line| {
            checks.set(checks.get() + 1);
            line < total - 1
        };
        let visible = live_separator_lines(is_blank, 0..total, total)
            .filter(|&(_, hidden)| !hidden)
            .count();
        assert_eq!(visible, 10_000);
        assert!(checks.get() <= total + 1, "空行检查次数：{}", checks.get());

        let text = "\n".repeat(total - 1) + "末行";
        let tree = BlockTree::build(&text, &Markdown::parse(&text));
        assert_eq!(tree.items.len(), visible);
    }

    #[test]
    fn plain_splice_keeps_active_eof_blank_until_cursor_leaves() {
        let metrics = BlockMetrics::default();
        let text = "第一行\n末行";
        let mut tree = BlockTree::build_fast_plain(text, None, &metrics, &BTreeSet::new());
        let doc = crate::Document::new(&(text.to_owned() + "\n"));
        let eof_line = doc.line_count() - 1;
        tree.splice_plain_lines(1, 1, &doc, eof_line, 1, 1, &metrics, Some(eof_line));

        let active = tree.items.last().unwrap();
        assert_eq!(active.kind, TopBlockKind::Empty);
        assert_eq!(active.first_line, eof_line);
        assert_eq!(active.range, doc.len()..doc.len());
        assert_eq!(active.gap_before, 0.0);

        tree.splice_plain_lines(eof_line, eof_line, &doc, eof_line, 0, 0, &metrics, None);
        assert_eq!(tree.items.last().unwrap().first_line, 1);
    }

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

        // 40 行及以内表格保持单一 `TopBlockKind::Table`；超长表格按 32 数据行拆分为连续零缝 `TableChunk`。
        let small_table = format!(
            "| A | B |\n| --- | --- |\n{}",
            "| 1 | 2 |\n".repeat(38)
        );
        let ts = BlockTree::build(&small_table, &Markdown::parse(&small_table));
        assert_eq!(ts.items.len(), 1);
        assert_eq!(ts.items[0].kind, TopBlockKind::Table);

        let big_table = format!(
            "| A | B |\n| --- | --- |\n{}",
            "| 1 | 2 |\n".repeat(100)
        );
        let tb = BlockTree::build(&big_table, &Markdown::parse(&big_table));
        let table_chunks: Vec<_> = tb
            .items
            .iter()
            .filter(|n| matches!(n.kind, TopBlockKind::TableChunk { .. }))
            .collect();
        assert_eq!(table_chunks.len(), 4);
        assert_eq!(
            table_chunks[0].kind,
            TopBlockKind::TableChunk {
                first: true,
                last: false,
                row_start: 0,
                row_end: 33,
            }
        );
        assert_eq!(
            table_chunks[1].kind,
            TopBlockKind::TableChunk {
                first: false,
                last: false,
                row_start: 33,
                row_end: 65,
            }
        );
        assert_eq!(table_chunks[1].gap_before, 0.0);
        assert_eq!(table_chunks[0].range.end, table_chunks[1].range.start);
        assert_eq!(
            table_chunks[3].kind,
            TopBlockKind::TableChunk {
                first: false,
                last: true,
                row_start: 97,
                row_end: 101,
            }
        );
        assert_eq!(table_chunks[3].gap_before, 0.0);
        assert_eq!(table_chunks[3].range.end, big_table.len());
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
            tree.splice_plain_lines(10, 10, &doc, 11, 9, 1, &metrics, None);
        assert_eq!(old_splice.len(), 1);
        assert_eq!(new_count, 2);
        assert_eq!(tree.items.last().unwrap().range.end, doc.len());
        for w in tree.items.windows(2) {
            assert!(w[0].range.end <= w[1].range.start);
            assert!(w[0].last_line <= w[1].first_line);
        }
    }

    #[test]
    fn blank_lines_and_eof_newline_match_typora_double_newline_model() {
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

        // 文末两个换行符产生 1 个可见空段，三个换行符为 2 个，四个换行符为 3 个（线性 k - 1）
        let two_nl = BlockTree::build("第一段\n\n", &Markdown::parse("第一段\n\n"));
        assert_eq!(two_nl.items.len(), 2);
        assert_eq!(two_nl.items[1].kind, TopBlockKind::Empty);
        assert_eq!(two_nl.items[1].gap_before, PARAGRAPH_GAP);
        assert_eq!(
            count_empty(&BlockTree::build("第一段\n\n\n", &Markdown::parse("第一段\n\n\n"))),
            2
        );
        let four_nl = BlockTree::build("第一段\n\n\n\n", &Markdown::parse("第一段\n\n\n\n"));
        assert_eq!(count_empty(&four_nl), 3);
        assert_eq!(four_nl.items[1].gap_before, PARAGRAPH_GAP);
        assert_eq!(four_nl.items[2].gap_before, PARAGRAPH_GAP);
        assert_eq!(four_nl.items[3].gap_before, PARAGRAPH_GAP);

        // 段间线性 k - 1：k 个空行显示 k - 1 个可见空段
        assert_eq!(count_empty(&BlockTree::build("A\n\nB", &Markdown::parse("A\n\nB"))), 0);
        assert_eq!(
            count_empty(&BlockTree::build("A\n\n\nB", &Markdown::parse("A\n\n\nB"))),
            1
        );
        assert_eq!(
            count_empty(&BlockTree::build("A\n\n\n\nB", &Markdown::parse("A\n\n\n\nB"))),
            2
        );
        assert_eq!(
            count_empty(&BlockTree::build(
                "A\n\n\n\n\nB",
                &Markdown::parse("A\n\n\n\n\nB")
            )),
            3
        );
        assert_eq!(
            count_empty(&BlockTree::build(
                "A\n\n\n\n\n\nB",
                &Markdown::parse("A\n\n\n\n\n\nB")
            )),
            4
        );

        // 文档头部空段（线性 k - 1）
        assert_eq!(count_empty(&BlockTree::build("\nB", &Markdown::parse("\nB"))), 0);
        assert_eq!(count_empty(&BlockTree::build("\n\nB", &Markdown::parse("\n\nB"))), 1);
        assert_eq!(
            count_empty(&BlockTree::build("\n\n\nB", &Markdown::parse("\n\n\nB"))),
            2
        );
        assert_eq!(
            count_empty(&BlockTree::build("\n\n\n\nB", &Markdown::parse("\n\n\n\nB"))),
            3
        );

        // 全空 / 纯换行文档："" 与 "\n" 为 1 个空段，"\n\n" 为 2 个，"\n\n\n" 为 3 个
        assert_eq!(count_empty(&BlockTree::build("", &Markdown::parse(""))), 1);
        assert_eq!(count_empty(&BlockTree::build("\n", &Markdown::parse("\n"))), 1);
        assert_eq!(count_empty(&BlockTree::build("\n\n", &Markdown::parse("\n\n"))), 2);
        assert_eq!(
            count_empty(&BlockTree::build("\n\n\n", &Markdown::parse("\n\n\n"))),
            3
        );
        assert_eq!(
            count_empty(&BlockTree::build("\n\n\n\n", &Markdown::parse("\n\n\n\n"))),
            4
        );

        // 快速建树与 BlockTree::build 空段数量完全一致
        let metrics = BlockMetrics::default();
        for sample in [
            "",
            "\n",
            "\n\n",
            "\n\n\n\n",
            "\nB",
            "\n\nB",
            "\n\n\n\nB",
            "第一段\n",
            "第一段\n\n",
            "第一段\n\n\n",
            "第一段\n\n\n\n",
            "A\n\nB",
            "A\n\n\nB",
            "A\n\n\n\nB",
            "A\n\n\n\n\n\nB",
        ] {
            let full = BlockTree::build(sample, &Markdown::parse(sample));
            let fast = BlockTree::build_fast_plain(sample, None, &metrics, &BTreeSet::new());
            assert_eq!(
                count_empty(&full),
                count_empty(&fast),
                "build_fast_plain 与 build 空段数不一致: {sample:?}"
            );
            // 校验每一空行在 BlockTree 中的出现与 is_live_separator_blank_line 完全一致
            let doc = crate::Document::new(sample);
            let total = doc.line_count();
            for line in 0..total {
                if doc.is_blank_line(line) {
                    let hidden = is_live_separator_blank_line(|l| doc.is_blank_line(l), line, total);
                    let in_tree = full
                        .items
                        .iter()
                        .any(|b| b.kind == TopBlockKind::Empty && b.first_line == line);
                    assert_eq!(
                        !hidden, in_tree,
                        "sample={sample:?} line={line}: hidden={hidden} in_tree={in_tree}"
                    );
                }
            }
        }
    }

    #[test]
    fn mixed_unordered_lists_share_single_template_and_spacing() {
        fn shape(nodes: &[TopBlock]) -> Vec<(TopBlockKind, f32, usize)> {
            nodes
                .iter()
                .map(|n| (n.kind, n.gap_before, n.children.len()))
                .collect()
        }

        // 1. 顶层及多层嵌套的 `-` / `*` / `+` 混用与纯 `-` 生成完全同构的 BlockTree 与间距。
        let pure = "- a\n- b\n  - b1\n  - b2\n    - b2i\n    - b2ii\n- c";
        let mixed = "- a\n* b\n  + b1\n  - b2\n    * b2i\n    + b2ii\n+ c";
        let pure_tree = BlockTree::build(pure, &Markdown::parse(pure));
        let mixed_tree = BlockTree::build(mixed, &Markdown::parse(mixed));
        assert_eq!(mixed_tree.items.len(), 1);
        assert_eq!(shape(&mixed_tree.items), shape(&pure_tree.items));
        assert_eq!(
            shape(&mixed_tree.items[0].children),
            shape(&pure_tree.items[0].children)
        );
        assert_eq!(
            shape(&mixed_tree.items[0].children[1].children),
            shape(&pure_tree.items[0].children[1].children)
        );
        assert_eq!(
            shape(&mixed_tree.items[0].children[1].children[0].children),
            shape(&pure_tree.items[0].children[1].children[0].children)
        );
        assert_eq!(
            shape(&mixed_tree.items[0].children[1].children[0].children[1].children[0].children),
            shape(&pure_tree.items[0].children[1].children[0].children[1].children[0].children)
        );

        // 2. 仅隔 1 个隐藏分隔空行（无可见空段）的 `- a\n\n* b` 与 `- a\n\n- b` 一致，合并为单一列表。
        let single_blank = "- a\n\n* b";
        let sb_tree = BlockTree::build(single_blank, &Markdown::parse(single_blank));
        assert_eq!(sb_tree.items.len(), 1);
        assert_eq!(sb_tree.items[0].kind, TopBlockKind::List { ordered: false });
        assert_eq!(sb_tree.items[0].children.len(), 2);
        assert_eq!(sb_tree.items[0].children[0].gap_before, 0.0);
        assert_eq!(sb_tree.items[0].children[1].gap_before, LIST_ITEM_GAP);

        // 3. 中间存在可见空段（\n\n\n，k=2 线性模型显示 1 个可见空段）时拆分为两个独立列表。
        let visible_empty = "- a\n\n\n* b";
        let ve_tree = BlockTree::build(visible_empty, &Markdown::parse(visible_empty));
        assert_eq!(ve_tree.items.len(), 3);
        assert_eq!(ve_tree.items[0].kind, TopBlockKind::List { ordered: false });
        assert_eq!(ve_tree.items[1].kind, TopBlockKind::Empty);
        assert_eq!(ve_tree.items[2].kind, TopBlockKind::List { ordered: false });
        assert_eq!(ve_tree.items[1].gap_before, PARAGRAPH_GAP);
        assert_eq!(ve_tree.items[2].gap_before, PARAGRAPH_GAP);

        // 4. 列表项内紧邻异类子列表（无序 + 有序）保持 LIST_ITEM_GAP，不塌缩为 0px。
        let mixed_sub = "- parent\n  * sub1\n  1. sub2";
        let ms_tree = BlockTree::build(mixed_sub, &Markdown::parse(mixed_sub));
        let sub_lists = &ms_tree.items[0].children[0].children;
        assert_eq!(sub_lists.len(), 2);
        assert_eq!(sub_lists[0].gap_before, LIST_ITEM_GAP);
        assert_eq!(sub_lists[1].gap_before, LIST_ITEM_GAP);

        // 5. 引用内混用无序列表（0 空行与单引用分隔行）同样合并为单一列表。
        for q in ["> - a\n> * b\n> + c", "> - a\n>\n> * b"] {
            let qt = BlockTree::build(q, &Markdown::parse(q));
            assert_eq!(qt.items.len(), 1);
            assert_eq!(qt.items[0].children.len(), 1, "quote={q:?}: {qt:#?}");
            let list = &qt.items[0].children[0];
            assert_eq!(list.kind, TopBlockKind::List { ordered: false });
            assert_eq!(list.children[0].gap_before, 0.0);
            assert_eq!(list.children[1].gap_before, LIST_ITEM_GAP);
        }

        // 6. 含内嵌任务框、代码块与引用的混用无序列表合并为同一列表且项间距一致。
        let rich = "- [ ] t1\n  ```rust\n  let x = 1;\n  ```\n* t2\n  > quote\n+ t3";
        let rich_tree = BlockTree::build(rich, &Markdown::parse(rich));
        assert_eq!(rich_tree.items.len(), 1);
        assert_eq!(rich_tree.items[0].children.len(), 3);
        assert_eq!(rich_tree.items[0].children[0].gap_before, 0.0);
        assert_eq!(rich_tree.items[0].children[1].gap_before, LIST_ITEM_GAP);
        assert_eq!(rich_tree.items[0].children[2].gap_before, LIST_ITEM_GAP);
    }

    #[test]
    fn repeated_shift_enter_parity_gaps_and_list_continuation_never_splits() {
        let metrics = BlockMetrics::default();
        let details = BTreeSet::new();

        // 1. 列表文末 1/2/3/4 次 Shift+Enter：偶偏移紧贴 0px，奇偏移立刻呈 LIST_ITEM_GAP（与输入正文零跳变）。
        let s1 = "- a\n  ";
        let t1 = BlockTree::build_with_active_blank(s1, &Markdown::parse(s1), &metrics, &details, Some(1));
        assert_eq!(t1.items.len(), 2);
        assert_eq!(t1.items[1].kind, TopBlockKind::Empty);
        assert_eq!(t1.items[1].gap_before, 0.0);

        let s2 = "- a\n  \n  ";
        let t2 = BlockTree::build_with_active_blank(s2, &Markdown::parse(s2), &metrics, &details, Some(2));
        assert_eq!(t2.items.len(), 2);
        assert_eq!(t2.items[1].kind, TopBlockKind::Empty);
        assert_eq!(t2.items[1].gap_before, LIST_ITEM_GAP);

        // 对照输入内容后的第 2 段落段距，验证双 Shift+Enter 与输入首字后零跳变。
        let s2_typed = "- a\n  \n  x";
        let t2_typed = BlockTree::build(s2_typed, &Markdown::parse(s2_typed));
        let item_children = &t2_typed.items[0].children[0].children;
        assert_eq!(item_children.len(), 2);
        assert_eq!(item_children[1].gap_before, LIST_ITEM_GAP);

        let s3 = "- a\n  \n  \n  ";
        let t3 = BlockTree::build_with_active_blank(s3, &Markdown::parse(s3), &metrics, &details, Some(3));
        assert_eq!(t3.items.len(), 3);
        assert_eq!(t3.items[1].first_line, 2);
        assert_eq!(t3.items[1].gap_before, LIST_ITEM_GAP);
        assert_eq!(t3.items[2].first_line, 3);
        assert_eq!(t3.items[2].gap_before, LIST_ITEM_GAP);

        let s4 = "- a\n  \n  \n  \n  ";
        let t4 = BlockTree::build_with_active_blank(s4, &Markdown::parse(s4), &metrics, &details, Some(4));
        assert_eq!(t4.items.len(), 4);
        assert_eq!(t4.items[1].first_line, 2);
        assert_eq!(t4.items[1].gap_before, LIST_ITEM_GAP);
        assert_eq!(t4.items[2].first_line, 3);
        assert_eq!(t4.items[2].gap_before, LIST_ITEM_GAP);
        assert_eq!(t4.items[3].first_line, 4);
        assert_eq!(t4.items[3].gap_before, LIST_ITEM_GAP);

        // 2. 列表项间 3+ 次纯缩进空续行绝不把单一列表拆成两段顶层列表。
        let mid_list = "- a\n  \n  \n  \n- b";
        let t_mid = BlockTree::build_with_active_blank(
            mid_list,
            &Markdown::parse(mid_list),
            &metrics,
            &details,
            Some(3),
        );
        assert_eq!(t_mid.items.len(), 1);
        assert_eq!(t_mid.items[0].kind, TopBlockKind::List { ordered: false });
        assert_eq!(t_mid.items[0].children.len(), 2);

        // 3. 普通正文 1/2/3 次 Shift+Enter：第 1 次紧贴 0px，第 2+ 次单调呈 PARAGRAPH_GAP。
        let p1 = "hello\n";
        let tp1 = BlockTree::build_with_active_blank(p1, &Markdown::parse(p1), &metrics, &details, Some(1));
        assert_eq!(tp1.items.len(), 2);
        assert_eq!(tp1.items[1].gap_before, 0.0);

        let p2 = "hello\n\n";
        let tp2 = BlockTree::build_with_active_blank(p2, &Markdown::parse(p2), &metrics, &details, Some(2));
        assert_eq!(tp2.items.len(), 2);
        assert_eq!(tp2.items[1].gap_before, PARAGRAPH_GAP);

        let p3 = "hello\n\n\n";
        let tp3 = BlockTree::build_with_active_blank(p3, &Markdown::parse(p3), &metrics, &details, Some(3));
        assert_eq!(tp3.items.len(), 3);
        assert_eq!(tp3.items[1].gap_before, PARAGRAPH_GAP);
        assert_eq!(tp3.items[2].gap_before, PARAGRAPH_GAP);

        // 4. 引用块内 1 次与 2 次 Shift+Enter 奇偶段距一致。
        let q1 = "> hello\n> ";
        let tq1 = BlockTree::build_with_active_blank(q1, &Markdown::parse(q1), &metrics, &details, Some(1));
        assert_eq!(tq1.items[0].children.len(), 2);
        assert_eq!(tq1.items[0].children[1].kind, TopBlockKind::Empty);
        assert_eq!(tq1.items[0].children[1].gap_before, 0.0);

        let q2 = "> hello\n> \n> ";
        let tq2 = BlockTree::build_with_active_blank(q2, &Markdown::parse(q2), &metrics, &details, Some(2));
        assert_eq!(tq2.items[0].children.len(), 2);
        assert_eq!(tq2.items[0].children[1].kind, TopBlockKind::Empty);
        assert_eq!(tq2.items[0].children[1].gap_before, PARAGRAPH_GAP);
    }

    #[test]
    fn hidden_active_blank_absorbs_adjacent_paragraph_gap_without_bounce() {
        let metrics = BlockMetrics::default();
        let details = BTreeSet::new();

        // 1. `a\na\na\na\na\na` 逐个删空中间行：光标驻留在隐藏分隔空行时紧随段落段前距为 0（零下推跳动），
        // 移走光标后恢复标准 Typora 奇偶空段折叠。
        let s1 = "a\n\na\na\na\na";
        let t1_active =
            BlockTree::build_with_active_blank(s1, &Markdown::parse(s1), &metrics, &details, Some(1));
        assert_eq!(t1_active.items.len(), 3);
        assert_eq!(t1_active.items[1].kind, TopBlockKind::Empty);
        assert_eq!(t1_active.items[1].gap_before, 0.0);
        assert_eq!(t1_active.items[2].kind, TopBlockKind::Paragraph);
        assert_eq!(t1_active.items[2].gap_before, 0.0);

        let t1_idle = BlockTree::build_with_active_blank(s1, &Markdown::parse(s1), &metrics, &details, None);
        assert_eq!(t1_idle.items.len(), 2);
        assert_eq!(t1_idle.items[1].gap_before, PARAGRAPH_GAP);

        // 第 2 次删空（k=2）：L2 原地占位（gap_before=PARAGRAPH_GAP），L3 紧贴（gap_before=0），无双倍段距。
        let s2 = "a\n\n\na\na\na";
        let t2_active =
            BlockTree::build_with_active_blank(s2, &Markdown::parse(s2), &metrics, &details, Some(2));
        assert_eq!(t2_active.items.len(), 3);
        assert_eq!(t2_active.items[1].first_line, 2);
        assert_eq!(t2_active.items[1].gap_before, PARAGRAPH_GAP);
        assert_eq!(t2_active.items[2].first_line, 3);
        assert_eq!(t2_active.items[2].gap_before, 0.0);

        // 第 3 次删空（k=3）：L2、L3 均为可见空段，L4 紧贴活跃行 L3（gap_before=0）。
        let s3 = "a\n\n\n\na\na";
        let t3_active =
            BlockTree::build_with_active_blank(s3, &Markdown::parse(s3), &metrics, &details, Some(3));
        assert_eq!(t3_active.items.len(), 4);
        assert_eq!(t3_active.items[1].first_line, 2);
        assert_eq!(t3_active.items[1].gap_before, PARAGRAPH_GAP);
        assert_eq!(t3_active.items[2].first_line, 3);
        assert_eq!(t3_active.items[2].gap_before, PARAGRAPH_GAP);
        assert_eq!(t3_active.items[3].first_line, 4);
        assert_eq!(t3_active.items[3].gap_before, 0.0);

        // 第 4 次删空（k=4）：L2、L3、L4 均为可见空段（空段 1–3），L5 紧贴活跃行 L4（gap_before=0）。
        let s4 = "a\n\n\n\n\na";
        let t4_active =
            BlockTree::build_with_active_blank(s4, &Markdown::parse(s4), &metrics, &details, Some(4));
        assert_eq!(t4_active.items.len(), 5);
        assert_eq!(t4_active.items[1].first_line, 2);
        assert_eq!(t4_active.items[1].gap_before, PARAGRAPH_GAP);
        assert_eq!(t4_active.items[2].first_line, 3);
        assert_eq!(t4_active.items[2].gap_before, PARAGRAPH_GAP);
        assert_eq!(t4_active.items[3].first_line, 4);
        assert_eq!(t4_active.items[3].gap_before, PARAGRAPH_GAP);
        assert_eq!(t4_active.items[4].first_line, 5);
        assert_eq!(t4_active.items[4].gap_before, 0.0);

        // 2. 光标在双空行的前一行（后方有 L2 可见空段）时，L3 不受活跃行 L1 影响。
        let sep = "a\n\n\nb";
        let t_sep =
            BlockTree::build_with_active_blank(sep, &Markdown::parse(sep), &metrics, &details, Some(1));
        assert_eq!(t_sep.items.len(), 4);
        assert_eq!(t_sep.items[1].first_line, 1);
        assert_eq!(t_sep.items[1].gap_before, 0.0);
        assert_eq!(t_sep.items[2].first_line, 2);
        assert_eq!(t_sep.items[2].gap_before, PARAGRAPH_GAP);
        assert_eq!(t_sep.items[3].first_line, 3);
        assert_eq!(t_sep.items[3].gap_before, PARAGRAPH_GAP);

        // 3. 后方为标题等非段落块时，保留其原有块前距（输入文字后也不会与标题合并成一段）。
        let heading = "a\n\n# H";
        let t_heading = BlockTree::build_with_active_blank(
            heading,
            &Markdown::parse(heading),
            &metrics,
            &details,
            Some(1),
        );
        assert_eq!(t_heading.items.len(), 3);
        assert_eq!(t_heading.items[2].kind, TopBlockKind::Heading(1));
        assert_eq!(t_heading.items[2].gap_before, metrics.heading);

        // 4. 引用块与列表项内部删空中间软换行同样零下推跳动。
        let q = "> a\n> \n> a";
        let tq = BlockTree::build_with_active_blank(q, &Markdown::parse(q), &metrics, &details, Some(1));
        assert_eq!(tq.items[0].children.len(), 3);
        assert_eq!(tq.items[0].children[1].kind, TopBlockKind::Empty);
        assert_eq!(tq.items[0].children[1].gap_before, 0.0);
        assert_eq!(tq.items[0].children[2].kind, TopBlockKind::Paragraph);
        assert_eq!(tq.items[0].children[2].gap_before, 0.0);

        let li = "- a\n  \n  a";
        let tli =
            BlockTree::build_with_active_blank(li, &Markdown::parse(li), &metrics, &details, Some(1));
        let item_children = &tli.items[0].children[0].children;
        assert_eq!(item_children.len(), 3);
        assert_eq!(item_children[1].kind, TopBlockKind::Empty);
        assert_eq!(item_children[1].gap_before, 0.0);
        assert_eq!(item_children[2].kind, TopBlockKind::Paragraph);
        assert_eq!(item_children[2].gap_before, 0.0);

        // 5. 大文档纯文本增量路径 `splice_plain_lines` 切换活跃分隔空行时同步收放紧随行段前距。
        let doc = crate::Document::new("a\n\na\na");
        let mut plain = BlockTree::build_fast_plain("a\n\na\na", None, &metrics, &details);
        assert_eq!(plain.items[1].first_line, 2);
        assert_eq!(plain.items[1].gap_before, PARAGRAPH_GAP);

        plain.splice_plain_lines(1, 1, &doc, 1, 0, 0, &metrics, Some(1));
        assert_eq!(plain.items[1].kind, TopBlockKind::Empty);
        assert_eq!(plain.items[1].gap_before, 0.0);
        assert_eq!(plain.items[2].first_line, 2);
        assert_eq!(plain.items[2].gap_before, 0.0);

        plain.splice_plain_lines(1, 1, &doc, 1, 0, 0, &metrics, None);
        assert_eq!(plain.items[1].first_line, 2);
        assert_eq!(plain.items[1].gap_before, PARAGRAPH_GAP);
    }

    #[test]
    fn eight_line_sequential_middle_erasure_matrix_across_all_four_containers() {
        let metrics = BlockMetrics::default();
        let details = BTreeSet::new();
        let alert_opts = crate::MarkdownOptions {
            alert: true,
            ..crate::MarkdownOptions::default()
        };

        // 统一验证 k = 1..=6 个连续空行在活跃态与离开态的块结构、可见空段数与段距：
        // - 活跃态：紧随正文段落段前距恒为 0（零下推跳动）；k=3/5 时上方新生空段立即显现。
        // - 离开态：严格对齐 Typora 重解析态 floor((k - 1) / 2) 个可见空段（0, 0, 1, 1, 2, 2）。
        let verify_container = |name: &str,
                                make_src: &dyn Fn(usize) -> String,
                                base_line: usize,
                                expected_gap: f32,
                                extract_children: &dyn Fn(&BlockTree) -> Vec<(TopBlockKind, usize, f32)>| {
            for k in 1..=6 {
                let src = make_src(k);
                let md = Markdown::parse_with(&src, alert_opts);
                let deleted_line = base_line + k;
                let tail_line = base_line + k + 1;

                let active_tree = BlockTree::build_with_active_blank(
                    &src,
                    &md,
                    &metrics,
                    &details,
                    Some(deleted_line),
                );
                let active_children = extract_children(&active_tree);
                // 首尾均为 Paragraph，且末尾段落紧贴隐藏活跃空行时段前距为 0.0。
                assert_eq!(
                    active_children.first().map(|c| (c.0, c.1)),
                    Some((TopBlockKind::Paragraph, base_line)),
                    "{name} k={k} active 首段异常: {active_children:?}"
                );
                assert_eq!(
                    active_children.last().copied(),
                    Some((TopBlockKind::Paragraph, tail_line, 0.0)),
                    "{name} k={k} active 尾段应吸收段前距为 0: {active_children:?}"
                );
                let expected_active_empties = if k == 1 { 1 } else { k - 1 };
                let active_empties: Vec<_> = active_children
                    .iter()
                    .filter(|c| c.0 == TopBlockKind::Empty)
                    .copied()
                    .collect();
                assert_eq!(
                    active_empties.len(),
                    expected_active_empties,
                    "{name} k={k} active 空段数异常: {active_children:?}"
                );
                let expected_active_gap = if k == 1 { 0.0 } else { expected_gap };
                assert_eq!(
                    active_empties.last().unwrap().2,
                    expected_active_gap,
                    "{name} k={k} active 活跃空行段前距异常: {active_empties:?}"
                );

                // 光标离开后：严格按线性 k - 1 显示空段（k=1→0，k=2..6→1..5）。
                let idle_tree =
                    BlockTree::build_with_active_blank(&src, &md, &metrics, &details, None);
                let idle_children = extract_children(&idle_tree);
                let expected_idle_empties = k - 1;
                let idle_empties: Vec<_> = idle_children
                    .iter()
                    .filter(|c| c.0 == TopBlockKind::Empty)
                    .copied()
                    .collect();
                assert_eq!(
                    idle_empties.len(),
                    expected_idle_empties,
                    "{name} k={k} idle 可见空段数应为 k - 1: {idle_children:?}"
                );
                for empty in &idle_empties {
                    assert_eq!(
                        empty.2, expected_gap,
                        "{name} k={k} idle 每个可见空段均应保留标准段距: {idle_empties:?}"
                    );
                }
                assert_eq!(
                    idle_children.last().copied(),
                    Some((TopBlockKind::Paragraph, tail_line, expected_gap)),
                    "{name} k={k} idle 尾段应恢复标准容器段距: {idle_children:?}"
                );
            }
        };

        // 1. 无序列表
        verify_container(
            "unordered_list",
            &|k| {
                let mut lines = vec!["- a".to_owned()];
                lines.extend((0..k).map(|_| "  ".to_owned()));
                lines.extend((0..(7 - k)).map(|_| "  a".to_owned()));
                lines.join("\n")
            },
            0,
            LIST_ITEM_GAP,
            &|tree| {
                assert_eq!(tree.items.len(), 1);
                assert_eq!(tree.items[0].kind, TopBlockKind::List { ordered: false });
                assert_eq!(tree.items[0].children.len(), 1);
                tree.items[0].children[0]
                    .children
                    .iter()
                    .map(|c| (c.kind, c.first_line, c.gap_before))
                    .collect()
            },
        );

        // 2. 有序列表
        verify_container(
            "ordered_list",
            &|k| {
                let mut lines = vec!["1. a".to_owned()];
                lines.extend((0..k).map(|_| "   ".to_owned()));
                lines.extend((0..(7 - k)).map(|_| "   a".to_owned()));
                lines.join("\n")
            },
            0,
            LIST_ITEM_GAP,
            &|tree| {
                assert_eq!(tree.items.len(), 1);
                assert_eq!(tree.items[0].kind, TopBlockKind::List { ordered: true });
                assert_eq!(tree.items[0].children.len(), 1);
                tree.items[0].children[0]
                    .children
                    .iter()
                    .map(|c| (c.kind, c.first_line, c.gap_before))
                    .collect()
            },
        );

        // 3. GFM 任务列表
        verify_container(
            "task_list",
            &|k| {
                let mut lines = vec!["- [ ] a".to_owned()];
                lines.extend((0..k).map(|_| "  ".to_owned()));
                lines.extend((0..(7 - k)).map(|_| "  a".to_owned()));
                lines.join("\n")
            },
            0,
            LIST_ITEM_GAP,
            &|tree| {
                assert_eq!(tree.items.len(), 1);
                assert_eq!(tree.items[0].kind, TopBlockKind::List { ordered: false });
                assert_eq!(tree.items[0].children.len(), 1);
                tree.items[0].children[0]
                    .children
                    .iter()
                    .map(|c| (c.kind, c.first_line, c.gap_before))
                    .collect()
            },
        );

        // 4. 引用块
        verify_container(
            "blockquote",
            &|k| {
                let mut lines = vec!["> a".to_owned()];
                lines.extend((0..k).map(|_| "> ".to_owned()));
                lines.extend((0..(7 - k)).map(|_| "> a".to_owned()));
                lines.join("\n")
            },
            0,
            PARAGRAPH_GAP,
            &|tree| {
                assert_eq!(tree.items.len(), 1);
                assert_eq!(tree.items[0].kind, TopBlockKind::Quote);
                tree.items[0]
                    .children
                    .iter()
                    .map(|c| (c.kind, c.first_line, c.gap_before))
                    .collect()
            },
        );

        // 5. GitHub Alerts（警告框）
        verify_container(
            "github_alert",
            &|k| {
                let mut lines = vec!["> [!NOTE]".to_owned(), "> a".to_owned()];
                lines.extend((0..k).map(|_| "> ".to_owned()));
                lines.extend((0..(7 - k)).map(|_| "> a".to_owned()));
                lines.join("\n")
            },
            1,
            PARAGRAPH_GAP,
            &|tree| {
                assert_eq!(tree.items.len(), 1);
                assert_eq!(tree.items[0].kind, TopBlockKind::Alert(AlertKind::Note));
                tree.items[0]
                    .children
                    .iter()
                    .map(|c| (c.kind, c.first_line, c.gap_before))
                    .collect()
            },
        );
    }
}
