//! 展开图片源码的折行索引，按原有源码分片发射完整的视觉行。

use std::{collections::BTreeMap, ops::Range, rc::Rc};

use gpui::{LineLayout, Pixels, Window, px};
use pumice_core::Document;

use super::{
    geometry::{Geometry, horizontal_distance},
    projection::{Projection, shape_rich_row, shape_unwrapped_line},
};

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct PictureWrapKey {
    pub generation: u64,
    pub revision: u64,
    pub parsed_revision: u64,
    pub parsed_generation: u64,
    pub width: u32,
    pub text_scale: u32,
    pub zoom_scale: u32,
    pub list_depth: usize,
    pub collapse_whitespace: bool,
    pub show_br_tags: bool,
    pub revealed: Vec<Range<usize>>,
    pub whitespace_caret: Option<usize>,
}

pub(super) struct PictureWrap {
    pub key: PictureWrapKey,
    pub text: String,
    pub breaks: Vec<usize>,
}

impl PictureWrap {
    pub fn spans_in(&self, chunk: Range<usize>) -> impl Iterator<Item = Range<usize>> + '_ {
        let starts = &self.breaks[..self.breaks.len() - 1];
        let first = starts.partition_point(|&start| start < chunk.start);
        let end = starts.partition_point(|&start| start < chunk.end);
        self.breaks[first..=end]
            .windows(2)
            .map(|pair| pair[0]..pair[1])
    }

    pub fn caret_row_start(&self, offset: usize) -> Option<usize> {
        self.caret_row_index(offset).map(|index| self.breaks[index])
    }

    pub fn adjacent_span(&self, offset: usize, forward: bool) -> Option<Range<usize>> {
        let row = self.caret_row_index(offset)?;
        let next = if forward {
            row + 1
        } else {
            row.checked_sub(1)?
        };
        Some(self.breaks[next]..*self.breaks.get(next + 1)?)
    }

    pub(super) fn step_vertical(
        &self,
        doc: &Document,
        layouts: &BTreeMap<usize, Geometry>,
        head: usize,
        preferred_x: Option<Pixels>,
        forward: bool,
    ) -> Option<usize> {
        let target = self.adjacent_span(head, forward)?;
        // 一条视觉行可能有多个横向片段，按首选 x 选择命中的文本片段。
        let offset = if let Some(x) = preferred_x
            && let Some(geometry) = layouts
                .range(target.clone())
                .map(|(_, geometry)| geometry)
                .min_by_key(|geometry| horizontal_distance(geometry.bounds, x))
        {
            geometry.byte_at_edge_subline(x, forward)
        } else {
            let col = head - self.caret_row_start(head)?;
            doc.floor_boundary((target.start + col).min(target.end))
        };
        // 共享的软折行边界归下一行，上下键必须停在目标行内。
        if offset == target.end && target.end < *self.breaks.last()? {
            Some(doc.grapheme(offset, false).max(target.start))
        } else {
            Some(offset)
        }
    }

    fn caret_row_index(&self, offset: usize) -> Option<usize> {
        let (&first, &last) = (self.breaks.first()?, self.breaks.last()?);
        if !(first..=last).contains(&offset) {
            return None;
        }
        self.breaks[..self.breaks.len() - 1]
            .partition_point(|&start| start <= offset)
            .checked_sub(1)
    }
}

pub(super) type CachedPictureWrap = Rc<PictureWrap>;

struct PendingUnit {
    source: usize,
    text: String,
    advance: Pixels,
    break_all: bool,
    is_preview: bool,
}

pub(super) struct PictureWrapBuilder {
    breaks: Vec<usize>,
    width: Pixels,
    pending: Vec<PendingUnit>,
    last_source: usize,
}

impl PictureWrapBuilder {
    pub fn new(start: usize, width: Pixels) -> Self {
        Self {
            breaks: vec![start],
            width,
            pending: Vec::new(),
            last_source: start,
        }
    }

    pub fn add_preview(&mut self, width: Pixels) {
        // 预览随前一个源码区间渲染，按原子对象参与折行宽度累计。
        self.pending.push(PendingUnit {
            source: self.last_source,
            text: "\u{FFFC}".to_owned(),
            advance: width,
            break_all: false,
            is_preview: true,
        });
    }

    pub fn add_projection(
        &mut self,
        doc: &Document,
        projection: &Projection,
        keep_words: bool,
        leading: Pixels,
        window: &Window,
    ) {
        if !projection.needs_rich_layout() {
            let shaped = shape_unwrapped_line(
                window.text_system(),
                projection.display.clone(),
                projection.font_size,
                &projection.runs,
            );
            self.add_shaped(
                doc,
                projection,
                0,
                &projection.display,
                &shaped.unwrapped_layout,
                keep_words,
                leading,
                px(0.),
            );
            return;
        }
        let mut next_break = projection.hard_breaks.iter().peekable();
        let mut leading = leading;
        for sub in shape_rich_row(projection, px(100_000.), window) {
            let mut right = px(0.);
            for (index, chunk) in sub.chunks.iter().enumerate() {
                let left = (chunk.x_start - right).max(px(0.)) + leading;
                leading = px(0.);
                let trailing = if index + 1 == sub.chunks.len() {
                    sub.trailing_pad
                } else {
                    px(0.)
                };
                if let Some(shaped) = &chunk.shaped {
                    self.add_shaped(
                        doc,
                        projection,
                        chunk.display_range.start,
                        &shaped.text,
                        &shaped.unwrapped_layout,
                        keep_words,
                        left,
                        trailing,
                    );
                } else {
                    let source = projection.source_index(chunk.display_range.start);
                    self.last_source = source;
                    self.pending.push(PendingUnit {
                        source,
                        text: "\u{FFFC}".to_owned(),
                        advance: left + chunk.x_end - chunk.x_start + trailing,
                        break_all: false,
                        is_preview: false,
                    });
                }
                right = chunk.x_end;
            }
            if next_break.next_if_eq(&&sub.display_range.end).is_some() {
                // 硬换行由投影绘制，接续的文字从可用宽度起点重新计算。
                self.flush_line_breaks();
            }
        }
    }

    fn add_shaped(
        &mut self,
        doc: &Document,
        projection: &Projection,
        display_start: usize,
        text: &str,
        layout: &LineLayout,
        keep_words: bool,
        leading: Pixels,
        trailing: Pixels,
    ) {
        let mut glyphs = layout.runs.iter().flat_map(|run| &run.glyphs).peekable();
        self.add_positions(
            doc,
            projection,
            display_start,
            text,
            keep_words,
            leading,
            trailing,
            |end| {
                while glyphs.peek().is_some_and(|glyph| glyph.index < end) {
                    glyphs.next();
                }
                glyphs.peek().map_or(layout.width, |glyph| glyph.position.x)
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn add_positions(
        &mut self,
        doc: &Document,
        projection: &Projection,
        display_start: usize,
        text: &str,
        keep_words: bool,
        leading: Pixels,
        trailing: Pixels,
        mut x_after: impl FnMut(usize) -> Pixels,
    ) {
        let start_len = self.pending.len();
        let mut previous_x = px(0.);
        let mut next_grapheme = 0;
        for (index, ch) in text.char_indices() {
            let source = projection.source_index(display_start + index);
            let end = index + ch.len_utf8();
            let x = x_after(end);
            let advance = (x - previous_x).max(px(0.));
            previous_x = x;
            if self.pending.len() > start_len
                && let Some(last) = self.pending.last_mut()
                && !last.is_preview
                && (source == last.source || source < next_grapheme)
            {
                last.text.push(ch);
                last.advance += advance;
                continue;
            }
            // ASCII 载荷走字节快路径，Unicode 替代文本的组合字符共用同一个折行单元。
            next_grapheme = if ch.is_ascii() && text.as_bytes().get(end).is_none_or(u8::is_ascii) {
                source + 1
            } else {
                doc.grapheme(source, true)
            };
            self.last_source = source;
            self.pending.push(PendingUnit {
                source,
                text: ch.to_string(),
                advance,
                break_all: !keep_words,
                is_preview: false,
            });
        }
        if let Some(first) = self.pending.get_mut(start_len) {
            first.advance += leading;
        }
        if self.pending.len() > start_len
            && let Some(last) = self.pending.last_mut()
        {
            last.advance += trailing;
        }
    }

    fn compute_breaks_for_pending(&self) -> Vec<usize> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        let mut joined = String::new();
        let mut byte_to_unit: Vec<(usize, usize)> = Vec::with_capacity(self.pending.len());
        let mut break_all: Vec<Range<usize>> = Vec::new();
        let mut object_ranges: Vec<Range<usize>> = Vec::new();
        for (i, unit) in self.pending.iter().enumerate() {
            let s = joined.len();
            joined.push_str(&unit.text);
            let e = joined.len();
            byte_to_unit.push((s, i));
            if unit.is_preview {
                object_ranges.push(s..e);
            } else if unit.break_all {
                if let Some(last) = break_all.last_mut()
                    && last.end == s
                {
                    last.end = e;
                } else {
                    break_all.push(s..e);
                }
            }
        }
        let units = pumice_core::wrap::grapheme_units(&joined, &break_all, &object_ranges);
        if units.is_empty() {
            return Vec::new();
        }
        let mut break_items: Vec<pumice_core::wrap::BreakItem> = Vec::with_capacity(units.len());
        let mut unit_sources: Vec<(usize, bool)> = Vec::with_capacity(units.len());
        let mut cursor = 0usize;
        for u in &units {
            while cursor + 1 < byte_to_unit.len() && byte_to_unit[cursor + 1].0 <= u.byte_range.start
            {
                cursor += 1;
            }
            let first_pending_ix = byte_to_unit[cursor].1;
            let mut adv = 0.0_f32;
            let mut p = cursor;
            while p < byte_to_unit.len() && byte_to_unit[p].0 < u.byte_range.end {
                adv += f32::from(self.pending[byte_to_unit[p].1].advance);
                p += 1;
            }
            let first_pending = &self.pending[first_pending_ix];
            break_items.push(pumice_core::wrap::BreakItem::new(
                adv,
                u.legal_break_before,
                u.is_whitespace,
            ));
            unit_sources.push((first_pending.source, first_pending.is_preview));
        }

        let max_w = f32::from(self.width).max(0.0);
        let mut out = Vec::new();
        let mut line_start = 0usize;
        while line_start < break_items.len() {
            let line_end = pumice_core::wrap::choose_break_index(&break_items, line_start, max_w);
            if line_start > 0 {
                let (src, is_preview) = unit_sources[line_start];
                if !is_preview {
                    out.push(src);
                }
            }
            line_start = line_end;
        }
        out
    }

    fn flush_line_breaks(&mut self) {
        let computed = self.compute_breaks_for_pending();
        for at in computed {
            if self.breaks.last().is_some_and(|&last| at > last) {
                self.breaks.push(at);
            }
        }
        self.pending.clear();
    }

    pub fn finish(mut self, end: usize) -> Vec<usize> {
        self.flush_line_breaks();
        self.breaks.retain(|&at| at < end);
        if self.breaks.last().is_some_and(|&last| end > last) {
            self.breaks.push(end);
        }
        self.breaks
    }
}

#[cfg(test)]
mod tests {
    use pumice_core::{Markdown, ROW_CHUNK_BYTES, Rows, Selection};

    use super::*;
    use crate::features::editor::layout::RenderMode;
    use crate::ui::theme::{self, EditorScale};

    fn test_wrap(doc: &Document, md: &Markdown, width: f32) -> PictureWrap {
        let text = doc.slice(0..doc.line_end(0));
        let picture = &md.pictures[0];
        let mut builder = PictureWrapBuilder::new(0, px(width));
        let rows = Rows::new(doc);
        for row in 0..rows.first(1).min(rows.count(doc)) {
            let span = rows.range(doc, row).1;
            let projection = Projection::new(
                &text[span.clone()],
                span.start,
                Some(md),
                &[picture.range.clone()],
                None,
                RenderMode::Live,
                false,
                &[],
                None,
                None,
                None,
                &theme::light(),
                EditorScale::default(),
                &[],
                None,
            );
            // 用确定的字形宽度验证排版边界，测试无需创建原生窗口。
            let mut x = px(0.);
            builder.add_positions(
                doc,
                &projection,
                0,
                &projection.display,
                false,
                px(if row == 0 && !picture.block { 16. } else { 0. }),
                px(0.),
                |_| {
                    x += px(7.);
                    x
                },
            );
        }
        let breaks = builder.finish(text.len());
        PictureWrap {
            key: PictureWrapKey::default(),
            text,
            breaks,
        }
    }

    #[test]
    fn picture_source_wraps_without_breaking_at_byte_pages() {
        let data = "+/+A".repeat(ROW_CHUNK_BYTES + 256);
        for text in [
            format!(
                "<img src=\"data:image/png;base64,{data}\" alt=\"中e\u{301}&amp;\" style=\"zoom:75%;\" />"
            ),
            format!(
                "前缀 [![中e\u{301}&amp;](data:image/png;base64,{data})](https://example.com) 行尾"
            ),
        ] {
            let mut doc = Document::new(&text);
            let md = Markdown::parse(&text);
            let small = test_wrap(&doc, &md, 127.);
            let large = test_wrap(&doc, &md, 243.);
            assert!(small.breaks.len() > large.breaks.len());
            assert!(small.breaks[1] < large.breaks[1]);
            assert!(!small.breaks.contains(&(text.find('\u{301}').unwrap())));
            assert!(small.breaks.iter().all(|&at| text.is_char_boundary(at)));

            let rows = Rows::new(&doc);
            let all: Vec<_> = (0..rows.count(&doc))
                .flat_map(|row| small.spans_in(rows.range(&doc, row).1))
                .collect();
            assert!(
                all.iter()
                    .cloned()
                    .eq(small.breaks.windows(2).map(|pair| pair[0]..pair[1]))
            );
            let preview_rows = all.iter().filter(|span| {
                super::super::picture::preview_belongs_to_span(&md.pictures[0].range, span, true)
            });
            assert_eq!(preview_rows.count(), 1);
            let stitched: String = all.into_iter().map(|span| &text[span]).collect();
            assert_eq!(stitched, text);

            for seam in [ROW_CHUNK_BYTES, ROW_CHUNK_BYTES * 4] {
                let start = small.caret_row_start(seam).unwrap();
                assert!(start < seam);
                assert!(
                    small
                        .spans_in(0..seam)
                        .any(|span| span.start == start && span.end > seam)
                );
                let next = small.adjacent_span(seam, true).unwrap();
                assert_eq!(small.adjacent_span(next.start, false).unwrap().start, start);
                for selection in [
                    Selection {
                        anchor: start,
                        head: next.end,
                    },
                    Selection {
                        anchor: next.end,
                        head: start,
                    },
                ] {
                    assert_eq!(doc.slice(selection.range()), text[selection.range()]);
                }
            }
            let offset = small.caret_row_start(ROW_CHUNK_BYTES).unwrap();
            doc.edit(
                offset..offset,
                "中",
                Selection::caret(offset),
                Selection::caret(offset + 3),
            );
            assert_eq!(doc.undo(), Some(Selection::caret(offset)));
            assert_eq!(doc.slice(0..doc.len()), text);
        }
    }

    #[test]
    fn picture_wrap_keeps_fullwidth_closing_paren_and_colon_together() {
        let text = "测试滚动轮）：![alt](https://example.com/a/b/c.png)";
        let doc = Document::new(text);
        let md = Markdown::parse(text);
        let pic = &md.pictures[0];
        let mut builder = PictureWrapBuilder::new(0, px(84.));
        let proj_before = Projection::new(
            &text[..pic.range.start],
            0,
            Some(&md),
            &[pic.range.clone()],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme::light(),
            EditorScale::default(),
            &[],
            None,
        );
        let mut x = px(0.);
        builder.add_positions(
            &doc,
            &proj_before,
            0,
            &proj_before.display,
            true,
            px(0.),
            px(0.),
            |_| {
                x += px(14.);
                x
            },
        );
        let proj_pic = Projection::new(
            &text[pic.range.clone()],
            pic.range.start,
            Some(&md),
            &[pic.range.clone()],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme::light(),
            EditorScale::default(),
            &[],
            None,
        );
        let mut x2 = px(0.);
        builder.add_positions(
            &doc,
            &proj_pic,
            0,
            &proj_pic.display,
            false,
            px(0.),
            px(0.),
            |_| {
                x2 += px(7.);
                x2
            },
        );
        let breaks = builder.finish(text.len());
        let first_line = &text[breaks[0]..breaks[1]];
        assert_eq!(first_line, "测试滚动");
        assert!(text[breaks[1]..].starts_with("轮）："));
    }
}
