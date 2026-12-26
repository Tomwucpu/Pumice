//! 组合态平移、即时局部修补、分块合并与任务状态同步。

use super::model::{
    AbbrSpan, AlertSpan, Block, CodeBlock, EmojiSpan, FootnoteDefSpan, FootnoteRefSpan, Heading,
    HtmlBlock, ItemMark, Link, LinkDefSpan, Mark, Markdown, MarkdownOptions, PendingFence, Picture,
    Replacement, RubySpan, Span, Style, Styled, Task,
};
use super::parse::prefix_ends;

/// 组合态平移：完全在编辑区之前的不动，之后整体位移，重叠的按增量拉伸终点。
fn stretch_span(span: &mut Span, start: usize, end: usize, delta: isize) {
    if span.end <= start {
        return;
    }
    if span.start >= end {
        shift_span(span, delta);
        return;
    }
    // 落在被替换文本内的右端点映射到预编辑文本末尾，避免切开汉字。
    let next_end = (span.end.max(end) as isize + delta) as usize;
    span.end = next_end;
    if span.start > start {
        span.start = start;
    }
}

fn stretch_slice(spans: &mut [Span], start: usize, end: usize, delta: isize) {
    for span in spans {
        stretch_span(span, start, end, delta);
    }
}

fn shift_bound(offset: usize, edit: &Span, delta: isize) -> usize {
    if offset <= edit.start {
        offset
    } else if offset >= edit.end {
        (offset as isize + delta) as usize
    } else {
        edit.start
    }
}

fn shift_span(span: &mut Span, delta: isize) {
    span.start = (span.start as isize + delta) as usize;
    span.end = (span.end as isize + delta) as usize;
}

fn patch_span(span: &mut Span, edit: &Span, delta: isize, stretch_interior: bool) -> bool {
    if span.end <= edit.start {
        true
    } else if span.start >= edit.end {
        shift_span(span, delta);
        true
    } else if stretch_interior && edit.start > span.start && edit.end <= span.end {
        let next_end = span.end as isize + delta;
        if next_end > span.start as isize {
            span.end = next_end as usize;
            true
        } else {
            false
        }
    } else {
        false
    }
}

fn patch_code_block(block: &mut CodeBlock, edit: &Span, delta: isize) -> bool {
    if block.range.end <= edit.start {
        return true;
    }
    if block.range.start >= edit.end {
        shift_span(&mut block.range, delta);
        shift_span(&mut block.open_line, delta);
        shift_span(&mut block.info_span, delta);
        shift_span(&mut block.content, delta);
        if let Some(close) = &mut block.close_line {
            shift_span(close, delta);
        }
        return true;
    }
    if !block.fenced {
        let ok = patch_span(&mut block.range, edit, delta, true);
        if ok {
            block.open_line = block.range.start..block.range.start;
            block.info_span = block.range.start..block.range.start;
            block.content = block.range.clone();
        }
        return ok;
    }
    if edit.start >= block.content.start && edit.end <= block.content.end {
        let next_content_end = block.content.end as isize + delta;
        let next_range_end = block.range.end as isize + delta;
        if next_content_end < block.content.start as isize
            || next_range_end <= block.range.start as isize
        {
            return false;
        }
        block.content.end = next_content_end as usize;
        block.range.end = next_range_end as usize;
        if let Some(close) = &mut block.close_line {
            shift_span(close, delta);
        }
        return true;
    }
    if edit.start >= block.info_span.start && edit.end <= block.info_span.end {
        let next_info_end = block.info_span.end as isize + delta;
        if next_info_end < block.info_span.start as isize {
            return false;
        }
        block.info_span.end = next_info_end as usize;
        block.open_line.end =
            (block.open_line.end as isize + delta).max(block.open_line.start as isize) as usize;
        shift_span(&mut block.content, delta);
        if let Some(close) = &mut block.close_line {
            shift_span(close, delta);
        }
        block.range.end =
            (block.range.end as isize + delta).max(block.range.start as isize) as usize;
        return true;
    }
    false
}

impl Markdown {
    /// 输入法组合期间的平移：起点之后整体平移，跨起点的区间按编辑量拉伸。
    ///
    /// 与 `patch` 不同，这里不丢弃任何区间——组合期间必须保持整篇排版不变，
    /// 只是把被预编辑替换的源文范围换成 overlay 里的文本长度。
    pub fn shift_for_composition(&mut self, start: usize, removed: usize, inserted: usize) {
        let end = start + removed;
        let delta = inserted as isize - removed as isize;
        if delta == 0 && removed == 0 {
            return;
        }
        for formula in &mut self.math {
            for span in [&mut formula.range, &mut formula.open, &mut formula.close, &mut formula.content] {
                stretch_span(span, start, end, delta);
            }
        }
        for entry in &mut self.math_index.blocks {
            let mut span = entry.start..entry.end;
            stretch_span(&mut span, start, end, delta);
            entry.start = span.start;
            entry.end = span.end;
            stretch_span(&mut entry.content, start, end, delta);
        }
        for label in &mut self.math_index.labels {
            if label.block_start >= end {
                label.block_start = (label.block_start as isize + delta) as usize;
            } else if label.block_start > start {
                label.block_start = start;
            }
        }
        for def in &mut self.math_index.macro_defs {
            if def.block_start >= end {
                def.block_start = (def.block_start as isize + delta) as usize;
            } else if def.block_start > start {
                def.block_start = start;
            }
            stretch_span(&mut def.range, start, end, delta);
        }
        for s in &mut self.inline_spans {
            for r in [&mut s.owner, &mut s.open, &mut s.close, &mut s.content] {
                stretch_span(r, start, end, delta);
            }
        }
        for mark in &mut self.markers {
            stretch_span(&mut mark.token, start, end, delta);
            stretch_span(&mut mark.owner, start, end, delta);
        }
        for heading in &mut self.headings {
            stretch_span(&mut heading.range, start, end, delta);
            if let Some(underline) = &mut heading.underline {
                stretch_span(underline, start, end, delta);
            }
        }
        for block in &mut self.code_blocks {
            for r in [
                &mut block.range,
                &mut block.open_line,
                &mut block.info_span,
                &mut block.content,
            ] {
                stretch_span(r, start, end, delta);
            }
            if let Some(close) = &mut block.close_line {
                stretch_span(close, start, end, delta);
            }
        }
        for fence in &mut self.pending_fences {
            stretch_span(&mut fence.line, start, end, delta);
            stretch_span(&mut fence.fence, start, end, delta);
            stretch_span(&mut fence.info, start, end, delta);
        }
        for mark in &mut self.item_marks {
            stretch_span(&mut mark.item, start, end, delta);
            stretch_span(&mut mark.marker, start, end, delta);
            if mark.content >= end {
                mark.content = (mark.content as isize + delta) as usize;
            }
        }
        for item in &mut self.styles {
            stretch_span(&mut item.range, start, end, delta);
        }
        for picture in &mut self.pictures {
            stretch_span(&mut picture.range, start, end, delta);
        }
        for link in &mut self.links {
            stretch_span(&mut link.range, start, end, delta);
            if let Some(destination) = &mut link.destination {
                stretch_span(destination, start, end, delta);
            }
        }
        for def in &mut self.footnote_defs {
            for r in [
                &mut def.range,
                &mut def.open,
                &mut def.label,
                &mut def.close,
                &mut def.content,
            ] {
                stretch_span(r, start, end, delta);
            }
        }
        for fref in &mut self.footnote_refs {
            for r in [
                &mut fref.range,
                &mut fref.open,
                &mut fref.label,
                &mut fref.close,
            ] {
                stretch_span(r, start, end, delta);
            }
        }
        for def in &mut self.link_defs {
            stretch_span(&mut def.range, start, end, delta);
            stretch_span(&mut def.open, start, end, delta);
            stretch_span(&mut def.label, start, end, delta);
            stretch_span(&mut def.close, start, end, delta);
            stretch_span(&mut def.dest, start, end, delta);
            if let Some(title) = &mut def.title {
                stretch_span(title, start, end, delta);
            }
        }
        for abbr in &mut self.abbrs {
            stretch_span(&mut abbr.range, start, end, delta);
        }
        for ruby in &mut self.rubies {
            stretch_span(&mut ruby.range, start, end, delta);
        }
        for task in &mut self.tasks {
            stretch_span(&mut task.range, start, end, delta);
        }
        for item in &mut self.replacements {
            stretch_span(&mut item.range, start, end, delta);
        }
        for emoji in &mut self.emojis {
            stretch_span(&mut emoji.range, start, end, delta);
        }
        for block in &mut self.html_blocks {
            stretch_span(&mut block.range, start, end, delta);
        }
        for block in &mut self.blocks {
            stretch_span(&mut block.range, start, end, delta);
        }
        for alert in &mut self.alerts {
            stretch_span(&mut alert.quote, start, end, delta);
            stretch_span(&mut alert.tag, start, end, delta);
        }
        for spans in [
            &mut self.empty_pairs,
            &mut self.quotes,
            &mut self.items,
            &mut self.tables,
            &mut self.front_matter_lines,
            &mut self.setext_lines,
        ] {
            stretch_slice(spans, start, end, delta);
        }
        if let Some(front) = &mut self.front_matter {
            stretch_span(front, start, end, delta);
        }
        self.rebuild_indices();
    }

    /// 在后台重新解析完成前，同步平移和局部修补字节区间，避免编辑时全屏闪烁回源码。
    pub fn patch(
        &mut self,
        edit: Span,
        inserted_len: usize,
        same_line: bool,
        line_delta: isize,
        updated_table: Option<Span>,
    ) {
        let delta = inserted_len as isize - (edit.end - edit.start) as isize;
        self.math.retain_mut(|formula| {
            patch_span(&mut formula.open, &edit, delta, false)
                && patch_span(&mut formula.close, &edit, delta, false)
                && patch_span(&mut formula.range, &edit, delta, true)
                && patch_span(&mut formula.content, &edit, delta, true)
        });
        self.math_index.blocks.retain_mut(|entry| {
            let mut span = entry.start..entry.end;
            let keep = patch_span(&mut span, &edit, delta, true)
                && patch_span(&mut entry.content, &edit, delta, true);
            if keep {
                entry.start = span.start;
                entry.end = span.end;
            }
            keep
        });
        for label in &mut self.math_index.labels {
            label.block_start = shift_bound(label.block_start, &edit, delta);
        }
        self.math_index.macro_defs.retain_mut(|def| {
            def.block_start = shift_bound(def.block_start, &edit, delta);
            patch_span(&mut def.range, &edit, delta, false)
        });
        self.inline_spans.retain_mut(|s| {
            let keep = patch_span(&mut s.open, &edit, delta, false)
                && patch_span(&mut s.close, &edit, delta, false)
                && patch_span(&mut s.owner, &edit, delta, true)
                && s.open.end <= s.close.start;
            if keep {
                s.content = s.open.end..s.close.start;
            }
            keep
        });
        self.empty_pairs
            .retain_mut(|s| patch_span(s, &edit, delta, false));

        // 编辑落在定界符上（删掉一部分，或在定界符内部插入）时主动失效该元素：
        // 宁可短暂显示源码，也不要错误地继续加粗/保持链接。
        // 边界插入（`**|`）不算，用户仍可继续往元素里追加内容。
        let touched: Vec<Span> = self
            .markers
            .iter()
            .filter(|mark| {
                let token = &mark.token;
                (edit.start < token.end && token.start < edit.end)
                    || (edit.start == edit.end
                        && token.start < edit.start
                        && edit.start < token.end)
            })
            .map(|mark| mark.owner.clone())
            .collect();

        self.markers.retain_mut(|mark| {
            if mark.token.end <= edit.start {
                patch_span(&mut mark.owner, &edit, delta, same_line)
            } else if mark.token.start >= edit.end {
                shift_span(&mut mark.token, delta);
                mark.owner.start = shift_bound(mark.owner.start, &edit, delta);
                mark.owner.end =
                    (mark.owner.end as isize + delta).max(mark.owner.start as isize) as usize;
                true
            } else {
                false
            }
        });

        self.styles.retain_mut(|item| {
            let stretch =
                same_line && !matches!(item.style, Style::Bullet | Style::Task(_) | Style::Rule);
            !touched.contains(&item.range) && patch_span(&mut item.range, &edit, delta, stretch)
        });

        self.headings.retain_mut(|h| {
            !touched.contains(&h.range) && patch_span(&mut h.range, &edit, delta, same_line)
        });
        self.pictures
            .retain_mut(|p| patch_span(&mut p.range, &edit, delta, false));
        self.links.retain_mut(|link| {
            if let Some(mut destination) = link.destination.take()
                && !touched.contains(&link.range)
                && patch_span(&mut destination, &edit, delta, false)
            {
                link.destination = Some(destination);
            }
            patch_span(&mut link.range, &edit, delta, same_line)
        });
        self.footnote_defs.retain_mut(|def| {
            if def.range.end <= edit.start {
                true
            } else if def.range.start >= edit.end {
                for r in [
                    &mut def.range,
                    &mut def.open,
                    &mut def.label,
                    &mut def.close,
                    &mut def.content,
                ] {
                    shift_span(r, delta);
                }
                true
            } else if same_line && edit.start >= def.content.start && edit.end <= def.range.end {
                let next_content_end = (def.content.end as isize + delta)
                    .max(def.content.start as isize) as usize;
                let next_range_end =
                    (def.range.end as isize + delta).max(def.range.start as isize) as usize;
                def.content.end = next_content_end;
                def.range.end = next_range_end;
                true
            } else {
                false
            }
        });
        self.footnote_refs.retain_mut(|fref| {
            if fref.range.end <= edit.start {
                true
            } else if fref.range.start >= edit.end {
                for r in [
                    &mut fref.range,
                    &mut fref.open,
                    &mut fref.label,
                    &mut fref.close,
                ] {
                    shift_span(r, delta);
                }
                true
            } else if same_line && edit.start >= fref.label.start && edit.end <= fref.label.end {
                let next_label_end = (fref.label.end as isize + delta)
                    .max(fref.label.start as isize) as usize;
                if next_label_end <= fref.label.start {
                    return false;
                }
                fref.label.end = next_label_end;
                shift_span(&mut fref.close, delta);
                fref.range.end =
                    (fref.range.end as isize + delta).max(fref.range.start as isize) as usize;
                true
            } else {
                false
            }
        });
        self.link_defs.retain_mut(|def| {
            let keep = patch_span(&mut def.range, &edit, delta, same_line)
                && patch_span(&mut def.open, &edit, delta, false)
                && patch_span(&mut def.label, &edit, delta, false)
                && patch_span(&mut def.close, &edit, delta, false)
                && patch_span(&mut def.dest, &edit, delta, same_line);
            if keep
                && let Some(title) = &mut def.title
                && !patch_span(title, &edit, delta, same_line)
            {
                return false;
            }
            keep
        });
        self.abbrs
            .retain_mut(|abbr| patch_span(&mut abbr.range, &edit, delta, same_line));
        self.rubies
            .retain_mut(|ruby| patch_span(&mut ruby.range, &edit, delta, false));
        self.item_marks.retain_mut(|mark| {
            // 标记本身被编辑过就整条失效，等后台重解析重新给出槽位。
            let marker = patch_span(&mut mark.marker, &edit, delta, false);
            let item = patch_span(&mut mark.item, &edit, delta, true);
            mark.content = shift_bound(mark.content, &edit, delta);
            marker && item
        });
        self.replacements
            .retain_mut(|item| patch_span(&mut item.range, &edit, delta, false));
        self.emojis
            .retain_mut(|emoji| patch_span(&mut emoji.range, &edit, delta, false));
        self.html_blocks
            .retain_mut(|block| patch_span(&mut block.range, &edit, delta, true));
        self.tasks
            .retain_mut(|t| patch_span(&mut t.range, &edit, delta, false));
        self.code_blocks
            .retain_mut(|b| patch_code_block(b, &edit, delta));
        self.pending_fences.retain_mut(|f| {
            if f.line.end <= edit.start {
                true
            } else if f.line.start >= edit.end {
                shift_span(&mut f.line, delta);
                shift_span(&mut f.fence, delta);
                shift_span(&mut f.info, delta);
                true
            } else if same_line && edit.start >= f.info.start && edit.end <= f.info.end {
                let next_info_end = f.info.end as isize + delta;
                if next_info_end < f.info.start as isize {
                    return false;
                }
                f.info.end = next_info_end as usize;
                f.line.end = (f.line.end as isize + delta).max(f.line.start as isize) as usize;
                true
            } else {
                false
            }
        });
        self.quotes
            .retain_mut(|q| patch_span(q, &edit, delta, true));
        self.alerts.retain_mut(|a| {
            patch_span(&mut a.quote, &edit, delta, true)
                && patch_span(&mut a.tag, &edit, delta, false)
        });
        self.items
            .retain_mut(|item| patch_span(item, &edit, delta, true));

        // 块模型带行号，跨行编辑要把编辑点之后的块整体平移 `line_delta` 行；
        // 跨越编辑点的块行号已不可靠，丢弃后由后台重解析补齐（只影响一帧）。
        self.blocks.retain_mut(|block| {
            if block.range.end <= edit.start {
                true
            } else if block.range.start >= edit.end {
                shift_span(&mut block.range, delta);
                block.first_line = (block.first_line as isize + line_delta).max(0) as usize;
                block.last_line =
                    (block.last_line as isize + line_delta).max(block.first_line as isize) as usize;
                true
            } else if same_line && edit.start > block.range.start && edit.end <= block.range.end {
                // 行内编辑：块只是变长，行号不变。
                block.range.end = (block.range.end as isize + delta) as usize;
                true
            } else {
                false
            }
        });
        if let Some(front) = &mut self.front_matter
            && !patch_span(front, &edit, delta, true)
        {
            self.front_matter = None;
        }
        self.setext_lines
            .retain_mut(|line| patch_span(line, &edit, delta, false));
        self.front_matter_lines
            .retain_mut(|line| patch_span(line, &edit, delta, false));

        let mut inserted_table = updated_table.clone();
        self.tables.retain_mut(|table| {
            if table.end <= edit.start {
                true
            } else if table.start >= edit.end {
                shift_span(table, delta);
                true
            } else if let Some(next) = inserted_table.take() {
                *table = next;
                true
            } else {
                false
            }
        });
        if let Some(next) = inserted_table {
            let pos = self.tables.partition_point(|t| t.start < next.start);
            self.tables.insert(pos, next);
        }

        self.rebuild_indices();
    }

    /// 用「只解析一个块」的结果局部替换已有解析，覆盖 `range`。
    ///
    /// 大文档逐键全文解析太贵，这里只重解析光标所在的块：调用方传入该块的源文切片、
    /// 它在全文中的绝对区间与起始行号，旧条目按「与区间相交」丢弃，新条目整体平移。
    pub fn merge_block(&mut self, slice: &str, range: Span, base_line: usize) {
        self.merge_block_with(slice, range, base_line, MarkdownOptions::default())
    }

    pub fn merge_block_with(
        &mut self,
        slice: &str,
        range: Span,
        base_line: usize,
        options: MarkdownOptions,
    ) {
        if slice.is_empty() {
            return;
        }
        let fresh = Self::parse_fragment(slice, range.start == 0, options, None);
        let shift = range.start;
        let hit = |span: &Span| span.start < range.end && range.start < span.end;

        self.math.retain(|formula| !hit(&formula.range));
        self.math.extend(fresh.math.into_iter().map(|mut formula| {
            for span in [&mut formula.range, &mut formula.open, &mut formula.close, &mut formula.content] {
                shift_span(span, shift as isize);
            }
            formula
        }));
        self.math.sort_by_key(|formula| formula.range.start);
        self.math_index
            .blocks
            .retain(|entry| !(entry.start < range.end && range.start < entry.end));
        self.math_index
            .blocks
            .extend(fresh.math_index.blocks.into_iter().map(|mut entry| {
                entry.start += shift;
                entry.end += shift;
                shift_span(&mut entry.content, shift as isize);
                entry
            }));
        self.math_index.blocks.sort_by_key(|entry| entry.start);
        self.math_index
            .labels
            .retain(|entry| !(entry.block_start >= range.start && entry.block_start < range.end));
        self.math_index
            .labels
            .extend(fresh.math_index.labels.into_iter().map(|mut entry| {
                entry.block_start += shift;
                entry
            }));
        self.math_index.labels.sort_by_key(|entry| entry.block_start);
        self.math_index
            .macro_defs
            .retain(|def| !hit(&def.range));
        self.math_index
            .macro_defs
            .extend(fresh.math_index.macro_defs.into_iter().map(|mut def| {
                def.block_start += shift;
                shift_span(&mut def.range, shift as isize);
                def
            }));
        self.math_index
            .macro_defs
            .sort_by_key(|def| (def.block_start, def.range.start));
        self.inline_spans.retain(|s| !hit(&s.owner));
        self.inline_spans
            .extend(fresh.inline_spans.into_iter().map(|mut s| {
                for r in [&mut s.owner, &mut s.open, &mut s.close, &mut s.content] {
                    shift_span(r, shift as isize);
                }
                s
            }));
        self.empty_pairs.retain(|r| !hit(r));
        self.empty_pairs.extend(
            fresh
                .empty_pairs
                .into_iter()
                .map(|r| r.start + shift..r.end + shift),
        );
        self.markers
            .retain(|mark| !(hit(&mark.token) || hit(&mark.owner)));
        self.markers
            .extend(fresh.markers.into_iter().map(|mark| Mark {
                owner: mark.owner.start + shift..mark.owner.end + shift,
                token: mark.token.start + shift..mark.token.end + shift,
                block: mark.block,
            }));
        self.styles.retain(|item| !hit(&item.range));
        self.styles
            .extend(fresh.styles.into_iter().map(|item| Styled {
                range: item.range.start + shift..item.range.end + shift,
                style: item.style,
            }));
        self.headings.retain(|item| !hit(&item.range));
        self.headings
            .extend(fresh.headings.into_iter().map(|heading| Heading {
                range: heading.range.start + shift..heading.range.end + shift,
                level: heading.level,
                title: heading.title,
                underline: heading
                    .underline
                    .map(|span| span.start + shift..span.end + shift),
            }));
        self.pictures.retain(|item| !hit(&item.range));
        self.pictures
            .extend(fresh.pictures.into_iter().map(|item| Picture {
                range: item.range.start + shift..item.range.end + shift,
                target: item.target,
                alt: item.alt,
                block: item.block,
                sizing: item.sizing,
            }));
        self.tasks.retain(|item| !hit(&item.range));
        self.tasks.extend(fresh.tasks.into_iter().map(|item| Task {
            range: item.range.start + shift..item.range.end + shift,
            checked: item.checked,
        }));
        self.links.retain(|item| !hit(&item.range));
        self.links.extend(fresh.links.into_iter().map(|item| Link {
            range: item.range.start + shift..item.range.end + shift,
            target: item.target,
            label: item.label,
            destination: item.destination.map(|span| span.start + shift..span.end + shift),
        }));
        self.footnote_defs.retain(|item| !hit(&item.range));
        self.footnote_defs
            .extend(fresh.footnote_defs.into_iter().map(|item| FootnoteDefSpan {
                range: item.range.start + shift..item.range.end + shift,
                open: item.open.start + shift..item.open.end + shift,
                label: item.label.start + shift..item.label.end + shift,
                close: item.close.start + shift..item.close.end + shift,
                content: item.content.start + shift..item.content.end + shift,
                key: item.key,
            }));
        self.footnote_refs.retain(|item| !hit(&item.range));
        self.footnote_refs
            .extend(fresh.footnote_refs.into_iter().map(|item| FootnoteRefSpan {
                range: item.range.start + shift..item.range.end + shift,
                open: item.open.start + shift..item.open.end + shift,
                label: item.label.start + shift..item.label.end + shift,
                close: item.close.start + shift..item.close.end + shift,
                key: item.key,
            }));
        self.link_defs.retain(|item| !hit(&item.range));
        self.link_defs
            .extend(fresh.link_defs.into_iter().map(|item| LinkDefSpan {
                range: item.range.start + shift..item.range.end + shift,
                open: item.open.start + shift..item.open.end + shift,
                label: item.label.start + shift..item.label.end + shift,
                close: item.close.start + shift..item.close.end + shift,
                dest: item.dest.start + shift..item.dest.end + shift,
                title: item.title.map(|t| t.start + shift..t.end + shift),
                is_data_url: item.is_data_url,
            }));
        self.abbrs.retain(|item| !hit(&item.range));
        self.abbrs
            .extend(fresh.abbrs.into_iter().map(|item| AbbrSpan {
                range: item.range.start + shift..item.range.end + shift,
                title: item.title,
            }));
        self.rubies.retain(|item| !hit(&item.range));
        self.rubies
            .extend(fresh.rubies.into_iter().map(|item| RubySpan {
                range: item.range.start + shift..item.range.end + shift,
                segments: item.segments,
                display_text: item.display_text,
            }));
        self.item_marks
            .retain(|item| !(hit(&item.item) || hit(&item.marker)));
        self.item_marks
            .extend(fresh.item_marks.into_iter().map(|item| ItemMark {
                item: item.item.start + shift..item.item.end + shift,
                marker: item.marker.start + shift..item.marker.end + shift,
                ordered: item.ordered,
                number: item.number,
                delimiter: item.delimiter,
                content: item.content + shift,
            }));
        self.replacements.retain(|item| !hit(&item.range));
        self.replacements
            .extend(fresh.replacements.into_iter().map(|item| Replacement {
                range: item.range.start + shift..item.range.end + shift,
                text: item.text,
                line_break: item.line_break,
            }));
        self.emojis.retain(|item| !hit(&item.range));
        self.emojis
            .extend(fresh.emojis.into_iter().map(|item| EmojiSpan {
                range: item.range.start + shift..item.range.end + shift,
                glyph: item.glyph,
            }));
        self.html_blocks.retain(|item| !hit(&item.range));
        self.html_blocks
            .extend(fresh.html_blocks.into_iter().map(|item| HtmlBlock {
                range: item.range.start + shift..item.range.end + shift,
            }));
        self.code_blocks.retain(|item| !hit(&item.range));
        self.code_blocks
            .extend(fresh.code_blocks.into_iter().map(|item| CodeBlock {
                range: item.range.start + shift..item.range.end + shift,
                fenced: item.fenced,
                language: item.language,
                open_line: item.open_line.start + shift..item.open_line.end + shift,
                info_span: item.info_span.start + shift..item.info_span.end + shift,
                content: item.content.start + shift..item.content.end + shift,
                close_line: item
                    .close_line
                    .map(|span| span.start + shift..span.end + shift),
            }));
        self.pending_fences.retain(|item| !hit(&item.line));
        self.pending_fences
            .extend(fresh.pending_fences.into_iter().map(|item| PendingFence {
                line: item.line.start + shift..item.line.end + shift,
                fence: item.fence.start + shift..item.fence.end + shift,
                info: item.info.start + shift..item.info.end + shift,
                fence_char: item.fence_char,
            }));
        self.quotes.retain(|item| !hit(item));
        self.quotes.extend(
            fresh
                .quotes
                .into_iter()
                .map(|span| span.start + shift..span.end + shift),
        );
        self.alerts.retain(|item| !hit(&item.quote));
        self.alerts
            .extend(fresh.alerts.into_iter().map(|item| AlertSpan {
                quote: item.quote.start + shift..item.quote.end + shift,
                tag: item.tag.start + shift..item.tag.end + shift,
                kind: item.kind,
            }));
        self.items.retain(|item| !hit(item));
        self.items.extend(
            fresh
                .items
                .into_iter()
                .map(|span| span.start + shift..span.end + shift),
        );
        self.tables.retain(|item| !hit(item));
        self.tables.extend(
            fresh
                .tables
                .into_iter()
                .map(|span| span.start + shift..span.end + shift),
        );
        self.blocks.retain(|item| !hit(&item.range));
        self.blocks.extend(fresh.blocks.into_iter().map(|item| Block {
            range: item.range.start + shift..item.range.end + shift,
            kind: item.kind,
            first_line: item.first_line + base_line,
            last_line: item.last_line + base_line,
        }));
        self.setext_lines.retain(|item| !hit(item));
        self.setext_lines.extend(
            fresh
                .setext_lines
                .into_iter()
                .map(|span| span.start + shift..span.end + shift),
        );
        self.front_matter_lines.retain(|item| !hit(item));
        self.front_matter_lines.extend(
            fresh
                .front_matter_lines
                .into_iter()
                .map(|span| span.start + shift..span.end + shift),
        );
        if range.start == 0 {
            // 只有文档开头才可能重新识别出 front matter。
            self.front_matter = fresh.front_matter.map(|span| span.start..span.end);
        }

        // 确保分块合并后所有有序表及二分查找索引均保持严格有序。
        self.inline_spans.sort_by_key(|s| s.owner.start);
        self.empty_pairs.sort_by_key(|r| r.start);
        self.empty_pairs.dedup();
        self.markers.sort_by_key(|mark| mark.token.start);
        self.styles.sort_by_key(|item| item.range.start);
        self.headings.sort_by_key(|h| h.range.start);
        self.pictures.sort_by_key(|item| item.range.start);
        self.tasks.sort_by_key(|item| item.range.start);
        self.links.sort_by_key(|item| item.range.start);
        self.footnote_defs.sort_by_key(|item| item.range.start);
        self.footnote_refs.sort_by_key(|item| item.range.start);
        self.item_marks.sort_by_key(|item| item.item.start);
        self.replacements.sort_by_key(|item| item.range.start);
        self.emojis.sort_by_key(|item| item.range.start);
        self.html_blocks.sort_by_key(|b| b.range.start);
        self.code_blocks.sort_by_key(|b| b.range.start);
        self.pending_fences.sort_by_key(|f| f.line.start);
        self.quotes.sort_by_key(|q| q.start);
        self.alerts.sort_by_key(|a| a.quote.start);
        self.items.sort_by_key(|i| i.start);
        self.tables.sort_by_key(|t| t.start);
        self.setext_lines.sort_by_key(|item| item.start);
        self.front_matter_lines.sort_by_key(|item| item.start);
        self.blocks.sort_by(super::parse::block_sort_cmp);
        self.rebuild_indices();
    }

    /// 同步翻转或恢复指定任务标记范围的勾选状态，避免点击任务框后等待异步重解析时闪回源码。
    pub fn set_task_checked(&mut self, range: &Span, checked: bool) {
        if let Some(task) = self.tasks.iter_mut().find(|t| t.range == *range) {
            task.checked = checked;
        } else {
            let pos = self.tasks.partition_point(|t| t.range.start < range.start);
            self.tasks.insert(
                pos,
                Task {
                    range: range.clone(),
                    checked,
                },
            );
        }

        if let Some(item) = self
            .styles
            .iter_mut()
            .find(|s| s.range == *range && matches!(s.style, Style::Task(_)))
        {
            item.style = Style::Task(checked);
        } else {
            let pos = self.styles.partition_point(|s| s.range.start < range.start);
            self.styles.insert(
                pos,
                Styled {
                    range: range.clone(),
                    style: Style::Task(checked),
                },
            );
            self.style_ends = prefix_ends(self.styles.iter().map(|item| item.range.end));
        }
    }

    /// 同步插入新任务行对应的项目符号与复选框标记，避免回车新建任务时短暂闪现源码。
    pub fn insert_task(&mut self, bullet: Option<usize>, range: &Span, checked: bool) {
        if let Some(b) = bullet {
            let b_range = b..b + 1;
            if !self
                .styles
                .iter()
                .any(|s| s.range == b_range && matches!(s.style, Style::Bullet))
            {
                let pos = self.styles.partition_point(|s| s.range.start < b);
                self.styles.insert(
                    pos,
                    Styled {
                        range: b_range,
                        style: Style::Bullet,
                    },
                );
            }
        }
        self.set_task_checked(range, checked);
        self.style_ends = prefix_ends(self.styles.iter().map(|item| item.range.end));
    }
}
