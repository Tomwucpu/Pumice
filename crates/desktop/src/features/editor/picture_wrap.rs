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

pub(super) struct PictureWrapBuilder {
    breaks: Vec<usize>,
    width: Pixels,
    used: Pixels,
}

impl PictureWrapBuilder {
    pub fn new(start: usize, width: Pixels) -> Self {
        Self {
            breaks: vec![start],
            width,
            used: px(0.),
        }
    }

    fn break_at(&mut self, start: usize) {
        if self.breaks.last().is_some_and(|&last| start > last) {
            self.breaks.push(start);
            self.used = px(0.);
        }
    }

    fn add_text(&mut self, start: usize, advance: Pixels) {
        if self.used > px(0.) && self.used + advance > self.width {
            self.break_at(start);
        }
        self.used += advance;
    }

    pub fn add_preview(&mut self, width: Pixels) {
        // 预览随前一个源码区间渲染，空间不足时由行内容器另起一行。
        if self.used + width > self.width {
            self.used = px(0.);
        }
        self.used += width;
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
                    self.add_text(
                        projection.source_index(chunk.display_range.start),
                        left + chunk.x_end - chunk.x_start + trailing,
                    );
                }
                right = chunk.x_end;
            }
            if next_break.next_if_eq(&&sub.display_range.end).is_some() {
                // 硬换行由投影绘制，接续的文字从可用宽度起点重新计算。
                self.used = px(0.);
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
        let mut characters = Vec::new();
        let mut previous_x = px(0.);
        let mut next_grapheme = 0;
        for (index, ch) in text.char_indices() {
            let source = projection.source_index(display_start + index);
            let end = index + ch.len_utf8();
            let x = x_after(end);
            let advance = (x - previous_x).max(px(0.));
            previous_x = x;
            if let Some((last, _, width)) = characters.last_mut()
                && (source == *last || source < next_grapheme)
            {
                *width += advance;
                continue;
            }
            // ASCII 载荷走字节快路径，Unicode 替代文本的组合字符共用同一个折行单元。
            next_grapheme = if ch.is_ascii() && text.as_bytes().get(end).is_none_or(u8::is_ascii) {
                source + 1
            } else {
                doc.grapheme(source, true)
            };
            characters.push((source, ch.is_whitespace(), advance));
        }
        if let Some(first) = characters.first_mut() {
            first.2 += leading;
        }
        if let Some(last) = characters.last_mut() {
            last.2 += trailing;
        }
        if keep_words {
            for word in characters.chunk_by(|a, b| a.1 == b.1) {
                let width = word.iter().fold(px(0.), |width, unit| width + unit.2);
                if width <= self.width {
                    self.add_text(word[0].0, width);
                } else {
                    for &(source, _, advance) in word {
                        self.add_text(source, advance);
                    }
                }
            }
        } else {
            for (source, _, advance) in characters {
                self.add_text(source, advance);
            }
        }
    }

    pub fn finish(mut self, end: usize) -> Vec<usize> {
        self.break_at(end);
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
}
