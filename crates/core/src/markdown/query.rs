//! Markdown 解析结果的只读查询与混合揭示规则。

use super::model::{
    AbbrSpan, AlertSpan, Block, CodeBlock, EmojiSpan, FootnoteDefSpan, FootnoteRefSpan, HtmlBlock,
    InlineSpan, ItemMark, Link, LinkDefSpan, Mark, Markdown, PendingFence, Picture, Replacement, RubySpan,
    Span, Styled, normalize_footnote_key,
};
use crate::list::parse_prefix;

/// 基于前缀最大终点索引统计包含 `offset` 的嵌套区间层数（无层数上限截断）。
fn nesting_with_ends(spans: &[Span], ends: &[usize], offset: usize) -> usize {
    let index = spans.partition_point(|span| span.start <= offset);
    let mut count = 0;
    for k in (0..index).rev() {
        if ends[k] <= offset {
            break;
        }
        if offset < spans[k].end {
            count += 1;
        }
    }
    count
}

fn owners_in_index(
    owners: &[Span],
    owner_ends: &[usize],
    offset: usize,
    inclusive_end: bool,
) -> Vec<Span> {
    let index = owners.partition_point(|span| span.start <= offset);
    let mut found = Vec::new();
    for k in (0..index).rev() {
        if inclusive_end {
            if owner_ends[k] < offset {
                break;
            }
        } else if owner_ends[k] <= offset {
            break;
        }
        let span = &owners[k];
        let contains = if inclusive_end {
            span.start <= offset && offset <= span.end
        } else {
            span.start <= offset && offset < span.end
        };
        if contains {
            found.push(span.clone());
        }
    }
    found.reverse();
    found
}

impl Markdown {
    /// 命中包含 `offset` 的围栏代码块。代码块不会嵌套，按起点二分即可。
    pub fn code_block_at(&self, offset: usize) -> Option<&CodeBlock> {
        let index = self
            .code_blocks
            .partition_point(|block| block.range.start <= offset);
        let block = self.code_blocks.get(index.checked_sub(1)?)?;
        (offset < block.range.end).then_some(block)
    }

    /// 查找 `line_start` 所在续行对应的 GFM 表格范围（首行返回 `None`，二分查找，O(log T)）。
    pub fn table_continuation_at(&self, line_start: usize) -> Option<&Span> {
        let index = self.tables.partition_point(|table| table.start < line_start);
        let table = index.checked_sub(1).and_then(|i| self.tables.get(i))?;
        (line_start > table.start && line_start < table.end).then_some(table)
    }

    /// 判断 `line_start` 是否落在某张 GFM 表格的首行之后（二分查找，O(log T)）。
    pub fn is_table_continuation_at(&self, line_start: usize) -> bool {
        self.table_continuation_at(line_start).is_some()
    }

    /// 查找与 `[line_start, line_end]` 相交的公式，供隐藏 `$$` 围栏行做 O(log M) 判定。
    pub fn math_overlapping(&self, line_start: usize, line_end: usize) -> Option<&super::model::MathSpan> {
        let index = self.math.partition_point(|formula| formula.range.end <= line_start);
        self.math
            .get(index)
            .filter(|formula| formula.range.start <= line_end)
    }

    /// 命中包含 `offset`（含行尾 `line.end`）的孤立/编辑期围栏行。
    pub fn pending_fence_at(&self, offset: usize) -> Option<&PendingFence> {
        let index = self
            .pending_fences
            .partition_point(|fence| fence.line.start <= offset);
        let fence = self.pending_fences.get(index.checked_sub(1)?)?;
        (offset <= fence.line.end).then_some(fence)
    }

    /// 引用块与列表项的嵌套层数，渲染层据此给出缩进。
    pub fn quote_depth(&self, offset: usize) -> usize {
        nesting_with_ends(&self.quotes, &self.quote_ends, offset)
    }

    pub fn item_depth(&self, offset: usize) -> usize {
        nesting_with_ends(&self.items, &self.item_ends, offset)
    }

    /// 跳过行首引用前缀（`> `）及列表缩进空白，返回用于探测列表层级与标记的字节偏移。
    pub fn list_probe_offset(&self, line_start: usize, line_text: &str) -> usize {
        let rel = match parse_prefix(line_text) {
            Some(pre) => pre.quote.len() + pre.indent.len(),
            None => line_text
                .bytes()
                .take_while(|b| matches!(b, b' ' | b'\t'))
                .count(),
        };
        let max_off = line_text.len().saturating_sub(1);
        line_start + rel.min(max_off)
    }

    /// 结合整行文本探测列表嵌套层数，兼容引用块内部的列表（`> - item` / `> > - item`）。
    pub fn item_depth_on_line(&self, line_start: usize, line_text: &str) -> usize {
        if self.items.is_empty() {
            return 0;
        }
        self.item_depth(self.list_probe_offset(line_start, line_text))
    }

    /// 结合整行文本探测列表项行首标记，兼容引用块内部的列表。
    pub fn item_mark_on_line(&self, line_start: usize, line_text: &str) -> Option<&ItemMark> {
        if self.item_marks.is_empty() {
            return None;
        }
        self.item_mark_at(self.list_probe_offset(line_start, line_text))
    }

    /// 按引用块起点查询对应的 GFM 警告框信息。
    pub fn alert_for_quote(&self, quote_start: usize) -> Option<&AlertSpan> {
        let index = self
            .alerts
            .partition_point(|a| a.quote.start < quote_start);
        self.alerts
            .get(index)
            .filter(|a| a.quote.start == quote_start)
    }

    /// 查询首行 `[!KIND]` 标记落在 `[line_start, line_end]` 内的 GFM 警告框。
    pub fn alert_on_line(&self, line_start: usize, line_end: usize) -> Option<&AlertSpan> {
        let index = self
            .alerts
            .partition_point(|a| a.tag.end <= line_start);
        self.alerts
            .get(index)
            .filter(|a| a.tag.start >= line_start && a.tag.end <= line_end)
    }

    /// 命中包含该源文行的块，由内向外返回（基于前缀最大行索引精确剪枝）。
    pub fn blocks_at_line(&self, line: usize) -> impl Iterator<Item = &Block> {
        let index = self
            .blocks
            .partition_point(|block| block.first_line <= line);
        self.blocks[..index]
            .iter()
            .zip(self.block_max_lines[..index].iter())
            .rev()
            .take_while(move |(_, max_line)| **max_line >= line)
            .filter_map(move |(block, _)| (block.last_line >= line).then_some(block))
    }

    /// 命中包含该偏移的最内层块。
    pub fn block_at(&self, offset: usize) -> Option<&Block> {
        let index = self
            .blocks
            .partition_point(|block| block.range.start <= offset);
        for k in (0..index).rev() {
            if self.block_ends[k] <= offset {
                break;
            }
            if offset < self.blocks[k].range.end {
                return Some(&self.blocks[k]);
            }
        }
        None
    }

    /// 起点正好是该偏移的显示替换。
    pub fn replacement_at(&self, offset: usize) -> Option<&Replacement> {
        let index = self
            .replacements
            .partition_point(|item| item.range.start < offset);
        self.replacements
            .get(index)
            .filter(|item| item.range.start == offset)
    }

    /// 查询光标或选区端点命中的替换。光标可同时命中相邻标记的公共边界。
    pub fn replacements_at(
        &self,
        offset: usize,
        inclusive_end: bool,
    ) -> impl Iterator<Item = &Replacement> {
        let first = self.replacements.partition_point(|item| {
            item.range.end < offset || (!inclusive_end && item.range.end == offset)
        });
        self.replacements[first..]
            .iter()
            .take_while(move |item| item.range.start <= offset)
    }

    /// 光标严格落在 Emoji `:code:` 内部时命中（不含左右边界，保证边界自动折叠）。
    pub fn emoji_at(&self, offset: usize) -> Option<&EmojiSpan> {
        let index = self.emojis.partition_point(|e| e.range.start < offset);
        let emoji = self.emojis.get(index.checked_sub(1)?)?;
        (emoji.range.start < offset && offset < emoji.range.end).then_some(emoji)
    }

    /// 命中包含 `offset` 的原始 HTML 块。
    pub fn html_block_at(&self, offset: usize) -> Option<&HtmlBlock> {
        let index = self
            .html_blocks
            .partition_point(|block| block.range.start <= offset);
        let block = self.html_blocks.get(index.checked_sub(1)?)?;
        (offset < block.range.end).then_some(block)
    }

    /// 命中包含 `offset` 的 `<abbr title="...">` 缩写标签。
    pub fn abbr_at(&self, offset: usize) -> Option<&AbbrSpan> {
        let index = self.abbrs.partition_point(|a| a.range.start <= offset);
        let abbr = self.abbrs.get(index.checked_sub(1)?)?;
        (offset < abbr.range.end).then_some(abbr)
    }

    /// 命中包含 `offset` 的 `<ruby>...</ruby>` 注音标签（含末尾边界以兼容光标展开）。
    pub fn ruby_at(&self, offset: usize) -> Option<&RubySpan> {
        let index = self.rubies.partition_point(|r| r.range.start <= offset);
        let ruby = self.rubies.get(index.checked_sub(1)?)?;
        (offset < ruby.range.end).then_some(ruby)
    }

    /// 命中包含 `offset` 的引用式链接定义。
    pub fn link_def_at(&self, offset: usize) -> Option<&LinkDefSpan> {
        let index = self.link_defs.partition_point(|d| d.range.start <= offset);
        let def = self.link_defs.get(index.checked_sub(1)?)?;
        (offset <= def.range.end).then_some(def)
    }

    /// 查询起点或区间落在 `[line_start, line_end]` 内的引用式链接定义。
    pub fn link_def_on_line(&self, line_start: usize, line_end: usize) -> Option<&LinkDefSpan> {
        let index = self.link_defs.partition_point(|d| d.range.end <= line_start);
        self.link_defs
            .get(index)
            .filter(|d| d.range.start <= line_end && d.range.end >= line_start)
    }

    /// 命中包含该偏移的列表项标记。
    pub fn item_mark_at(&self, offset: usize) -> Option<&ItemMark> {
        let index = self
            .item_marks
            .partition_point(|mark| mark.item.start <= offset);
        for k in (0..index).rev() {
            if self.item_mark_ends[k] <= offset {
                break;
            }
            if offset < self.item_marks[k].item.end {
                return Some(&self.item_marks[k]);
            }
        }
        None
    }

    /// 按可见标题生成页内锚点，保留相邻空格产生的多个连字符。
    pub fn heading_anchor(&self, fragment: &str) -> Option<usize> {
        let target = fragment.to_lowercase();
        self.headings
            .iter()
            .find(|heading| {
                let slug: String = heading
                    .title
                    .trim()
                    .to_lowercase()
                    .chars()
                    .filter_map(|ch| {
                        if ch.is_whitespace() {
                            Some('-')
                        } else if ch.is_alphanumeric() || matches!(ch, '-' | '_') {
                            Some(ch)
                        } else {
                            None
                        }
                    })
                    .collect();
                slug == target
            })
            .map(|heading| heading.range.start)
    }

    /// 命中包含该偏移的链接（利用 `link_ends` 前缀最大终点剪枝，未命中提前终止）。
    pub fn link_at(&self, offset: usize) -> Option<&Link> {
        let index = self
            .links
            .partition_point(|link| link.range.start <= offset);
        for k in (0..index).rev() {
            if self.link_ends.get(k).is_some_and(|&end| end <= offset) {
                break;
            }
            if offset < self.links[k].range.end {
                return Some(&self.links[k]);
            }
        }
        None
    }

    /// 命中包含该偏移的脚注引用 `[^label]`（半开区间 `[start, end)`，利用前缀最大终点剪枝）。
    pub fn footnote_ref_at(&self, offset: usize) -> Option<&FootnoteRefSpan> {
        let index = self
            .footnote_refs
            .partition_point(|r| r.range.start <= offset);
        for k in (0..index).rev() {
            if self
                .footnote_ref_ends
                .get(k)
                .is_some_and(|&end| end <= offset)
            {
                break;
            }
            let r = &self.footnote_refs[k];
            if r.range.start <= offset && offset < r.range.end {
                return Some(r);
            }
        }
        None
    }

    /// 按归一化标签键查找脚注定义（取首个匹配，对齐 Typora）。
    pub fn footnote_def_by_key(&self, key: &str) -> Option<&FootnoteDefSpan> {
        let norm = normalize_footnote_key(key);
        self.footnote_defs.iter().find(|def| def.key == norm)
    }

    /// 命中包含该偏移的脚注定义块（利用前缀最大终点剪枝）。
    pub fn footnote_def_at(&self, offset: usize) -> Option<&FootnoteDefSpan> {
        let index = self
            .footnote_defs
            .partition_point(|def| def.range.start <= offset);
        for k in (0..index).rev() {
            if self
                .footnote_def_ends
                .get(k)
                .is_some_and(|&end| end < offset)
            {
                break;
            }
            let def = &self.footnote_defs[k];
            if def.range.start <= offset && offset <= def.range.end {
                return Some(def);
            }
        }
        None
    }

    /// 利用前缀最大终点剪枝枚举所有包裹 `[start, end]` 的行内定界符（供工具栏 O(log N) 状态探测）。
    ///
    /// 当 `strict_bounds == true`（通常用于折叠光标 `start == end`）时，要求严格位于定界符内部
    /// `owner.start < start && end < owner.end`，避免停在 `|**bold**` 之前或 `**bold**|` 之后误亮灯。
    pub fn inline_spans_enclosing(
        &self,
        start: usize,
        end: usize,
        strict_end: bool,
    ) -> Vec<&super::model::InlineSpan> {
        let idx = self
            .inline_spans
            .partition_point(|s| s.owner.start <= start);
        let mut out = Vec::new();
        for k in (0..idx).rev() {
            if self.inline_span_ends.get(k).is_some_and(|&max_end| {
                if strict_end {
                    max_end <= end
                } else {
                    max_end < end
                }
            }) {
                break;
            }
            let span = &self.inline_spans[k];
            let ok = if strict_end {
                end < span.owner.end
            } else {
                end <= span.owner.end
            };
            if span.owner.start <= start && ok {
                out.push(span);
            }
        }
        out
    }

    /// 折叠光标严格内部判定：仅返回满足 `owner.start < at && at < owner.end` 的行内定界符。
    pub fn inline_spans_strictly_at(&self, at: usize) -> Vec<&super::model::InlineSpan> {
        let idx = self
            .inline_spans
            .partition_point(|s| s.owner.start < at);
        let mut out = Vec::new();
        for k in (0..idx).rev() {
            if self.inline_span_ends.get(k).is_some_and(|&max_end| max_end <= at) {
                break;
            }
            let span = &self.inline_spans[k];
            if span.owner.start < at && at < span.owner.end {
                out.push(span);
            }
        }
        out
    }

    /// 判断 `offset` 是否落在脚注定义块（含多段落续行与内嵌块）内部。
    pub fn in_footnote_def_block(&self, offset: usize) -> bool {
        let index = self
            .blocks
            .partition_point(|block| block.range.start <= offset);
        for k in (0..index).rev() {
            if self.block_ends[k] <= offset {
                break;
            }
            let block = &self.blocks[k];
            if block.kind == super::model::BlockKind::FootnoteDef && offset < block.range.end {
                return true;
            }
        }
        false
    }

    /// 判断脚注定义是否包含后续段落或内嵌块（与 `BlockTree` 中 `FootnoteDef.children` 非空一致）。
    pub fn footnote_def_has_continuation(&self, def_range: &Span) -> bool {
        let index = self
            .blocks
            .partition_point(|block| block.range.start <= def_range.start);
        let mut fn_block = None;
        for k in (0..index).rev() {
            if self.block_ends[k] <= def_range.start {
                break;
            }
            let block = &self.blocks[k];
            if block.kind == super::model::BlockKind::FootnoteDef
                && block.range.start <= def_range.start
                && def_range.start < block.range.end
            {
                fn_block = Some(block);
                break;
            }
        }
        let Some(fn_block) = fn_block else {
            return false;
        };
        let fn_start = fn_block.range.start;
        let fn_end = fn_block.range.end;
        let child_idx = self
            .blocks
            .partition_point(|block| block.range.start < fn_start);
        self.blocks[child_idx..]
            .iter()
            .take_while(|block| block.range.start < fn_end)
            .any(|block| {
                block.kind != super::model::BlockKind::FootnoteDef
                    && block.range.start >= fn_start
                    && block.range.end <= fn_end
            })
    }

    /// 枚举文档中所有与归一化标签键匹配的脚注引用（按出现顺序）。
    pub fn footnote_refs_for<'a>(
        &'a self,
        key: &'a str,
    ) -> impl Iterator<Item = &'a FootnoteRefSpan> {
        self.footnote_refs.iter().filter(move |r| r.key == key)
    }

    /// 该行是否为 Setext 标题的下划线行（渲染为零高度）。
    pub fn setext_underline(&self, line_start: usize) -> bool {
        self.setext_lines
            .binary_search_by_key(&line_start, |line| line.start)
            .is_ok()
    }

    pub fn has_setext_lines(&self) -> bool {
        !self.setext_lines.is_empty()
    }

    /// 该行是否为 front matter 的围栏行（渲染为零高度）。
    pub fn front_matter_fence(&self, line_start: usize) -> bool {
        self.front_matter_lines
            .iter()
            .any(|line| line.start == line_start)
    }

    /// 返回 front matter 的起止围栏行区间切片（不含行尾换行符）。
    pub fn front_matter_fence_lines(&self) -> &[Span] {
        &self.front_matter_lines
    }

    /// 两行围栏之间的原文区间，包含正文末尾换行。
    pub fn front_matter_body(&self) -> Option<Span> {
        let [open, close] = self.front_matter_lines.as_slice() else {
            return None;
        };
        Some(open.end + 1..close.start)
    }

    /// 光标所在元素及其全部祖先的 owner，由外向内。
    ///
    /// 揭示规则依赖它：光标停在 `# **粗**` 里时，`#` 与 `**` 必须同时可见；
    /// 跨行元素（粗体、链接）也能在中间行被揭示。
    pub fn owners_at(&self, offset: usize) -> Vec<Span> {
        owners_in_index(&self.owners, &self.owner_ends, offset, false)
    }

    fn inline_span_for(&self, owner: &Span) -> Option<&InlineSpan> {
        let index = self
            .inline_spans
            .partition_point(|span| span.owner.start < owner.start);
        self.inline_spans[index..]
            .iter()
            .take_while(|span| span.owner.start == owner.start)
            .find(|span| span.owner == *owner)
    }

    /// 返回包含或紧贴 `offset`（含末尾 `span.end`）的行内元素 owner（由外向内），
    /// 不包含任何块级标记与块级图片。
    ///
    /// 当光标落在外层行内元素的开/闭定界符区间（含起止边界）时，沿对应侧边界向内级联
    /// 展开所有紧贴内容边界的嵌套行内样式（如 `***粗斜体***`、`~~**<u>文字</u>**~~`、
    /// `[**链接**](url)`），保证聚焦该文字时展开其全部内联样式而非仅最外层。
    pub fn inline_owners_at(&self, offset: usize) -> Vec<Span> {
        self.inline_owners_with(offset, true)
    }

    /// 半开命中：仅当 `span.start <= offset < span.end` 时算作落在该行内元素内。
    ///
    /// 用于非空选区的首尾字符：`offset == span.end`（紧贴样式之后）不再展开该样式，
    /// 级联展开规则与 [`Markdown::inline_owners_at`] 一致。
    pub fn inline_owners_inside(&self, offset: usize) -> Vec<Span> {
        self.inline_owners_with(offset, false)
    }

    fn inline_owners_with(&self, offset: usize, inclusive_end: bool) -> Vec<Span> {
        let mut found = owners_in_index(
            &self.inline_owners,
            &self.inline_owner_ends,
            offset,
            inclusive_end,
        );
        if found.is_empty() || self.inline_spans.is_empty() {
            return found;
        }
        let mut queue: Vec<(Span, bool, bool)> = Vec::new();
        for owner in &found {
            if let Some(span) = self.inline_span_for(owner) {
                let left = offset <= span.content.start;
                let right = offset >= span.content.end;
                if left || right {
                    queue.push((owner.clone(), left, right));
                }
            }
        }
        let mut cursor = 0;
        while cursor < queue.len() {
            let (owner, left, right) = queue[cursor].clone();
            cursor += 1;
            let Some(outer) = self.inline_span_for(&owner) else {
                continue;
            };
            let content = outer.content.clone();
            if content.is_empty() {
                continue;
            }
            let start_idx = self
                .inline_owners
                .partition_point(|span| span.start < content.start);
            for child in &self.inline_owners[start_idx..] {
                if child.start >= content.end {
                    break;
                }
                if child == &owner || child.end > content.end {
                    continue;
                }
                let hit_left = left && child.start == content.start;
                let hit_right = right && child.end == content.end;
                if (hit_left || hit_right) && !found.contains(child) {
                    found.push(child.clone());
                    queue.push((child.clone(), hit_left, hit_right));
                }
            }
        }
        found.sort_unstable_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
        found
    }

    /// 判断语法标记 `mark` 是否属于实时模式下可隐藏的行内定界符（排除块级标记、空对与原子行内图片）。
    pub fn is_hidden_inline_mark(&self, mark: &Mark) -> bool {
        if mark.block || mark.token.is_empty() {
            return false;
        }
        if mark.token == mark.owner
            && self
                .pictures
                .binary_search_by_key(&mark.owner.start, |pic| pic.range.start)
                .is_ok_and(|idx| self.pictures[idx].range == mark.owner)
        {
            return false;
        }
        !self
            .empty_pairs
            .iter()
            .any(|r| r.start <= mark.token.start && mark.token.end <= r.end)
    }

    /// 非空选区的行内揭示集合（对齐 Typora 1.14.9 + 零不可见选区保护）：
    ///
    /// - 正常富文本非空选区默认返回空（保持行内定界符折叠，避免拖动、松手与 `Shift+方向键` 扩选闪烁）；
    /// - 仅当选区明确指向已隐藏的行内定界符本身时才保留对应祖先展开，防止选区在折叠后退化为 0 宽不可见：
    ///   1. 选区起止端点严格落在某个隐藏行内定界符内部（如选中 `[text](https://...)` 中的 URL 子串）；
    ///   2. 选区全部字节完全被隐藏行内定界符覆盖、不含任何可见正文字节（如单独选中 `**`、`***` 或整个 `](url)`）。
    ///
    /// 行内图片（`mark.token == mark.owner` 且属于 `self.pictures`）按原子元素由上层图片展开规则独立处理。
    pub fn inline_owners_for_selection(&self, sel: Span) -> Vec<Span> {
        if sel.is_empty() {
            return Vec::new();
        }
        let is_hidden_inline = |mark: &&Mark| self.is_hidden_inline_mark(mark);

        let mut found: Vec<Span> = Vec::new();
        let mut push_owners = |offset: usize| {
            for owner in self.inline_owners_inside(offset) {
                if !found.contains(&owner) {
                    found.push(owner);
                }
            }
        };

        // 1. 检查选区起点/终点是否严格落在某个隐藏行内定界符内部。
        if self
            .markers_in(sel.start..sel.start.saturating_add(1))
            .filter(is_hidden_inline)
            .any(|mark| mark.token.start < sel.start && sel.start < mark.token.end)
        {
            push_owners(sel.start);
        }
        let last_byte = sel.end - 1;
        if self
            .markers_in(last_byte..sel.end.saturating_add(1))
            .filter(is_hidden_inline)
            .any(|mark| mark.token.start < sel.end && sel.end < mark.token.end)
        {
            push_owners(last_byte);
        }

        // 2. 检查选区是否完全由隐藏行内定界符构成（折叠态可见宽度为 0）。
        let mut covered_until = sel.start;
        let mut covering_offsets: Vec<usize> = Vec::new();
        for mark in self.markers_in(sel.clone()).filter(is_hidden_inline) {
            if mark.token.end <= sel.start {
                continue;
            }
            if mark.token.start > covered_until {
                break;
            }
            if mark.token.end > covered_until {
                covered_until = mark.token.end;
            }
            let sample = mark.token.start.max(sel.start);
            if !covering_offsets.contains(&sample) {
                covering_offsets.push(sample);
            }
        }
        if covered_until >= sel.end {
            for offset in covering_offsets {
                push_owners(offset);
            }
        }

        found.sort_unstable_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
        found
    }

    /// 查找高亮专用的按需展开查询：
    /// 仅当 `range` 与任一可隐藏行内定界符存在非空字节交集时，返回对应语法 owner。
    /// 与 [`Markdown::inline_owners_for_selection`] 不同，跨越「可见正文 + 隐藏定界符」边界的命中也会展开。
    pub fn inline_owners_overlapping_hidden(&self, range: Span) -> Vec<Span> {
        if range.is_empty() {
            return Vec::new();
        }
        let mut found = Vec::new();
        for mark in self
            .markers_in(range.clone())
            .filter(|mark| self.is_hidden_inline_mark(mark))
        {
            if mark.token.start < range.end
                && range.start < mark.token.end
                && !found.contains(&mark.owner)
            {
                found.push(mark.owner.clone());
            }
        }
        found.sort_unstable_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
        found
    }

    /// 该行是否仅包含一张独占一行的块级图片（隐藏标记后无其他正文）。
    pub fn is_block_picture_line(&self, line_start: usize, line_end: usize) -> bool {
        let index = self
            .pictures
            .partition_point(|item| item.range.end <= line_start);
        self.pictures.get(index).is_some_and(|item| {
            item.block && item.range.start >= line_start && item.range.end <= line_end
        })
    }

    /// 遍历与指定半开区间相交的图片。
    pub fn pictures_in(&self, span: Span) -> impl Iterator<Item = &Picture> {
        let index = self.pictures.partition_point(|picture| picture.range.end <= span.start);
        self.pictures[index..]
            .iter()
            .take_while(move |picture| !span.is_empty() && picture.range.start < span.end)
    }

    /// 遍历完整包裹该区间的链接（利用 `link_ends` 前缀最大终点剪枝）。
    pub fn links_enclosing<'a>(&'a self, span: &'a Span) -> impl Iterator<Item = &'a Link> + 'a {
        let end = self.links.partition_point(|link| link.range.start <= span.start);
        (0..end)
            .rev()
            .take_while(move |&k| {
                self.link_ends
                    .get(k)
                    .is_none_or(|&max_end| max_end >= span.end)
            })
            .filter_map(move |k| {
                let link = &self.links[k];
                (span.end <= link.range.end).then_some(link)
            })
    }

    /// 实时模式下若该行存在由渲染层缩进替代的列表行首缩进空白，返回其绝对字节区间。
    pub fn list_indent_hide_range(&self, line_start: usize, line_text: &str) -> Option<Span> {
        if self.code_block_at(line_start).is_some() || self.html_block_at(line_start).is_some() {
            return None;
        }
        if self.item_depth_on_line(line_start, line_text) == 0 {
            return None;
        }
        let (ws_start, ws_end) = match parse_prefix(line_text) {
            Some(pre) => {
                let start = line_start + pre.quote.len();
                (start, start + pre.indent.len())
            }
            None => {
                let len = line_text
                    .bytes()
                    .take_while(|b| matches!(b, b' ' | b'\t'))
                    .count();
                (line_start, line_start + len)
            }
        };
        (ws_end > ws_start).then_some(ws_start..ws_end)
    }

    /// 返回嵌套围栏代码块正文某行剥离隐藏容器前缀后的可见正文起始偏移（顶层代码块返回 `line_start`）。
    pub fn code_line_content_start(
        &self,
        block: &CodeBlock,
        line_start: usize,
        line_end: usize,
    ) -> usize {
        let mut pos = line_start;
        if block.fenced {
            for mark in self.markers_in(line_start..line_end) {
                if mark.block && mark.owner == block.range && mark.token.start == line_start {
                    pos = pos.max(mark.token.end.min(line_end));
                }
            }
        }
        pos
    }

    /// 仅忽略已隐藏的容器前缀，保留用户输入的空格和大于号。
    pub fn is_single_empty_code_body(&self, block: &CodeBlock, body: &str) -> bool {
        let line = body
            .strip_suffix("\r\n")
            .or_else(|| body.strip_suffix('\n'))
            .unwrap_or(body);
        if !block.fenced || line.contains(['\r', '\n']) {
            return false;
        }
        let start = block.content.start;
        let end = start + line.len();
        line.is_empty() || self.code_line_content_start(block, start, end) == end
    }

    /// 实时模式下隐藏块级前缀（`> `、列表缩进、`- ` / `1. `、`- [ ] `、`# `）后的正文起始字节偏移。
    pub fn live_content_start(&self, line_start: usize, line_text: &str) -> usize {
        let line_end = line_start + line_text.len();
        let mut pos = line_start;
        if self.quote_depth(line_start) > 0 {
            let quote_len = parse_prefix(line_text).map_or(0, |p| p.quote.len());
            pos = pos.max(line_start + quote_len);
        }
        if let Some(hide) = self.list_indent_hide_range(line_start, line_text) {
            pos = pos.max(hide.end.min(line_end));
        }
        if let Some(mark) = self
            .item_mark_on_line(line_start, line_text)
            .filter(|mark| mark.marker.start >= line_start && mark.marker.start < line_end)
        {
            pos = pos.max(mark.content.min(line_end));
        }
        let task_idx = self
            .tasks
            .partition_point(|task| task.range.end <= line_start);
        if let Some(task) = self
            .tasks
            .get(task_idx)
            .filter(|task| task.range.start >= line_start && task.range.end <= line_end)
        {
            let rel_end = task.range.end - line_start;
            let trailing = line_text[rel_end..]
                .chars()
                .next()
                .is_some_and(|ch| ch == ' ' || ch == '\t');
            pos = pos.max((task.range.end + usize::from(trailing)).min(line_end));
        }
        if let Some((_, prefix_end)) = self.heading_prefix_at(line_start, pos, line_text) {
            pos = pos.max(prefix_end);
        }
        pos
    }

    /// 若该行存在 ATX 标题前缀（`# `），返回 `(前缀起点, 正文起点)` 的绝对字节范围。
    pub fn heading_prefix_range(&self, line_start: usize, line_text: &str) -> Option<Span> {
        // 使用解析出的前缀位置，同时支持缩进、引用和列表项中的标题。
        let end = line_start + line_text.len();
        let index = self.headings.partition_point(|h| h.range.end <= line_start);
        let heading = self.headings.get(index)?;
        if heading.underline.is_some() || heading.range.start >= end {
            return None;
        }
        self.markers_in(line_start..end)
            .find(|mark| {
                mark.block
                    && mark.token.start >= line_start
                    && mark.owner == heading.range
                    && line_text.as_bytes().get(mark.token.start - line_start) == Some(&b'#')
            })
            .map(|mark| mark.token.clone())
    }

    fn heading_prefix_at(
        &self,
        line_start: usize,
        search_from: usize,
        line_text: &str,
    ) -> Option<(usize, usize)> {
        let line_end = line_start + line_text.len();
        let idx = self
            .headings
            .partition_point(|heading| heading.range.end <= search_from);
        let heading = self.headings.get(idx).filter(|heading| {
            heading.range.start <= search_from
                && search_from < heading.range.end
                && heading.underline.is_none()
        })?;
        let rel = search_from.saturating_sub(line_start);
        let slice = line_text.get(rel..)?;
        let trimmed = slice.trim_start_matches(' ');
        let lead_spaces = slice.len() - trimmed.len();
        let hashes = trimmed.bytes().take_while(|b| *b == b'#').count();
        if hashes != heading.level as usize || hashes == 0 {
            return None;
        }
        let ws = trimmed[hashes..]
            .bytes()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .count();
        if ws == 0 && hashes < trimmed.len() {
            return None;
        }
        let prefix_start = search_from + lead_spaces;
        let prefix_end = (prefix_start + hashes + ws).min(line_end);
        Some((prefix_start, prefix_end))
    }

    /// 空选区取 `head`，非空选区取两端的并集。
    pub fn revealed_at(&self, anchor: usize, head: usize) -> Vec<Span> {
        let mut found = self.owners_at(head);
        if anchor != head {
            for span in self.owners_at(anchor) {
                if !found.contains(&span) {
                    found.push(span);
                }
            }
        }
        found
    }

    pub fn markers_in(&self, range: Span) -> impl Iterator<Item = &Mark> {
        let Span { start, end } = range;
        self.markers[self.marker_ends.partition_point(|e| *e <= start)..]
            .iter()
            .take_while(move |mark| start < end && mark.token.start < end)
            .filter(move |mark| mark.token.end > start)
    }

    pub fn styles_in(&self, range: Span) -> impl Iterator<Item = &Styled> {
        let Span { start, end } = range;
        self.styles[self.style_ends.partition_point(|e| *e <= start)..]
            .iter()
            .take_while(move |item| start < end && item.range.start < end)
            .filter(move |item| item.range.end > start)
    }
}
