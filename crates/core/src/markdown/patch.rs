//! 组合态平移、即时局部修补、分块合并与任务状态同步。

use std::collections::HashSet;

use super::model::{
    AbbrSpan, AlertSpan, Block, CodeBlock, EmojiSpan, FootnoteDefSpan, FootnoteRefSpan, Heading,
    HtmlBlock, ItemMark, Link, LinkDefSpan, Mark, Markdown, MarkdownOptions, PendingFence, Picture,
    Replacement, RubySpan, Span, Style, Styled, Task,
};
use super::parse::prefix_ends;

/// 仅从 `start_ix` 起原地执行 `retain_mut`，跳过完全位于编辑点之前的无变更前缀。
fn retain_mut_from<T>(vec: &mut Vec<T>, start_ix: usize, mut keep: impl FnMut(&mut T) -> bool) {
    let len = vec.len();
    if start_ix >= len {
        return;
    }
    let mut write = start_ix;
    for read in start_ix..len {
        if keep(&mut vec[read]) {
            if write != read {
                vec.swap(write, read);
            }
            write += 1;
        }
    }
    vec.truncate(write);
}

/// 在有序且允许嵌套的表中利用前缀最大终点 `ends` 仅局部替换与 `range` 相交的片段，避免全表扫描与全表重排。
fn splice_sorted_with_ends<T, FSpan, FCmp>(
    vec: &mut Vec<T>,
    ends: &[usize],
    range: &Span,
    fresh: Vec<T>,
    span_of: FSpan,
    cmp: FCmp,
) where
    FSpan: Fn(&T) -> Span,
    FCmp: Fn(&T, &T) -> std::cmp::Ordering,
{
    let lo = if ends.len() == vec.len() {
        ends.partition_point(|&e| e <= range.start)
    } else {
        0
    };
    let hi = vec.partition_point(|item| span_of(item).start < range.end);
    let mut merged = Vec::with_capacity(hi.saturating_sub(lo) + fresh.len());
    for item in vec.drain(lo..hi) {
        let s = span_of(&item);
        if !(s.start < range.end && range.start < s.end) {
            merged.push(item);
        }
    }
    merged.extend(fresh);
    merged.sort_by(cmp);
    vec.splice(lo..lo, merged);
}

/// 在按起点有序且基本不重叠的表中局部替换与 `range` 相交的片段（无全表 `sort_by_key`）。
fn splice_sorted_disjoint<T, FSpan, FKey, K>(
    vec: &mut Vec<T>,
    range: &Span,
    fresh: Vec<T>,
    span_of: FSpan,
    key_of: FKey,
) where
    FSpan: Fn(&T) -> Span,
    FKey: Fn(&T) -> K,
    K: Ord,
{
    let lo = vec.partition_point(|item| span_of(item).end <= range.start);
    let hi = vec.partition_point(|item| span_of(item).start < range.end);
    let mut merged = Vec::with_capacity(hi.saturating_sub(lo) + fresh.len());
    for item in vec.drain(lo..hi) {
        let s = span_of(&item);
        if !(s.start < range.end && range.start < s.end) {
            merged.push(item);
        }
    }
    merged.extend(fresh);
    merged.sort_by_key(key_of);
    vec.splice(lo..lo, merged);
}

/// 在已按 `key_of` 有序的表中仅插入少量已排序的新元素（用于 `markers`/`item_marks` 局部合并）。
fn merge_small_sorted<T, FKey, K>(vec: &mut Vec<T>, mut fresh: Vec<T>, key_of: FKey)
where
    FKey: Fn(&T) -> K,
    K: Ord,
{
    if fresh.is_empty() {
        return;
    }
    fresh.sort_by_key(&key_of);
    let first_key = key_of(&fresh[0]);
    let last_key = key_of(fresh.last().unwrap());
    let lo = vec.partition_point(|item| key_of(item) < first_key);
    let hi = vec.partition_point(|item| key_of(item) <= last_key);
    let mut merged = Vec::with_capacity(hi.saturating_sub(lo) + fresh.len());
    merged.extend(vec.drain(lo..hi));
    merged.extend(fresh);
    merged.sort_by_key(key_of);
    vec.splice(lo..lo, merged);
}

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
        let inline_lo = if self.inline_span_ends.len() == self.inline_spans.len() {
            self.inline_span_ends.partition_point(|&e| e <= edit.start)
        } else {
            0
        };
        let marker_lo = if self.marker_ends.len() == self.markers.len() {
            self.marker_ends.partition_point(|&e| e <= edit.start)
        } else {
            0
        };
        let style_lo = if self.style_ends.len() == self.styles.len() {
            self.style_ends.partition_point(|&e| e <= edit.start)
        } else {
            0
        };
        let link_lo = if self.link_ends.len() == self.links.len() {
            self.link_ends.partition_point(|&e| e <= edit.start)
        } else {
            0
        };
        let fn_def_lo = if self.footnote_def_ends.len() == self.footnote_defs.len() {
            self.footnote_def_ends.partition_point(|&e| e <= edit.start)
        } else {
            0
        };
        let fn_ref_lo = if self.footnote_ref_ends.len() == self.footnote_refs.len() {
            self.footnote_ref_ends.partition_point(|&e| e <= edit.start)
        } else {
            0
        };
        let item_mark_lo = if self.item_mark_ends.len() == self.item_marks.len() {
            self.item_mark_ends.partition_point(|&e| e <= edit.start)
        } else {
            0
        };
        let quote_lo = if self.quote_ends.len() == self.quotes.len() {
            self.quote_ends.partition_point(|&e| e <= edit.start)
        } else {
            0
        };
        let item_lo = if self.item_ends.len() == self.items.len() {
            self.item_ends.partition_point(|&e| e <= edit.start)
        } else {
            0
        };
        let block_lo = if self.block_ends.len() == self.blocks.len() {
            self.block_ends.partition_point(|&e| e <= edit.start)
        } else {
            0
        };

        let math_lo = self.math.partition_point(|m| m.range.end <= edit.start);
        retain_mut_from(&mut self.math, math_lo, |formula| {
            patch_span(&mut formula.open, &edit, delta, false)
                && patch_span(&mut formula.close, &edit, delta, false)
                && patch_span(&mut formula.range, &edit, delta, true)
                && patch_span(&mut formula.content, &edit, delta, true)
        });
        let mblock_lo = self
            .math_index
            .blocks
            .partition_point(|e| e.end <= edit.start);
        retain_mut_from(&mut self.math_index.blocks, mblock_lo, |entry| {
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
        retain_mut_from(&mut self.inline_spans, inline_lo, |s| {
            let keep = patch_span(&mut s.open, &edit, delta, false)
                && patch_span(&mut s.close, &edit, delta, false)
                && patch_span(&mut s.owner, &edit, delta, true)
                && s.open.end <= s.close.start;
            if keep {
                s.content = s.open.end..s.close.start;
            }
            keep
        });
        let ep_lo = self.empty_pairs.partition_point(|s| s.end <= edit.start);
        retain_mut_from(&mut self.empty_pairs, ep_lo, |s| {
            patch_span(s, &edit, delta, false)
        });

        // 编辑落在定界符上（删掉一部分，或在定界符内部插入）时主动失效该元素：
        // 宁可短暂显示源码，也不要错误地继续加粗/保持链接。
        // 边界插入（`**|`）不算，用户仍可继续往元素里追加内容。
        let mut touched_vec: Vec<Span> = Vec::new();
        for mark in &self.markers[marker_lo..] {
            let token = &mark.token;
            if token.start > edit.end {
                break;
            }
            if (edit.start < token.end && token.start < edit.end)
                || (edit.start == edit.end && token.start < edit.start && edit.start < token.end)
            {
                touched_vec.push(mark.owner.clone());
            }
        }
        let touched_set: Option<HashSet<Span>> = (touched_vec.len() > 4)
            .then(|| touched_vec.iter().cloned().collect());
        let is_touched = |span: &Span| -> bool {
            if touched_vec.is_empty() {
                false
            } else if let Some(set) = &touched_set {
                set.contains(span)
            } else {
                touched_vec.contains(span)
            }
        };

        // 仅当 owner 跨越 edit.start 时前导 marker 才需要调整 owner，常规同行/后移只扫描受影响区段。
        self.markers.retain_mut(|mark| {
            if mark.token.end <= edit.start {
                if mark.owner.end <= edit.start {
                    true
                } else {
                    patch_span(&mut mark.owner, &edit, delta, same_line)
                }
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

        retain_mut_from(&mut self.styles, style_lo, |item| {
            let stretch =
                same_line && !matches!(item.style, Style::Bullet | Style::Task(_) | Style::Rule);
            !is_touched(&item.range) && patch_span(&mut item.range, &edit, delta, stretch)
        });

        let heading_lo = self.headings.partition_point(|h| h.range.end <= edit.start);
        retain_mut_from(&mut self.headings, heading_lo, |h| {
            !is_touched(&h.range) && patch_span(&mut h.range, &edit, delta, same_line)
        });
        let pic_lo = self.pictures.partition_point(|p| p.range.end <= edit.start);
        retain_mut_from(&mut self.pictures, pic_lo, |p| {
            patch_span(&mut p.range, &edit, delta, false)
        });
        retain_mut_from(&mut self.links, link_lo, |link| {
            if let Some(mut destination) = link.destination.take()
                && !is_touched(&link.range)
                && patch_span(&mut destination, &edit, delta, false)
            {
                link.destination = Some(destination);
            }
            patch_span(&mut link.range, &edit, delta, same_line)
        });
        retain_mut_from(&mut self.footnote_defs, fn_def_lo, |def| {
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
        retain_mut_from(&mut self.footnote_refs, fn_ref_lo, |fref| {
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
        let ldef_lo = self.link_defs.partition_point(|d| d.range.end <= edit.start);
        retain_mut_from(&mut self.link_defs, ldef_lo, |def| {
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
        let abbr_lo = self.abbrs.partition_point(|a| a.range.end <= edit.start);
        retain_mut_from(&mut self.abbrs, abbr_lo, |abbr| {
            patch_span(&mut abbr.range, &edit, delta, same_line)
        });
        let ruby_lo = self.rubies.partition_point(|r| r.range.end <= edit.start);
        retain_mut_from(&mut self.rubies, ruby_lo, |ruby| {
            patch_span(&mut ruby.range, &edit, delta, false)
        });
        retain_mut_from(&mut self.item_marks, item_mark_lo, |mark| {
            // 标记本身被编辑过就整条失效，等后台重解析重新给出槽位。
            let marker = patch_span(&mut mark.marker, &edit, delta, false);
            let item = patch_span(&mut mark.item, &edit, delta, true);
            mark.content = shift_bound(mark.content, &edit, delta);
            marker && item
        });
        let rep_lo = self
            .replacements
            .partition_point(|r| r.range.end <= edit.start);
        retain_mut_from(&mut self.replacements, rep_lo, |item| {
            patch_span(&mut item.range, &edit, delta, false)
        });
        let emoji_lo = self.emojis.partition_point(|e| e.range.end <= edit.start);
        retain_mut_from(&mut self.emojis, emoji_lo, |emoji| {
            patch_span(&mut emoji.range, &edit, delta, false)
        });
        let html_lo = self
            .html_blocks
            .partition_point(|b| b.range.end <= edit.start);
        retain_mut_from(&mut self.html_blocks, html_lo, |block| {
            patch_span(&mut block.range, &edit, delta, true)
        });
        let task_lo = self.tasks.partition_point(|t| t.range.end <= edit.start);
        retain_mut_from(&mut self.tasks, task_lo, |t| {
            patch_span(&mut t.range, &edit, delta, false)
        });
        let code_lo = self
            .code_blocks
            .partition_point(|b| b.range.end <= edit.start);
        retain_mut_from(&mut self.code_blocks, code_lo, |b| {
            patch_code_block(b, &edit, delta)
        });
        let pf_lo = self
            .pending_fences
            .partition_point(|f| f.line.end <= edit.start);
        retain_mut_from(&mut self.pending_fences, pf_lo, |f| {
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
        retain_mut_from(&mut self.quotes, quote_lo, |q| {
            patch_span(q, &edit, delta, true)
        });
        // 嵌套警告框按起点排序，外层警告框的终点可能比内层更晚。
        let alert_lo = if self.alert_ends.len() == self.alerts.len() {
            self.alert_ends.partition_point(|&e| e <= edit.start)
        } else {
            0
        };
        retain_mut_from(&mut self.alerts, alert_lo, |a| {
            patch_span(&mut a.quote, &edit, delta, true)
                && patch_span(&mut a.tag, &edit, delta, false)
        });
        retain_mut_from(&mut self.items, item_lo, |item| {
            patch_span(item, &edit, delta, true)
        });

        // 块模型带行号，跨行编辑要把编辑点之后的块整体平移 `line_delta` 行；
        // 跨越编辑点的块行号已不可靠，丢弃后由后台重解析补齐（只影响一帧）。
        retain_mut_from(&mut self.blocks, block_lo, |block| {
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

        splice_sorted_disjoint(
            &mut self.math,
            &range,
            fresh
                .math
                .into_iter()
                .map(|mut formula| {
                    for span in [
                        &mut formula.range,
                        &mut formula.open,
                        &mut formula.close,
                        &mut formula.content,
                    ] {
                        shift_span(span, shift as isize);
                    }
                    formula
                })
                .collect(),
            |f| f.range.clone(),
            |f| f.range.start,
        );
        splice_sorted_disjoint(
            &mut self.math_index.blocks,
            &range,
            fresh
                .math_index
                .blocks
                .into_iter()
                .map(|mut entry| {
                    entry.start += shift;
                    entry.end += shift;
                    shift_span(&mut entry.content, shift as isize);
                    entry
                })
                .collect(),
            |e| e.start..e.end,
            |e| e.start,
        );
        let label_lo = self
            .math_index
            .labels
            .partition_point(|e| e.block_start < range.start);
        let label_hi = self
            .math_index
            .labels
            .partition_point(|e| e.block_start < range.end);
        let mut fresh_labels: Vec<_> = fresh
            .math_index
            .labels
            .into_iter()
            .map(|mut entry| {
                entry.block_start += shift;
                entry
            })
            .collect();
        fresh_labels.sort_by_key(|e| e.block_start);
        self.math_index
            .labels
            .splice(label_lo..label_hi, fresh_labels);

        splice_sorted_disjoint(
            &mut self.math_index.macro_defs,
            &range,
            fresh
                .math_index
                .macro_defs
                .into_iter()
                .map(|mut def| {
                    def.block_start += shift;
                    shift_span(&mut def.range, shift as isize);
                    def
                })
                .collect(),
            |d| d.range.clone(),
            |d| (d.block_start, d.range.start),
        );
        splice_sorted_with_ends(
            &mut self.inline_spans,
            &self.inline_span_ends,
            &range,
            fresh
                .inline_spans
                .into_iter()
                .map(|mut s| {
                    for r in [&mut s.owner, &mut s.open, &mut s.close, &mut s.content] {
                        shift_span(r, shift as isize);
                    }
                    s
                })
                .collect(),
            |s| s.owner.clone(),
            |a, b| a.owner.start.cmp(&b.owner.start),
        );
        splice_sorted_disjoint(
            &mut self.empty_pairs,
            &range,
            fresh
                .empty_pairs
                .into_iter()
                .map(|r| r.start + shift..r.end + shift)
                .collect(),
            |r| r.clone(),
            |r| r.start,
        );
        self.empty_pairs.dedup();

        // markers / item_marks 的删除条件同时涉及 owner/item 与 token/marker，保留精确过滤后仅局部插入新项（免全表 sort）。
        self.markers
            .retain(|mark| !(hit(&mark.token) || hit(&mark.owner)));
        merge_small_sorted(
            &mut self.markers,
            fresh
                .markers
                .into_iter()
                .map(|mark| Mark {
                    owner: mark.owner.start + shift..mark.owner.end + shift,
                    token: mark.token.start + shift..mark.token.end + shift,
                    ..mark
                })
                .collect(),
            |mark| mark.token.start,
        );

        splice_sorted_with_ends(
            &mut self.styles,
            &self.style_ends,
            &range,
            fresh
                .styles
                .into_iter()
                .map(|item| Styled {
                    range: item.range.start + shift..item.range.end + shift,
                    style: item.style,
                })
                .collect(),
            |item| item.range.clone(),
            |a, b| a.range.start.cmp(&b.range.start),
        );
        splice_sorted_disjoint(
            &mut self.headings,
            &range,
            fresh
                .headings
                .into_iter()
                .map(|heading| Heading {
                    range: heading.range.start + shift..heading.range.end + shift,
                    level: heading.level,
                    title: heading.title,
                    underline: heading
                        .underline
                        .map(|span| span.start + shift..span.end + shift),
                })
                .collect(),
            |h| h.range.clone(),
            |h| h.range.start,
        );
        splice_sorted_disjoint(
            &mut self.pictures,
            &range,
            fresh
                .pictures
                .into_iter()
                .map(|item| Picture {
                    range: item.range.start + shift..item.range.end + shift,
                    target: item.target,
                    alt: item.alt,
                    block: item.block,
                    sizing: item.sizing,
                })
                .collect(),
            |p| p.range.clone(),
            |p| p.range.start,
        );
        splice_sorted_disjoint(
            &mut self.tasks,
            &range,
            fresh
                .tasks
                .into_iter()
                .map(|item| Task {
                    range: item.range.start + shift..item.range.end + shift,
                    checked: item.checked,
                })
                .collect(),
            |t| t.range.clone(),
            |t| t.range.start,
        );
        splice_sorted_with_ends(
            &mut self.links,
            &self.link_ends,
            &range,
            fresh
                .links
                .into_iter()
                .map(|item| Link {
                    range: item.range.start + shift..item.range.end + shift,
                    target: item.target,
                    label: item.label,
                    destination: item
                        .destination
                        .map(|span| span.start + shift..span.end + shift),
                })
                .collect(),
            |l| l.range.clone(),
            |a, b| a.range.start.cmp(&b.range.start),
        );
        splice_sorted_with_ends(
            &mut self.footnote_defs,
            &self.footnote_def_ends,
            &range,
            fresh
                .footnote_defs
                .into_iter()
                .map(|item| FootnoteDefSpan {
                    range: item.range.start + shift..item.range.end + shift,
                    open: item.open.start + shift..item.open.end + shift,
                    label: item.label.start + shift..item.label.end + shift,
                    close: item.close.start + shift..item.close.end + shift,
                    content: item.content.start + shift..item.content.end + shift,
                    key: item.key,
                })
                .collect(),
            |d| d.range.clone(),
            |a, b| a.range.start.cmp(&b.range.start),
        );
        splice_sorted_with_ends(
            &mut self.footnote_refs,
            &self.footnote_ref_ends,
            &range,
            fresh
                .footnote_refs
                .into_iter()
                .map(|item| FootnoteRefSpan {
                    range: item.range.start + shift..item.range.end + shift,
                    open: item.open.start + shift..item.open.end + shift,
                    label: item.label.start + shift..item.label.end + shift,
                    close: item.close.start + shift..item.close.end + shift,
                    key: item.key,
                })
                .collect(),
            |r| r.range.clone(),
            |a, b| a.range.start.cmp(&b.range.start),
        );
        splice_sorted_disjoint(
            &mut self.link_defs,
            &range,
            fresh
                .link_defs
                .into_iter()
                .map(|item| LinkDefSpan {
                    range: item.range.start + shift..item.range.end + shift,
                    open: item.open.start + shift..item.open.end + shift,
                    label: item.label.start + shift..item.label.end + shift,
                    close: item.close.start + shift..item.close.end + shift,
                    dest: item.dest.start + shift..item.dest.end + shift,
                    title: item.title.map(|t| t.start + shift..t.end + shift),
                    is_data_url: item.is_data_url,
                })
                .collect(),
            |d| d.range.clone(),
            |d| d.range.start,
        );
        splice_sorted_disjoint(
            &mut self.abbrs,
            &range,
            fresh
                .abbrs
                .into_iter()
                .map(|item| AbbrSpan {
                    range: item.range.start + shift..item.range.end + shift,
                    title: item.title,
                })
                .collect(),
            |a| a.range.clone(),
            |a| a.range.start,
        );
        splice_sorted_disjoint(
            &mut self.rubies,
            &range,
            fresh
                .rubies
                .into_iter()
                .map(|item| RubySpan {
                    range: item.range.start + shift..item.range.end + shift,
                    segments: item.segments,
                    display_text: item.display_text,
                })
                .collect(),
            |r| r.range.clone(),
            |r| r.range.start,
        );

        self.item_marks
            .retain(|item| !(hit(&item.item) || hit(&item.marker)));
        merge_small_sorted(
            &mut self.item_marks,
            fresh
                .item_marks
                .into_iter()
                .map(|item| ItemMark {
                    item: item.item.start + shift..item.item.end + shift,
                    marker: item.marker.start + shift..item.marker.end + shift,
                    ordered: item.ordered,
                    number: item.number,
                    delimiter: item.delimiter,
                    content: item.content + shift,
                })
                .collect(),
            |item| item.item.start,
        );

        splice_sorted_disjoint(
            &mut self.replacements,
            &range,
            fresh
                .replacements
                .into_iter()
                .map(|item| Replacement {
                    range: item.range.start + shift..item.range.end + shift,
                    text: item.text,
                    line_break: item.line_break,
                })
                .collect(),
            |r| r.range.clone(),
            |r| r.range.start,
        );
        splice_sorted_disjoint(
            &mut self.emojis,
            &range,
            fresh
                .emojis
                .into_iter()
                .map(|item| EmojiSpan {
                    range: item.range.start + shift..item.range.end + shift,
                    glyph: item.glyph,
                })
                .collect(),
            |e| e.range.clone(),
            |e| e.range.start,
        );
        splice_sorted_disjoint(
            &mut self.html_blocks,
            &range,
            fresh
                .html_blocks
                .into_iter()
                .map(|item| HtmlBlock {
                    range: item.range.start + shift..item.range.end + shift,
                })
                .collect(),
            |b| b.range.clone(),
            |b| b.range.start,
        );
        splice_sorted_disjoint(
            &mut self.code_blocks,
            &range,
            fresh
                .code_blocks
                .into_iter()
                .map(|item| CodeBlock {
                    range: item.range.start + shift..item.range.end + shift,
                    fenced: item.fenced,
                    language: item.language,
                    open_line: item.open_line.start + shift..item.open_line.end + shift,
                    info_span: item.info_span.start + shift..item.info_span.end + shift,
                    content: item.content.start + shift..item.content.end + shift,
                    close_line: item
                        .close_line
                        .map(|span| span.start + shift..span.end + shift),
                })
                .collect(),
            |b| b.range.clone(),
            |b| b.range.start,
        );
        splice_sorted_disjoint(
            &mut self.pending_fences,
            &range,
            fresh
                .pending_fences
                .into_iter()
                .map(|item| PendingFence {
                    line: item.line.start + shift..item.line.end + shift,
                    fence: item.fence.start + shift..item.fence.end + shift,
                    info: item.info.start + shift..item.info.end + shift,
                    fence_char: item.fence_char,
                })
                .collect(),
            |f| f.line.clone(),
            |f| f.line.start,
        );
        splice_sorted_with_ends(
            &mut self.quotes,
            &self.quote_ends,
            &range,
            fresh
                .quotes
                .into_iter()
                .map(|span| span.start + shift..span.end + shift)
                .collect(),
            |q| q.clone(),
            |a, b| a.start.cmp(&b.start),
        );
        splice_sorted_with_ends(
            &mut self.alerts,
            &self.alert_ends,
            &range,
            fresh
                .alerts
                .into_iter()
                .map(|item| AlertSpan {
                    quote: item.quote.start + shift..item.quote.end + shift,
                    tag: item.tag.start + shift..item.tag.end + shift,
                    kind: item.kind,
                })
                .collect(),
            |a| a.quote.clone(),
            |a, b| a.quote.start.cmp(&b.quote.start),
        );
        splice_sorted_with_ends(
            &mut self.items,
            &self.item_ends,
            &range,
            fresh
                .items
                .into_iter()
                .map(|span| span.start + shift..span.end + shift)
                .collect(),
            |i| i.clone(),
            |a, b| a.start.cmp(&b.start),
        );
        splice_sorted_disjoint(
            &mut self.tables,
            &range,
            fresh
                .tables
                .into_iter()
                .map(|span| span.start + shift..span.end + shift)
                .collect(),
            |t| t.clone(),
            |t| t.start,
        );
        splice_sorted_with_ends(
            &mut self.blocks,
            &self.block_ends,
            &range,
            fresh
                .blocks
                .into_iter()
                .map(|item| Block {
                    range: item.range.start + shift..item.range.end + shift,
                    kind: item.kind,
                    first_line: item.first_line + base_line,
                    last_line: item.last_line + base_line,
                })
                .collect(),
            |b| b.range.clone(),
            super::parse::block_sort_cmp,
        );
        splice_sorted_disjoint(
            &mut self.setext_lines,
            &range,
            fresh
                .setext_lines
                .into_iter()
                .map(|span| span.start + shift..span.end + shift)
                .collect(),
            |s| s.clone(),
            |s| s.start,
        );
        splice_sorted_disjoint(
            &mut self.front_matter_lines,
            &range,
            fresh
                .front_matter_lines
                .into_iter()
                .map(|span| span.start + shift..span.end + shift)
                .collect(),
            |s| s.clone(),
            |s| s.start,
        );
        if range.start == 0 {
            // 只有文档开头才可能重新识别出 front matter。
            self.front_matter = fresh.front_matter.map(|span| span.start..span.end);
        }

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

#[cfg(test)]
mod tests {
    use super::*;

    const NESTED_ALERTS: &str = "> [!NOTE]\n>\n> > [!TIP]\n> > nested\n>\n> tail\n";

    #[test]
    fn patch_stretches_outer_alert_after_nested_alert_ends() {
        let mut parsed = Markdown::parse(NESTED_ALERTS);
        let edit = NESTED_ALERTS.find("tail").unwrap() + 2;
        let mut edited = NESTED_ALERTS.to_owned();
        edited.insert(edit, 'x');

        parsed.patch(edit..edit, 1, true, 0, None);

        assert_eq!(parsed.alerts[0].quote.end, edited.len());
        assert_eq!(parsed.alerts, Markdown::parse(&edited).alerts);
    }

    #[test]
    fn merge_block_replaces_outer_alert_after_nested_alert_ends() {
        let text = format!("{NESTED_ALERTS}\n> [!WARNING]\n> next\n");
        let mut parsed = Markdown::parse(&text);
        assert_eq!(parsed.alerts.len(), 3);
        let expected = parsed.alerts[1..].to_vec();
        let start = text.find("> tail").unwrap();
        let range = start..NESTED_ALERTS.len();

        parsed.merge_block(&text[range.clone()], range, 5);

        assert_eq!(parsed.alerts, expected);
    }
}
