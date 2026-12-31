//! 行内投影系统：Markdown 样式着色、定界符揭示/隐藏、混排缩放与单元格高亮适配。

use std::ops::Range;

use gpui::*;
use pumice_core::{
    HardBreakKind, HighlightToken, Markdown, RubySegment, Style as MarkdownStyle, TokenKind,
};

use super::{layout::RenderMode, math_render::FormulaImage};
use crate::ui::{
    inline_code::{self, VerticalBounds},
    theme::{EditorScale, Theme, fade, metrics},
};

/// 实时模式空格、换行与首行缩进投影选项。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ProjectionOptions {
    pub show_br_tags: bool,
    pub collapse_whitespace: bool,
    pub merge_soft_breaks: bool,
    pub first_line_indent: Pixels,
    /// 当前折叠光标偏移（若落在某段连续空格内，保持该段空格展开以便编辑）。
    pub active_caret: Option<usize>,
    /// 为 `true` 时，折叠态图片回退显示其 `alt` 文本（供 `[TOC]` 卡片使用）。
    pub picture_alt_fallback: bool,
    /// 为 `true` 时，折叠态图片输出原子占位符供表格单元格内嵌渲染（对标 Typora）。
    pub table_picture_placeholders: bool,
    /// 制表符 `\t` 展开宽度（对齐 `code_indent_size`，默认 4 列）。
    pub tab_size: u8,
}

impl Default for ProjectionOptions {
    fn default() -> Self {
        Self {
            show_br_tags: false,
            collapse_whitespace: false,
            merge_soft_breaks: false,
            first_line_indent: px(0.),
            active_caret: None,
            picture_alt_fallback: false,
            table_picture_placeholders: false,
            tab_size: 4,
        }
    }
}

fn is_emoji_extend(ch: char) -> bool {
    matches!(ch, '\u{FE0F}' | '\u{20E3}' | '\u{1F3FB}'..='\u{1F3FF}')
}

fn is_keycap_base(ch: char) -> bool {
    ch.is_ascii_digit() || matches!(ch, '#' | '*')
}

/// 识别需强制使用 `EMOJI_FONT` 的按键序列与 VS16（`U+FE0F`）序列，
/// 避免 Windows 上 `Segoe UI Variable Text` 用自带的黑白轮廓字形抢占渲染。
/// 遇到 ZWJ（`U+200D`）连字时向前后扩展至整段序列，防止切分 `TextRun` 拆断连字。
fn emoji_presentation_spans(text: &str) -> Vec<Range<usize>> {
    if !text.contains('\u{FE0F}') && !text.contains('\u{20E3}') {
        return Vec::new();
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut spans: Vec<Range<usize>> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let (_, ch) = chars[i];
        let keycap_len = if is_keycap_base(ch) {
            match (
                chars.get(i + 1).map(|c| c.1),
                chars.get(i + 2).map(|c| c.1),
            ) {
                (Some('\u{FE0F}'), Some('\u{20E3}')) => Some(3),
                (Some('\u{20E3}'), _) => Some(2),
                _ => None,
            }
        } else {
            None
        };
        let is_vs16 = keycap_len.is_none()
            && !ch.is_ascii_alphanumeric()
            && !ch.is_whitespace()
            && !ch.is_control()
            && !is_cjk_char(ch)
            && ch != '\u{FE0F}'
            && ch != '\u{200D}'
            && chars.get(i + 1).is_some_and(|c| c.1 == '\u{FE0F}');
        if let Some(len) = keycap_len.or(is_vs16.then_some(2)) {
            let mut s = i;
            let mut e = i + len;
            loop {
                while e < chars.len() && is_emoji_extend(chars[e].1) {
                    e += 1;
                }
                if chars.get(e).is_some_and(|c| c.1 == '\u{200D}') && e + 1 < chars.len() {
                    e += 2;
                    continue;
                }
                break;
            }
            while s >= 2 && chars[s - 1].1 == '\u{200D}' {
                s -= 2;
                while s > 0 && is_emoji_extend(chars[s].1) {
                    s -= 1;
                }
            }
            let byte_start = chars[s].0;
            let byte_end = chars.get(e).map_or(text.len(), |c| c.0);
            if let Some(last) = spans.last_mut()
                && byte_start <= last.end
            {
                last.end = last.end.max(byte_end);
            } else {
                spans.push(byte_start..byte_end);
            }
            i = e;
            continue;
        }
        i += 1;
    }
    spans
}

fn apply_emoji_font_runs(
    display: &str,
    runs: &mut Vec<TextRun>,
    run_scales: &mut Vec<RunScale>,
) {
    let spans = emoji_presentation_spans(display);
    if spans.is_empty() {
        return;
    }
    let old_runs = std::mem::take(runs);
    let old_scales = std::mem::take(run_scales);
    let mut offset = 0usize;
    let mut span_ix = 0usize;
    for (run, scale) in old_runs
        .into_iter()
        .zip(old_scales.into_iter().chain(std::iter::repeat(RunScale::NORMAL)))
    {
        let r_start = offset;
        let r_end = offset + run.len;
        offset = r_end;
        if run.len == 0 {
            runs.push(run);
            run_scales.push(scale);
            continue;
        }
        while span_ix < spans.len() && spans[span_ix].end <= r_start {
            span_ix += 1;
        }
        let mut cursor = r_start;
        let mut idx = span_ix;
        while idx < spans.len() && spans[idx].start < r_end {
            let em = &spans[idx];
            let s = em.start.max(cursor);
            let e = em.end.min(r_end);
            if cursor < s {
                let mut plain = run.clone();
                plain.len = s - cursor;
                runs.push(plain);
                run_scales.push(scale);
            }
            if s < e {
                let mut emoji_run = run.clone();
                emoji_run.len = e - s;
                emoji_run.font.family = metrics::EMOJI_FONT.into();
                emoji_run.font.weight = FontWeight::NORMAL;
                emoji_run.font.style = FontStyle::Normal;
                runs.push(emoji_run);
                run_scales.push(scale);
            }
            cursor = e;
            if em.end <= r_end {
                idx += 1;
            } else {
                break;
            }
        }
        if cursor < r_end {
            let mut tail = run;
            tail.len = r_end - cursor;
            runs.push(tail);
            run_scales.push(scale);
        }
    }
}

fn display_char_width(ch: char) -> usize {
    if is_cjk_char(ch) { 2 } else { 1 }
}

fn display_text_cols(text: &str) -> usize {
    text.chars().map(display_char_width).sum()
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3000..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2FA1F
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RunScale {
    pub scale: f32,
    pub y_shift: f32,
}

impl RunScale {
    pub const NORMAL: Self = Self {
        scale: 1.0,
        y_shift: 0.0,
    };

    const INLINE_CODE: Self = Self {
        scale: metrics::INLINE_CODE_SCALE,
        y_shift: 0.0,
    };
}

#[derive(Clone)]
struct ProjectedRange {
    source: Range<usize>,
    display: Range<usize>,
    collapsed_replacement: bool,
    /// 展开实体的解码预览占用的显示字节数，源码光标从其后开始。
    preview_len: usize,
    /// 由源码 `\t` 展开为空格的区间，源码选区空格圆点需跳过。
    is_tab: bool,
}

/// 表格单元格内嵌图片的元数据（支持折叠态原子占位与展开态下方预览）。
#[derive(Clone, Debug)]
pub(crate) struct InlinePictureMeta {
    pub pic_range: Range<usize>,
    pub alt_range: Option<Range<usize>>,
    pub target: String,
    pub alt: String,
    pub sizing: pumice_core::PictureSizing,
    pub probed_size: Option<(u32, u32)>,
    pub zoom_scale: f32,
    pub is_pending: bool,
    pub is_source_only: bool,
    pub is_failed: bool,
    pub in_link: bool,
}

#[derive(Clone)]
pub struct Projection {
    pub(crate) source_start: usize,
    pub(crate) source_end: usize,
    ranges: Vec<ProjectedRange>,
    code_spans: Vec<Range<usize>>,
    pub(crate) key_spans: Vec<Range<usize>>,
    pub(crate) footnote_spans: Vec<Range<usize>>,
    /// 引用链接/脚注定义失焦态标签显示字节区间（排版层添加左右留白）。
    pub(crate) def_label_spans: Vec<Range<usize>>,
    /// `<abbr>` 虚线下划线显示字节区间。
    pub(crate) abbr_spans: Vec<Range<usize>>,
    /// 折叠态 `<ruby>` 注音片段（显示字节区间与基字/注音分段）。
    pub(crate) ruby_spans: Vec<(Range<usize>, Vec<RubySegment>)>,
    bg_pill_spans: Vec<(Range<usize>, Hsla)>,
    source_bg_spans: Vec<(Range<usize>, Hsla)>,
    pub(crate) hit_spans: Vec<Range<usize>>,
    pub(crate) display: SharedString,
    pub(crate) runs: Vec<TextRun>,
    pub(super) run_scales: Vec<RunScale>,
    pub(super) formulas: Vec<(Range<usize>, FormulaImage)>,
    /// 表格折叠态内嵌图片槽位：`(display_range, source_range, meta)`。
    pub(crate) inline_pictures: Vec<(Range<usize>, Range<usize>, Option<InlinePictureMeta>)>,
    /// 表格展开态图片预览列表（在源码下方保留预览）。
    pub(crate) revealed_pictures: Vec<InlinePictureMeta>,
    /// 表格内未就绪（加载中/失败）图片的源码前置图标槽位：`(display_range, meta)`。
    pub(crate) source_picture_icons: Vec<(Range<usize>, InlinePictureMeta)>,
    pub(crate) collapsed_emojis: Vec<(Range<usize>, Range<usize>)>,
    /// 必须强制换行的显示字节偏移（已排序；连续 `<br><br>` 可出现重复偏移）。
    pub(crate) hard_breaks: Vec<usize>,
    /// 与 `hard_breaks` 一一对应的源码字节区间（`<br>` / `<br/>` / `<br />` 或硬换行 `\n`）。
    pub(crate) hard_break_sources: Vec<Range<usize>>,
    /// 空格硬换行的源码行末位置，用于定位箭头和换行前的光标。
    pub(crate) space_hard_break_ends: Vec<usize>,
    /// 首个视觉折行的水平缩进（`2em` 首行缩进）。
    pub(crate) first_line_indent: Pixels,
    /// 对标 Typora Live CSS `.md-url` / 链接内容 / 展开图片语法的 `word-break: break-all` 显示字节区间。
    pub(crate) break_all_ranges: Vec<Range<usize>>,
    pub(crate) font_size: Pixels,
    pub(crate) line_height: Pixels,
    code_padding_y: Pixels,
}

/// 表格单元格富文本塑形结果的帧间缓存键（仅针对不含动态公式/图片/Ruby 的纯文本与行内样式格）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RichShapeCacheKey {
    pub hash: u64,
    pub display_len: usize,
    pub width_bits: u32,
    pub scale_bits: u32,
}

fn hash_hsla(hasher: &mut impl std::hash::Hasher, color: Hsla) {
    use std::hash::Hash as _;
    color.h.to_bits().hash(hasher);
    color.s.to_bits().hash(hasher);
    color.l.to_bits().hash(hasher);
    color.a.to_bits().hash(hasher);
}

impl Projection {
    /// 生成单元格富文本塑形缓存键；包含公式、图片或 Ruby 注音时返回 `None` 以避免异步媒体陈旧。
    pub(crate) fn rich_shape_cache_key(
        &self,
        text_width: Pixels,
        scale_factor: f32,
    ) -> Option<RichShapeCacheKey> {
        if !self.formulas.is_empty()
            || !self.inline_pictures.is_empty()
            || !self.source_picture_icons.is_empty()
            || !self.ruby_spans.is_empty()
        {
            return None;
        }
        use std::hash::{DefaultHasher, Hash as _, Hasher as _};
        let mut h = DefaultHasher::new();
        self.display.as_ref().hash(&mut h);
        f32::from(self.font_size).to_bits().hash(&mut h);
        f32::from(self.line_height).to_bits().hash(&mut h);
        f32::from(self.first_line_indent).to_bits().hash(&mut h);
        f32::from(self.code_padding_y).to_bits().hash(&mut h);
        let width_bits = f32::from(text_width).to_bits();
        let scale_bits = scale_factor.to_bits();
        width_bits.hash(&mut h);
        scale_bits.hash(&mut h);
        self.runs.len().hash(&mut h);
        for run in &self.runs {
            run.len.hash(&mut h);
            run.font.family.as_ref().hash(&mut h);
            run.font.weight.0.to_bits().hash(&mut h);
            run.font.style.hash(&mut h);
            hash_hsla(&mut h, run.color);
            run.background_color.is_some().hash(&mut h);
            if let Some(bg) = run.background_color {
                hash_hsla(&mut h, bg);
            }
            if let Some(ul) = &run.underline {
                true.hash(&mut h);
                f32::from(ul.thickness).to_bits().hash(&mut h);
                ul.wavy.hash(&mut h);
                if let Some(c) = ul.color {
                    hash_hsla(&mut h, c);
                }
            } else {
                false.hash(&mut h);
            }
            if let Some(st) = &run.strikethrough {
                true.hash(&mut h);
                f32::from(st.thickness).to_bits().hash(&mut h);
                if let Some(c) = st.color {
                    hash_hsla(&mut h, c);
                }
            } else {
                false.hash(&mut h);
            }
        }
        self.run_scales.len().hash(&mut h);
        for rs in &self.run_scales {
            rs.scale.to_bits().hash(&mut h);
            rs.y_shift.to_bits().hash(&mut h);
        }
        self.code_spans.hash(&mut h);
        self.key_spans.hash(&mut h);
        self.footnote_spans.hash(&mut h);
        self.def_label_spans.hash(&mut h);
        self.bg_pill_spans.len().hash(&mut h);
        for (span, color) in &self.bg_pill_spans {
            span.hash(&mut h);
            hash_hsla(&mut h, *color);
        }
        self.hard_breaks.hash(&mut h);
        self.break_all_ranges.hash(&mut h);
        Some(RichShapeCacheKey {
            hash: h.finish(),
            display_len: self.display.len(),
            width_bits,
            scale_bits,
        })
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        raw: &str,
        start: usize,
        syntax: Option<&Markdown>,
        revealed: &[Range<usize>],
        marked: Option<&Range<usize>>,
        mode: RenderMode,
        in_code: bool,
        code_tokens: &[HighlightToken],
        task_hide: Option<&Range<usize>>,
        list_indent_hide: Option<&Range<usize>>,
        task_strike_from: Option<usize>,
        theme: &Theme,
        scale: EditorScale,
        hits: &[Range<usize>],
        current: Option<&Range<usize>>,
    ) -> Self {
        Self::new_with_options(
            raw,
            start,
            syntax,
            revealed,
            marked,
            mode,
            in_code,
            code_tokens,
            task_hide,
            list_indent_hide,
            task_strike_from,
            theme,
            scale,
            hits,
            current,
            ProjectionOptions::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_with_options(
        raw: &str,
        start: usize,
        syntax: Option<&Markdown>,
        revealed: &[Range<usize>],
        marked: Option<&Range<usize>>,
        mode: RenderMode,
        in_code: bool,
        code_tokens: &[HighlightToken],
        task_hide: Option<&Range<usize>>,
        list_indent_hide: Option<&Range<usize>>,
        task_strike_from: Option<usize>,
        theme: &Theme,
        scale: EditorScale,
        hits: &[Range<usize>],
        current: Option<&Range<usize>>,
        proj_opts: ProjectionOptions,
    ) -> Self {
        let source = mode.is_source();
        let span = start..start + raw.len();
        let styles: Vec<_> = syntax
            .into_iter()
            .flat_map(|syntax| syntax.styles_in(span.clone()))
            .filter(|style| style.range.end > start)
            .collect();
        let marks: Vec<_> = syntax
            .into_iter()
            .flat_map(|syntax| syntax.markers_in(span.clone()))
            .filter(|mark| mark.token.end > start)
            .collect();
        let revealed_pics: Vec<_> = (!source && !in_code)
            .then(|| {
                syntax.into_iter().flat_map(|syntax| {
                    syntax
                        .pictures_in(span.clone())
                        .filter(|picture| revealed.contains(&picture.range))
                        .map(|picture| {
                            let linked = !picture.block
                                && syntax.links_enclosing(&picture.range).next().is_some();
                            (picture, linked)
                        })
                })
            })
            .into_iter()
            .flatten()
            .collect();
        let collapsed_pics: Vec<_> = (proj_opts.picture_alt_fallback && !source && !in_code)
            .then(|| {
                syntax.into_iter().flat_map(|syntax| {
                    syntax.pictures_in(span.clone()).filter(|picture| {
                        !revealed.contains(&picture.range) && !picture.alt.is_empty()
                    })
                })
            })
            .into_iter()
            .flatten()
            .collect();
        let collapsed_table_pics: Vec<_> =
            (proj_opts.table_picture_placeholders && !source && !in_code)
                .then(|| {
                    syntax.into_iter().flat_map(|syntax| {
                        syntax
                            .pictures_in(span.clone())
                            .filter(|picture| !revealed.contains(&picture.range))
                    })
                })
                .into_iter()
                .flatten()
                .collect();
        let hidden: Vec<_> = marks
            .iter()
            .copied()
            .filter(|mark| {
                mode.show_markers()
                    && mark.hard_break != Some(HardBreakKind::Spaces)
                    && !revealed_pics.iter().any(|(picture, _)| {
                        picture.range.start <= mark.token.start
                            && mark.token.end <= picture.range.end
                    })
                    && !collapsed_pics.iter().any(|picture| {
                        picture.range.start <= mark.token.start
                            && mark.token.end <= picture.range.end
                    })
                    && !collapsed_table_pics.iter().any(|picture| {
                        picture.range.start <= mark.token.start
                            && mark.token.end <= picture.range.end
                    })
                    && !syntax.is_some_and(|m| {
                        m.empty_pairs
                            .iter()
                            .any(|r| r.start <= mark.token.start && mark.token.end <= r.end)
                    })
                    && !revealed.contains(&mark.owner)
                    && !(mark.block && revealed.contains(&mark.token))
            })
            .collect();
        let links: Vec<_> = syntax
            .into_iter()
            .flat_map(|syntax| {
                let idx = syntax.links.partition_point(|link| link.range.end <= start);
                syntax.links[idx..]
                    .iter()
                    .take_while(|link| link.range.start < span.end)
            })
            .filter(|link| link.range.start < span.end && span.start < link.range.end)
            .collect();
        let link_marks: Vec<_> = marks
            .iter()
            .copied()
            .filter(|mark| links.iter().any(|link| link.range == mark.owner))
            .collect();
        // 对标 Typora：带图片的链接展开时，尾部 URL 高亮并保留下划线，外层括号弱化。
        let linked_pic_url_ranges: Vec<_> = (!source && !in_code)
            .then(|| {
                syntax.into_iter().flat_map(|syntax| {
                    links.iter().filter_map(|link| {
                        let url = link.destination.as_ref()?;
                        (url.start < span.end
                            && start < url.end
                            && revealed.contains(&link.range)
                            && syntax.pictures_in(link.range.clone()).any(|picture| {
                                !picture.block
                                    && link.range.start <= picture.range.start
                                    && picture.range.end <= link.range.end
                            }))
                            .then_some(url)
                    })
                })
            })
            .into_iter()
            .flatten()
            .collect();
        let replacements: Vec<&pumice_core::Replacement> = syntax
            .into_iter()
            .flat_map(|syntax| {
                let idx = syntax
                    .replacements
                    .partition_point(|item| item.range.end <= start);
                syntax.replacements[idx..]
                    .iter()
                    .take_while(|item| item.range.start < span.end)
            })
            .filter(|item| item.range.end > start && item.range.start < span.end)
            .collect();
        let emojis: Vec<&pumice_core::EmojiSpan> = syntax
            .into_iter()
            .flat_map(|syntax| {
                let idx = syntax.emojis.partition_point(|emoji| emoji.range.end <= start);
                syntax.emojis[idx..]
                    .iter()
                    .take_while(|emoji| emoji.range.start < span.end)
            })
            .filter(|emoji| emoji.range.end > start && emoji.range.start < span.end)
            .collect();
        let pending_fences: Vec<&pumice_core::PendingFence> = syntax
            .into_iter()
            .flat_map(|syntax| {
                let idx = syntax
                    .pending_fences
                    .partition_point(|pf| pf.line.end <= start);
                syntax.pending_fences[idx..]
                    .iter()
                    .take_while(|pf| pf.line.start < span.end)
            })
            .filter(|pf| pf.line.end > start && pf.line.start < span.end)
            .collect();
        let inline_maths: Vec<&pumice_core::MathSpan> = (!source && !in_code)
            .then(|| {
                syntax.into_iter().flat_map(|syntax| {
                    let idx = syntax.math.partition_point(|m| m.range.end <= start);
                    syntax.math[idx..]
                        .iter()
                        .take_while(|m| m.range.start < span.end)
                        .filter(|m| {
                            m.kind == pumice_core::MathKind::Inline
                                && m.range.end > start
                                && m.range.start < span.end
                        })
                })
            })
            .into_iter()
            .flatten()
            .collect();
        let footnote_def = (!source && !in_code)
            .then(|| syntax.and_then(|s| s.footnote_def_at(start)))
            .flatten();
        let in_footnote_body = (!source && !in_code && footnote_def.is_none())
            .then(|| syntax.is_some_and(|s| s.in_footnote_def_block(start)))
            .unwrap_or(false);
        let link_def = (!source && !in_code && footnote_def.is_none() && !in_footnote_body)
            .then(|| syntax.and_then(|s| s.link_def_on_line(span.start, span.end)))
            .flatten();
        let rubies: Vec<&pumice_core::RubySpan> = (!source && !in_code)
            .then(|| {
                syntax.into_iter().flat_map(|s| {
                    let idx = s.rubies.partition_point(|r| r.range.end <= start);
                    s.rubies[idx..]
                        .iter()
                        .take_while(|r| r.range.start < span.end)
                        .filter(|r| r.range.end <= span.end)
                })
            })
            .into_iter()
            .flatten()
            .collect();
        let fence_line = syntax.is_some_and(|syntax| {
            syntax.code_block_at(start).is_some_and(|block| {
                block.open_line.start == start
                    || block.close_line.as_ref().is_some_and(|c| c.start == start)
            }) || syntax
                .pending_fence_at(start)
                .is_some_and(|pf| pf.line.start == start)
        });
        let mut points = vec![span.start, span.end];
        for range in styles
            .iter()
            .map(|style| &style.range)
            .chain(hidden.iter().map(|mark| &mark.token))
            .chain(hits.iter())
            .chain(marked)
            .chain(task_hide)
            .chain(list_indent_hide)
        {
            points.push(range.start.clamp(span.start, span.end));
            points.push(range.end.clamp(span.start, span.end));
        }
        for mark in &marks {
            points.push(mark.token.start.clamp(span.start, span.end));
            points.push(mark.token.end.clamp(span.start, span.end));
        }
        for mark in &link_marks {
            points.push(mark.token.start.clamp(span.start, span.end));
            points.push(mark.token.end.clamp(span.start, span.end));
        }
        for url in &linked_pic_url_ranges {
            points.push(url.start.clamp(span.start, span.end));
            points.push(url.end.clamp(span.start, span.end));
        }
        for (pic, _) in &revealed_pics {
            points.push(pic.range.start.clamp(span.start, span.end));
            points.push(pic.range.end.clamp(span.start, span.end));
        }
        for pic in &collapsed_pics {
            points.push(pic.range.start.clamp(span.start, span.end));
            points.push(pic.range.end.clamp(span.start, span.end));
        }
        for pic in &collapsed_table_pics {
            points.push(pic.range.start.clamp(span.start, span.end));
            points.push(pic.range.end.clamp(span.start, span.end));
        }
        for item in &replacements {
            points.push(item.range.start.clamp(span.start, span.end));
            points.push(item.range.end.clamp(span.start, span.end));
            // 转义占用两个 ASCII 字节；单独切出反斜杠，以保留字面字符的正文颜色。
            if !source && !in_code && item.range.len() == 2 && revealed.contains(&item.range) {
                points.push((item.range.start + 1).clamp(span.start, span.end));
            }
        }
        for emoji in &emojis {
            points.push(emoji.range.start.clamp(span.start, span.end));
            points.push(emoji.range.end.clamp(span.start, span.end));
            if !source && revealed.contains(&emoji.range) {
                points.push((emoji.range.start + 1).clamp(span.start, span.end));
                points.push(emoji.range.end.saturating_sub(1).clamp(span.start, span.end));
            }
        }
        for pf in &pending_fences {
            points.push(pf.fence.start.clamp(span.start, span.end));
            points.push(pf.fence.end.clamp(span.start, span.end));
        }
        for math in &inline_maths {
            points.push(math.open.start.clamp(span.start, span.end));
            points.push(math.open.end.clamp(span.start, span.end));
            points.push(math.close.start.clamp(span.start, span.end));
            points.push(math.close.end.clamp(span.start, span.end));
        }
        if let Some(def) = footnote_def {
            for r in [&def.open, &def.label, &def.close, &def.content] {
                points.push(r.start.clamp(span.start, span.end));
                points.push(r.end.clamp(span.start, span.end));
            }
        }
        if let Some(def) = link_def {
            for r in [&def.open, &def.label, &def.close, &def.dest] {
                points.push(r.start.clamp(span.start, span.end));
                points.push(r.end.clamp(span.start, span.end));
            }
            if let Some(title) = &def.title {
                points.push(title.start.clamp(span.start, span.end));
                points.push(title.end.clamp(span.start, span.end));
            }
        }
        for ruby in &rubies {
            points.push(ruby.range.start.clamp(span.start, span.end));
            points.push(ruby.range.end.clamp(span.start, span.end));
        }
        if let Some(strike_from) = task_strike_from {
            points.push(strike_from.clamp(span.start, span.end));
        }
        for token in code_tokens {
            points.push((start + token.range.start).clamp(span.start, span.end));
            points.push((start + token.range.end).clamp(span.start, span.end));
        }

        // 制表符按单字节切分，便于逐个按当前显示列宽展开为空格，同时保留源码字节映射。
        if raw.as_bytes().contains(&b'\t') {
            for (i, &b) in raw.as_bytes().iter().enumerate() {
                if b == b'\t' {
                    points.push(start + i);
                    points.push(start + i + 1);
                }
            }
        }

        // 段内单换行合并：在每个 `\r\n` 或 `\n` 边界切分，便于区分软换行与硬换行。
        let mut newline_spans: Vec<Range<usize>> = Vec::new();
        if proj_opts.merge_soft_breaks && !source && !in_code {
            let bytes = raw.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'\n' {
                    let nl_start = if i > 0 && bytes[i - 1] == b'\r' {
                        start + i - 1
                    } else {
                        start + i
                    };
                    let nl_end = start + i + 1;
                    points.push(nl_start);
                    points.push(nl_end);
                    newline_spans.push(nl_start..nl_end);
                }
                i += 1;
            }
        }

        // 连续空格折叠：在普通正文区域将 2+ 个连续 ASCII 空格折叠为单个显示空格（跳过光标所在空白段与代码/公式等区间）。
        let mut collapsed_space_spans: Vec<Range<usize>> = Vec::new();
        if proj_opts.collapse_whitespace
            && !source
            && !in_code
            && footnote_def.is_none()
            && link_def.is_none()
        {
            let bytes = raw.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b' ' {
                    let run_start = i;
                    while i < bytes.len() && bytes[i] == b' ' {
                        i += 1;
                    }
                    let run_end = i;
                    if run_end - run_start >= 2 {
                        // 跳过行尾紧邻换行的空格（避免干扰两空格硬换行）。
                        let before_nl = matches!(bytes.get(run_end), Some(b'\r' | b'\n'));
                        let abs_start = start + run_start;
                        let abs_end = start + run_end;
                        let caret_inside = proj_opts
                            .active_caret
                            .is_some_and(|c| abs_start <= c && c <= abs_end);
                        let protected = before_nl
                            || caret_inside
                            || revealed_pics.iter().any(|(picture, _)| {
                                picture.range.start < abs_end && abs_start < picture.range.end
                            })
                            || styles.iter().any(|s| {
                                matches!(s.style, MarkdownStyle::Code | MarkdownStyle::Math)
                                    && s.range.start < abs_end
                                    && abs_start < s.range.end
                            })
                            || inline_maths
                                .iter()
                                .any(|m| m.range.start < abs_end && abs_start < m.range.end)
                            || emojis
                                .iter()
                                .any(|e| e.range.start < abs_end && abs_start < e.range.end)
                            || rubies
                                .iter()
                                .any(|r| r.range.start < abs_end && abs_start < r.range.end)
                            || replacements
                                .iter()
                                .any(|r| r.range.start < abs_end && abs_start < r.range.end)
                            || marks
                                .iter()
                                .any(|m| m.token.start < abs_end && abs_start < m.token.end);
                        if !protected {
                            points.push(abs_start);
                            points.push(abs_start + 1);
                            points.push(abs_end);
                            collapsed_space_spans.push((abs_start + 1)..abs_end);
                        }
                    }
                } else {
                    i += 1;
                }
            }
        }

        points.sort_unstable();
        points.dedup();
        let mut result = Self {
            source_start: start,
            source_end: span.end,
            ranges: Vec::new(),
            code_spans: Vec::new(),
            key_spans: Vec::new(),
            footnote_spans: Vec::new(),
            def_label_spans: Vec::new(),
            abbr_spans: Vec::new(),
            ruby_spans: Vec::new(),
            bg_pill_spans: Vec::new(),
            source_bg_spans: Vec::new(),
            hit_spans: Vec::new(),
            display: "".into(),
            runs: Vec::new(),
            run_scales: Vec::new(),
            formulas: Vec::new(),
            inline_pictures: Vec::new(),
            revealed_pictures: Vec::new(),
            source_picture_icons: Vec::new(),
            collapsed_emojis: Vec::new(),
            hard_breaks: Vec::new(),
            hard_break_sources: Vec::new(),
            space_hard_break_ends: marks
                .iter()
                .filter(|mark| {
                    !source && !in_code
                        && mark.hard_break == Some(HardBreakKind::Spaces)
                        && mark.token.end <= span.end
                })
                .map(|mark| mark.token.end)
                .collect(),
            first_line_indent: if !source && !in_code {
                proj_opts.first_line_indent
            } else {
                px(0.)
            },
            break_all_ranges: Vec::new(),
            font_size: px(scale.body_size()),
            line_height: px(scale.body_line()),
            code_padding_y: inline_code::padding_y(scale.text_scale),
        };
        let header = styles.iter().find_map(|style| match style.style {
            MarkdownStyle::Heading(level) => Some(level),
            _ => None,
        });
        if let Some(level) = header {
            let (size, line) = scale.heading(level);
            result.font_size = px(size);
            result.line_height = px(line);
        }
        // GPUI 按排版字号定位删除线，但线宽需要按标题与正文的字号比例设置。
        let strike_thickness = match header {
            Some(level) if !source => px(scale.heading(level).0 / scale.body_size()),
            _ => px(1.),
        };
        let alert_syntax = syntax.filter(|syntax| !source && !syntax.alerts.is_empty());
        // 实时模式代码卡片使用 0.9em 等宽字号；源码模式全篇保持统一等宽字号与行高（对标 Typora CodeMirror）。
        if in_code && !source {
            result.font_size = px(scale.code_font_size());
            result.line_height = px(scale.code_line_height());
        }
        let front_matter = styles
            .iter()
            .any(|style| matches!(style.style, MarkdownStyle::FrontMatter));
        if front_matter {
            result.font_size = px(13.6 * scale.text_scale);
            result.line_height = px(13.6 * 1.45 * scale.text_scale);
        }
        let alert_tag = (!source)
            .then(|| syntax.and_then(|s| s.alert_on_line(span.start, span.end)))
            .flatten()
            .map(|a| a.tag.clone());
        if alert_tag.is_some() {
            result.font_size = px(scale.body_size() * 0.9);
            result.line_height = px(scale.body_line() * 0.9);
        }
        if footnote_def.is_some() || in_footnote_body || link_def.is_some() {
            // 对齐 Typora `.footnotes`：`font-size: 0.9rem`。
            result.font_size = px(scale.footnote_size());
            result.line_height = px(scale.body_line() * 0.9);
        }
        let fn_focused = footnote_def.is_some_and(|def| revealed.contains(&def.range));
        let link_def_focused = link_def.is_some_and(|def| revealed.contains(&def.range));
        let tab_width = usize::from(proj_opts.tab_size.clamp(1, 8));
        const TAB_SPACES: &str = "        ";
        let mut display = String::new();
        let mut display_col = 0usize;
        let mut last_code_source: Option<Range<usize>> = None;
        let mut last_footnote_source: Option<Range<usize>> = None;
        let mut last_def_label_source: Option<Range<usize>> = None;
        let mut last_abbr_source: Option<Range<usize>> = None;
        let mut emitted_rubies: Vec<usize> = Vec::new();
        let mut emitted_pics: Vec<usize> = Vec::new();
        for pair in points.windows(2) {
            let range = pair[0]..pair[1];
            let revealed_pic = revealed_pics
                .iter()
                .find(|(pic, _)| pic.range.contains(&range.start));
            let collapsed_pic = collapsed_pics
                .iter()
                .copied()
                .find(|pic| pic.range.contains(&range.start));
            if let Some(pic) = collapsed_pic {
                if emitted_pics.contains(&pic.range.start) {
                    continue;
                }
                emitted_pics.push(pic.range.start);
            }
            // 表格折叠态图片：整段语法折叠为原子占位字符，由排版层按原图比例内嵌渲染。
            if let Some(pic) = collapsed_table_pics
                .iter()
                .copied()
                .find(|pic| pic.range.contains(&range.start))
            {
                if emitted_pics.contains(&pic.range.start) {
                    continue;
                }
                emitted_pics.push(pic.range.start);
                let d_start = display.len();
                let token = "\u{FFFC}";
                let d_end = d_start + token.len();
                display.push_str(token);
                let run = TextRun {
                    len: token.len(),
                    font: font(theme.font()),
                    color: theme.text.primary.into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                result
                    .inline_pictures
                    .push((d_start..d_end, pic.range.clone(), None));
                result.ranges.push(ProjectedRange {
                    source: pic.range.clone(),
                    display: d_start..d_end,
                    collapsed_replacement: true,
                    preview_len: 0,
                    is_tab: false,
                });
                result.runs.push(run);
                result.run_scales.push(RunScale::NORMAL);
                display_col += 1;
                last_code_source = None;
                last_footnote_source = None;
                last_def_label_source = None;
                last_abbr_source = None;
                continue;
            }
            // 折叠态 `<ruby>`：整个区间合并为一个原子注音片段，绕过单标签隐藏逻辑。
            if let Some(ruby) = rubies
                .iter()
                .find(|r| r.range.contains(&range.start) && !revealed.contains(&r.range))
            {
                if emitted_rubies.contains(&ruby.range.start) {
                    continue;
                }
                emitted_rubies.push(ruby.range.start);
                let d_start = display.len();
                let d_end = d_start + ruby.display_text.len();
                display.push_str(&ruby.display_text);
                let run = TextRun {
                    len: ruby.display_text.len(),
                    font: font(theme.font()),
                    color: theme.text.primary.into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                result.ruby_spans.push((d_start..d_end, ruby.segments.clone()));
                result.ranges.push(ProjectedRange {
                    source: ruby.range.clone(),
                    display: d_start..d_end,
                    collapsed_replacement: true,
                    preview_len: 0,
                    is_tab: false,
                });
                result.runs.push(run);
                result.run_scales.push(RunScale::NORMAL);
                display_col += display_text_cols(&ruby.display_text);
                last_code_source = None;
                last_footnote_source = None;
                last_def_label_source = None;
                last_abbr_source = None;
                continue;
            }
            if hidden.iter().any(|mark| mark.token.contains(&range.start)) {
                continue;
            }
            let Some(text) = raw.get(range.start - start..range.end - start) else {
                continue;
            };
            let task_done_content = task_strike_from.is_some_and(|from| range.start >= from);
            let base_color = if task_done_content {
                theme.text.muted
            } else if footnote_def.is_some() {
                if fn_focused {
                    theme.text.primary
                } else {
                    theme.text.secondary
                }
            } else if in_footnote_body {
                theme.text.secondary
            } else if link_def.is_some() {
                if link_def_focused {
                    theme.text.primary
                } else {
                    theme.text.secondary
                }
            } else {
                theme.text.primary
            };
            // 行尾硬换行空格按真实字节排版，光标和选区都能逐个经过。
            let hard_break_space = !source
                && marks.iter().any(|mark| {
                    mark.hard_break == Some(HardBreakKind::Spaces)
                        && mark.token.contains(&range.start)
                });
            let mut run = TextRun {
                len: text.len(),
                font: font(if source || in_code || hard_break_space {
                    theme.mono()
                } else {
                    theme.font()
                }),
                color: base_color.into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let mut display_text = collapsed_pic.map_or(text, |pic| pic.alt.as_str());
            let mut collapsed_emoji_source: Option<Range<usize>> = None;
            let mut emoji_delimiter = false;
            let mut collapsed_ws = false;
            let mut merged_nl_hard_break = false;
            let mut br_badge = false;
            let raw_br = (!source && !in_code && revealed_pic.is_none() && collapsed_pic.is_none())
                .then(|| {
                    replacements
                        .iter()
                        .copied()
                        .find(|item| item.line_break && item.range == range)
                })
                .flatten();
            let br_revealed = raw_br.is_some() && revealed.contains(&range);
            let br_collapsed = raw_br.is_some() && !br_revealed;
            let inline_replacement =
                (!source && !in_code && revealed_pic.is_none() && collapsed_pic.is_none())
                    .then(|| {
                        replacements.iter().copied().find(|item| {
                            !item.line_break
                                && item.range.start <= range.start
                                && range.end <= item.range.end
                        })
                    })
                    .flatten();
            let revealed_replacement =
                inline_replacement.filter(|item| revealed.contains(&item.range));
            let replacement = inline_replacement
                .filter(|item| revealed_replacement.is_none() && item.range == range);
            if newline_spans.contains(&range) {
                collapsed_ws = true;
                // 若换行前紧邻 `HardBreak` 块级标记（行尾两空格或 `\`），保持强制折行；否则合并软换行。
                let preceded_by_hard_break = marks.iter().any(|m| {
                    m.hard_break.is_some() && m.token.end == range.start && m.owner.end == range.end
                });
                if preceded_by_hard_break {
                    display_text = "";
                    merged_nl_hard_break = true;
                } else {
                    let prev_char = display.chars().next_back();
                    let next_char = raw
                        .get(range.end - start..)
                        .and_then(|s| s.chars().next());
                    if prev_char.is_some_and(is_cjk_char) && next_char.is_some_and(is_cjk_char) {
                        display_text = "";
                    } else {
                        display_text = " ";
                    }
                }
            } else if collapsed_space_spans
                .iter()
                .any(|s| s.start <= range.start && range.end <= s.end)
            {
                display_text = "";
                collapsed_ws = true;
            } else if br_collapsed {
                if proj_opts.show_br_tags {
                    display_text = "<br/>";
                    br_badge = true;
                    run.color = fade(theme.text.muted, 0.72).into();
                    run.font.family = theme.mono().into();
                    run.font.style = FontStyle::Normal;
                    run.underline = None;
                    run.strikethrough = None;
                    run.background_color = None;
                } else {
                    display_text = "";
                }
            } else if br_revealed {
                run.color = theme.text.muted.into();
                run.font.family = theme.mono().into();
                run.font.style = FontStyle::Normal;
                run.underline = None;
                run.strikethrough = None;
                run.background_color = None;
            } else if let Some(replacement) = replacement {
                display_text = replacement.text.as_str();
            } else if !source
                && revealed_pic.is_none()
                && collapsed_pic.is_none()
                && let Some(emoji) = emojis
                    .iter()
                    .find(|emoji| emoji.range == range && !revealed.contains(&emoji.range))
            {
                display_text = emoji.glyph;
                collapsed_emoji_source = Some(emoji.range.clone());
            } else if !source
                && emojis.iter().any(|emoji| {
                    revealed.contains(&emoji.range)
                        && (range == (emoji.range.start..emoji.range.start + 1)
                            || range == (emoji.range.end.saturating_sub(1)..emoji.range.end))
                })
            {
                emoji_delimiter = true;
            }
            if let Some(level) = header {
                run.font.weight = theme.heading_weight(level);
                if level >= 6 {
                    run.color = theme.heading_color(level).into();
                }
            }
            let mut inline_code_source: Option<Range<usize>> = None;
            let mut footnote_ref_source: Option<Range<usize>> = None;
            let mut def_label_source: Option<Range<usize>> = None;
            let mut explicit_color = false;
            let mut explicit_bg = false;
            let mut run_scale = if br_badge {
                RunScale {
                    scale: 0.85,
                    y_shift: 0.0,
                }
            } else {
                RunScale::NORMAL
            };
            // Alert 正文沿用段落色。嵌套引用以覆盖这段文字的最内层引用为准。
            let alert_body = alert_syntax.is_some_and(|syntax| {
                styles
                    .iter()
                    .filter(|style| {
                        style.style == MarkdownStyle::Quote && style.range.contains(&range.start)
                    })
                    .min_by_key(|style| style.range.len())
                    .is_some_and(|quote| syntax.alert_for_quote(quote.range.start).is_some())
            });
            if let Some(def) = footnote_def {
                if def.open.contains(&range.start) || def.close.contains(&range.start) {
                    run.color = theme.text.muted.into();
                    run.font.weight = FontWeight::NORMAL;
                } else if def.label.contains(&range.start) {
                    if !fn_focused {
                        run.font.weight = FontWeight::BOLD;
                        run.color = theme.text.secondary.into();
                        def_label_source = Some(def.label.clone());
                    } else {
                        run.font.weight = FontWeight::NORMAL;
                        run.color = theme.text.primary.into();
                    }
                }
            }
            if let Some(def) = link_def {
                if def.open.contains(&range.start) || def.close.contains(&range.start) {
                    run.color = theme.text.muted.into();
                    run.font.weight = FontWeight::NORMAL;
                } else if def.label.contains(&range.start) {
                    if !link_def_focused {
                        run.font.weight = FontWeight::BOLD;
                        run.color = theme.text.secondary.into();
                        def_label_source = Some(def.label.clone());
                    } else {
                        run.font.weight = FontWeight::NORMAL;
                        run.color = theme.text.primary.into();
                    }
                } else if def.dest.contains(&range.start) {
                    if !link_def_focused {
                        run.color = theme.text.secondary.into();
                        run.underline = Some(UnderlineStyle {
                            color: None,
                            thickness: px(1.),
                            wavy: false,
                        });
                    } else {
                        run.color = theme.text.primary.into();
                        run.underline = None;
                    }
                } else if def.title.as_ref().is_some_and(|t| t.contains(&range.start)) {
                    run.color = theme.text.muted.into();
                    run.font.style = FontStyle::Normal;
                } else {
                    run.color = theme.text.muted.into();
                }
            }
            let mut abbr_source: Option<Range<usize>> = None;
            let mut from_highlight_fg = false;
            let mut source_highlight_bg: Option<Hsla> = None;
            for style in styles
                .iter()
                .filter(|_| link_def.is_none())
                .filter(|style| style.range.contains(&range.start))
            {
                match style.style {
                    MarkdownStyle::Underline => {
                        run.underline = Some(UnderlineStyle {
                            thickness: px(if source { 1. } else { 1.5 }),
                            color: None,
                            wavy: false,
                        })
                    }
                    MarkdownStyle::HtmlTextColor(color) => {
                        explicit_color = true;
                        from_highlight_fg = false;
                        run.color = rgba(color).into();
                    }
                    MarkdownStyle::HtmlBackground(color) => {
                        explicit_bg = true;
                        run.background_color = Some(rgba(color).into());
                    }
                    MarkdownStyle::Keyboard => {
                        run.font.family = theme.mono().into();
                        if !source {
                            from_highlight_fg = false;
                            run.color = theme.markdown.kbd_fg.into();
                            run_scale = RunScale {
                                scale: metrics::KBD_SCALE,
                                y_shift: metrics::KBD_Y_SHIFT,
                            };
                        }
                    }
                    MarkdownStyle::Math => {
                        run.font.family = theme.mono().into();
                        run.background_color = Some(theme.markdown.inline_code_bg.into());
                    }
                    MarkdownStyle::Strong => run.font.weight = FontWeight::BOLD,
                    MarkdownStyle::Emphasis => run.font.style = FontStyle::Italic,
                    MarkdownStyle::Code => {
                        run.font.family = theme.mono().into();
                        if !source && !in_code {
                            inline_code_source = Some(style.range.clone());
                            if header.is_none() {
                                run_scale.scale = RunScale::INLINE_CODE.scale;
                            }
                        }
                    }
                    MarkdownStyle::Link => {
                        if !task_done_content {
                            from_highlight_fg = false;
                            run.color = theme.accent.primary.into();
                        }
                        // 显式下划线与链接叠加时，沿用显式线宽和链接的前景色。
                        if !source && run.underline.is_none() {
                            run.underline = Some(UnderlineStyle {
                                color: None,
                                thickness: px(1.),
                                wavy: false,
                            });
                        }
                    }
                    MarkdownStyle::Strike => {
                        run.strikethrough = Some(StrikethroughStyle {
                            color: None,
                            thickness: strike_thickness,
                        })
                    }
                    MarkdownStyle::Quote if !task_done_content && !alert_body => {
                        from_highlight_fg = false;
                        run.color = theme.text.secondary.into();
                    }
                    MarkdownStyle::Rule if !task_done_content => {
                        from_highlight_fg = false;
                        run.color = theme.text.secondary.into();
                    }
                    MarkdownStyle::Bullet => {}
                    MarkdownStyle::FrontMatter => {
                        from_highlight_fg = false;
                        run.font.family = theme.mono().into();
                        run.color = theme.text.metadata.into();
                    }
                    MarkdownStyle::Highlight => {
                        if source {
                            if !explicit_bg && !in_code {
                                source_highlight_bg = Some(theme.markdown.mark_source_bg.into());
                            }
                        } else {
                            if !explicit_bg {
                                run.background_color = Some(theme.markdown.mark_bg.into());
                            }
                            if !explicit_color && !task_done_content {
                                run.color = theme.markdown.mark_fg.into();
                                from_highlight_fg = true;
                            }
                        }
                    }
                    MarkdownStyle::Footnote => {
                        if !source && !in_code {
                            footnote_ref_source = Some(style.range.clone());
                            run_scale = RunScale {
                                scale: metrics::FOOTNOTE_REF_SCALE,
                                y_shift: metrics::FOOTNOTE_REF_Y_SHIFT,
                            };
                            if !task_done_content {
                                from_highlight_fg = false;
                                run.color = theme.markdown.footnote_fg.into();
                            }
                        }
                    }
                    MarkdownStyle::Superscript => {
                        if !source && !in_code {
                            run_scale = RunScale {
                                scale: metrics::SUP_SUB_SCALE,
                                y_shift: -0.35,
                            };
                        }
                    }
                    MarkdownStyle::Subscript => {
                        if !source && !in_code {
                            run_scale = RunScale {
                                scale: metrics::SUP_SUB_SCALE,
                                y_shift: 0.22,
                            };
                        }
                    }
                    MarkdownStyle::Small => {
                        if !source && !in_code {
                            run_scale = RunScale {
                                scale: 0.82,
                                y_shift: 0.0,
                            };
                        }
                    }
                    MarkdownStyle::Big => {
                        if !source && !in_code {
                            run_scale = RunScale {
                                scale: 1.18,
                                y_shift: 0.0,
                            };
                        }
                    }
                    MarkdownStyle::Abbr => {
                        if !source && !in_code {
                            abbr_source = Some(style.range.clone());
                        }
                    }
                    MarkdownStyle::Ruby => {}
                    MarkdownStyle::Quote | MarkdownStyle::Rule | MarkdownStyle::Task(_) => {}
                    MarkdownStyle::Heading(_) => {}
                }
            }
            // 高亮内嵌套的行内代码绘制独立代码胶囊底色，不继承 `mark_fg`，避免深浅主题下对比度失衡。
            if inline_code_source.is_some() && from_highlight_fg {
                run.color = theme.text.primary.into();
            }
            let in_linked_pic_url = linked_pic_url_ranges.iter().any(|url| url.contains(&range.start));
            let in_link_marker = link_marks
                .iter()
                .any(|mark| mark.token.contains(&range.start));
            if let Some((_pic, in_link)) = revealed_pic {
                run.strikethrough = None;
                run.font.style = FontStyle::Normal;
                run.font.family = theme.mono().into();
                run.background_color = None;
                inline_code_source = None;
                abbr_source = None;
                if footnote_ref_source.is_none() {
                    run_scale = RunScale::NORMAL;
                }
                // 链接内展开态图片语法继承链接色与下划线；其余（行内/块级/HTML/SVG）使用等宽字体与正文主色。
                if *in_link {
                    if !task_done_content {
                        run.color = theme.accent.primary.into();
                    }
                    run.underline = Some(UnderlineStyle {
                        color: None,
                        thickness: px(1.),
                        wavy: false,
                    });
                } else {
                    run.color = theme.text.primary.into();
                    run.underline = None;
                }
            } else if in_linked_pic_url {
                run.strikethrough = None;
                run.font.style = FontStyle::Normal;
                run.background_color = None;
                inline_code_source = None;
                abbr_source = None;
                if footnote_ref_source.is_none() {
                    run_scale = RunScale::NORMAL;
                }
                if !task_done_content {
                    run.color = theme.accent.primary.into();
                }
                run.underline = Some(UnderlineStyle {
                    color: None,
                    thickness: px(1.),
                    wavy: false,
                });
            } else if !source
                && collapsed_pic.is_none()
                && (in_link_marker
                    || marks
                        .iter()
                        .any(|m| !m.block && m.token.contains(&range.start)))
            {
                run.strikethrough = None;
                run.color = theme.text.muted.into();
                run.font.style = FontStyle::Normal;
                if alert_tag.as_ref().is_some_and(|tag| tag.contains(&range.start)) {
                    run.font.family = theme.mono().into();
                }
                run.underline = None;
                run.background_color = None;
                inline_code_source = None;
                abbr_source = None;
                if footnote_ref_source.is_none() {
                    run_scale = RunScale::NORMAL;
                }
            }
            if let Some(math) = inline_maths
                .iter()
                .find(|m| m.range.contains(&range.start))
            {
                if math.open.contains(&range.start) || math.close.contains(&range.start) {
                    run.color = theme.text.muted.into();
                    run.background_color = None;
                    run_scale = RunScale::NORMAL;
                } else if math.content.contains(&range.start) {
                    run.font.family = theme.mono().into();
                    run.background_color = Some(theme.markdown.inline_code_bg.into());
                }
            }
            if let Some(underline) = &mut run.underline
                && underline.color.is_none()
            {
                underline.color = Some(run.color);
            }
            if emoji_delimiter {
                run.color = theme.text.muted.into();
            }
            if !source
                && pending_fences
                    .iter()
                    .any(|pf| pf.fence.contains(&range.start))
            {
                run.color = theme.text.muted.into();
            }
            if source && (fence_line || marks.iter().any(|mark| mark.token.contains(&range.start)))
            {
                run.color = theme.text.muted.into();
                run.font.style = FontStyle::Normal;
                run.underline = None;
                run.strikethrough = None;
                if fence_line
                    || marks.iter().any(|mark| {
                        mark.token.contains(&range.start)
                            && (mark.block
                                || styles.iter().any(|s| {
                                    s.style == MarkdownStyle::Highlight && s.range == mark.owner
                                }))
                    })
                {
                    source_highlight_bg = None;
                }
            }
            if task_hide.is_some_and(|hide| hide.contains(&range.start))
                || list_indent_hide.is_some_and(|hide| hide.contains(&range.start))
            {
                display_text = "";
            }
            if task_done_content && !display_text.is_empty() {
                run.strikethrough = Some(StrikethroughStyle {
                    color: Some(theme.text.muted.into()),
                    thickness: px(1.),
                });
            }
            if in_code
                && let Some(token) = code_tokens.iter().find(|token| {
                    start + token.range.start <= range.start && range.end <= start + token.range.end
                })
            {
                match token.kind {
                    TokenKind::Keyword => run.color = theme.accent.primary.into(),
                    TokenKind::String => run.color = theme.syntax.string.into(),
                    TokenKind::Comment => {
                        run.color = theme.text.muted.into();
                        run.font.style = FontStyle::Italic;
                    }
                    TokenKind::Number => run.color = theme.syntax.number.into(),
                    TokenKind::Type => run.color = theme.syntax.type_name.into(),
                    TokenKind::Function => run.color = theme.syntax.function.into(),
                    TokenKind::Property => run.color = theme.syntax.property.into(),
                    TokenKind::Punctuation => run.color = theme.syntax.punct.into(),
                    TokenKind::Attribute => run.color = theme.syntax.attribute.into(),
                    TokenKind::Addition => run.color = theme.syntax.added.into(),
                    TokenKind::Deletion => run.color = theme.syntax.removed.into(),
                    TokenKind::Tag => run.color = theme.syntax.tag.into(),
                }
            }
            let style_bg = (!source && !in_code).then_some(run.background_color).flatten();
            let d_start = display.len();
            let mut preview_len = 0;
            if let Some(item) = revealed_replacement.filter(|_| !display_text.is_empty()) {
                // HTML 实体的源码比两字节的转义更长。只在首段添加解码预览，
                // 即使检索或输入法在实体中间切分，也保留整段源码样式。
                let is_entity = item.range.len() > 2;
                if is_entity && range.start == item.range.start {
                    preview_len = item.text.len();
                    let mut preview_run = run.clone();
                    preview_run.len = preview_len;
                    display.push_str(&item.text);
                    display_col += display_text_cols(&item.text);
                    result.runs.push(preview_run);
                    result.run_scales.push(run_scale);
                }
                if is_entity || range.start == item.range.start {
                    run.color = theme.text.muted.into();
                    run.underline = None;
                    run.strikethrough = None;
                }
            }
            let mut is_hit = false;
            if let Some(hit) = hits.iter().find(|hit| hit.contains(&range.start)) {
                let color = if current == Some(hit) {
                    theme.states.find_current
                } else {
                    theme.states.find
                };
                run.background_color = Some(color.into());
                is_hit = true;
            }
            if marked.is_some_and(|marked| marked.contains(&range.start)) {
                run.underline = Some(UnderlineStyle {
                    color: None,
                    thickness: px(1.),
                    wavy: false,
                });
            }
            let is_tab = display_text == "\t";
            if is_tab {
                let pad = tab_width - (display_col % tab_width);
                display_text = &TAB_SPACES[..pad];
            }
            run.len = display_text.len();
            let editable_start = display.len();
            let d_end = editable_start + run.len;
            let mut in_code_pill = false;
            if run.len > 0
                && let Some(src) = inline_code_source
            {
                in_code_pill = true;
                if last_code_source.as_ref() == Some(&src)
                    && let Some(last) = result.code_spans.last_mut()
                {
                    last.end = d_end;
                } else {
                    result.code_spans.push(d_start..d_end);
                }
                last_code_source = Some(src);
            } else if run.len > 0 {
                last_code_source = None;
            }
            let mut in_key_pill = false;
            if !source
                && d_start < d_end
                && styles
                    .iter()
                    .any(|s| s.style == MarkdownStyle::Keyboard && s.range.contains(&range.start))
                && !marks.iter().any(|m| m.token.contains(&range.start))
            {
                in_key_pill = true;
                if let Some(last) = result.key_spans.last_mut()
                    && last.end == d_start
                {
                    last.end = d_end;
                } else {
                    result.key_spans.push(d_start..d_end);
                }
            }
            let mut in_footnote_pill = false;
            if run.len > 0
                && let Some(src) = footnote_ref_source
            {
                in_footnote_pill = true;
                if last_footnote_source.as_ref() == Some(&src)
                    && let Some(last) = result.footnote_spans.last_mut()
                {
                    last.end = d_end;
                } else {
                    result.footnote_spans.push(d_start..d_end);
                }
                last_footnote_source = Some(src);
            } else if run.len > 0 {
                last_footnote_source = None;
            }
            if run.len > 0
                && let Some(src) = def_label_source
            {
                if last_def_label_source.as_ref() == Some(&src)
                    && let Some(last) = result.def_label_spans.last_mut()
                {
                    last.end = d_end;
                } else {
                    result.def_label_spans.push(d_start..d_end);
                }
                last_def_label_source = Some(src);
            } else if run.len > 0 {
                last_def_label_source = None;
            }
            if run.len > 0
                && let Some(src) = abbr_source
            {
                if last_abbr_source.as_ref() == Some(&src)
                    && let Some(last) = result.abbr_spans.last_mut()
                {
                    last.end = d_end;
                } else {
                    result.abbr_spans.push(d_start..d_end);
                }
                last_abbr_source = Some(src);
            } else if run.len > 0 {
                last_abbr_source = None;
            }
            if d_start < d_end
                && !in_code_pill
                && !in_key_pill
                && !in_footnote_pill
                && let Some(bg) = style_bg
            {
                if let Some(last) = result.bg_pill_spans.last_mut()
                    && last.0.end == d_start
                    && last.1 == bg
                {
                    last.0.end = d_end;
                } else {
                    result.bg_pill_spans.push((d_start..d_end, bg));
                }
            }
            if d_start < d_end
                && let Some(bg) = source_highlight_bg
            {
                if let Some(last) = result.source_bg_spans.last_mut()
                    && last.0.end == d_start
                    && last.1 == bg
                {
                    last.0.end = d_end;
                } else {
                    result.source_bg_spans.push((d_start..d_end, bg));
                }
            }
            if editable_start < d_end && is_hit {
                if let Some(last) = result.hit_spans.last_mut()
                    && last.end == editable_start
                {
                    last.end = d_end;
                } else {
                    result.hit_spans.push(editable_start..d_end);
                }
            }
            if let Some(src) = collapsed_emoji_source
                && d_start < d_end
            {
                result.collapsed_emojis.push((src, d_start..d_end));
            }
            // 对标 Typora 1.14.18 Live CSS（base.css / base-control.css）：
            // 裸 URL、链接内容、链接目标地址、引用链接目标与展开态图片语法启用 break-all（仍受禁则与字形簇约束）。
            if !source && !in_code && d_start < d_end {
                let is_link_break_all = links.iter().any(|link| {
                    link.destination
                        .as_ref()
                        .is_some_and(|dest| dest.contains(&range.start))
                        || (link.range.contains(&range.start) && !in_link_marker)
                });
                let is_link_def_url =
                    link_def.is_some_and(|def| def.dest.contains(&range.start));
                let is_revealed_pic = revealed_pic.is_some();
                if is_link_break_all || is_link_def_url || is_revealed_pic {
                    if let Some(last) = result.break_all_ranges.last_mut()
                        && last.end == d_start
                    {
                        last.end = d_end;
                    } else {
                        result.break_all_ranges.push(d_start..d_end);
                    }
                }
            }
            result.ranges.push(ProjectedRange {
                source: collapsed_pic.map_or_else(|| range.clone(), |pic| pic.range.clone()),
                display: d_start..d_end,
                collapsed_replacement: ((replacement.is_some() || collapsed_pic.is_some())
                    && d_start < d_end)
                    || br_collapsed
                    || collapsed_ws,
                preview_len,
                is_tab,
            });
            display.push_str(display_text);
            display_col += display_text_cols(display_text);
            if raw_br.is_some() || merged_nl_hard_break {
                result.hard_breaks.push(display.len());
                result.hard_break_sources.push(range);
                display_col = 0;
            }
            result.runs.push(run);
            result.run_scales.push(run_scale);
        }
        apply_emoji_font_runs(&display, &mut result.runs, &mut result.run_scales);
        result.display = display.into();
        result
    }

    pub(crate) fn code_spans(&self) -> &[Range<usize>] {
        &self.code_spans
    }

    pub(crate) fn bg_pill_spans(&self) -> &[(Range<usize>, Hsla)] {
        &self.bg_pill_spans
    }

    pub(crate) fn object_ranges(&self) -> Vec<Range<usize>> {
        let mut ranges: Vec<Range<usize>> = self
            .formulas
            .iter()
            .map(|(r, _)| r.clone())
            .chain(self.inline_pictures.iter().map(|(r, _, _)| r.clone()))
            .chain(self.ruby_spans.iter().map(|(r, _)| r.clone()))
            .collect();
        ranges.sort_unstable_by_key(|r| (r.start, r.end));
        ranges
    }

    pub(super) fn attach_formula(&mut self, display: Range<usize>, image: FormulaImage) {
        self.bg_pill_spans
            .retain(|(r, _)| !(display.start < r.end && r.start < display.end));
        self.formulas.push((display, image));
    }

    pub(super) fn attach_table_picture(
        &mut self,
        pic_range: &Range<usize>,
        meta: InlinePictureMeta,
        revealed: bool,
    ) {
        if meta.is_source_only || revealed {
            let disp_start = self
                .ranges
                .iter()
                .find(|r| r.source.start < pic_range.end && pic_range.start < r.source.end)
                .map(|r| {
                    let offset = pic_range.start.saturating_sub(r.source.start);
                    (r.display.start + offset).min(r.display.end)
                });
            let disp_end = self
                .ranges
                .iter()
                .rev()
                .find(|r| r.source.start < pic_range.end && pic_range.start < r.source.end)
                .map(|r| {
                    let offset = pic_range.end.min(r.source.end).saturating_sub(r.source.start);
                    (r.display.start + offset).min(r.display.end)
                });
            if let (Some(s), Some(e)) = (disp_start, disp_end)
                && s <= e
            {
                self.source_picture_icons.push((s..e, meta.clone()));
            }
            if !meta.is_source_only && revealed {
                self.revealed_pictures.push(meta);
            }
        } else if let Some(slot) = self
            .inline_pictures
            .iter_mut()
            .find(|(_, src, _)| src == pic_range)
        {
            let disp = slot.0.clone();
            self.bg_pill_spans
                .retain(|(r, _)| !(disp.start < r.end && r.start < disp.end));
            slot.2 = Some(meta);
        }
    }

    pub(super) fn has_pending_table_image(&self) -> bool {
        self.inline_pictures
            .iter()
            .any(|(_, _, meta)| meta.as_ref().is_some_and(|m| m.is_pending))
            || self.revealed_pictures.iter().any(|m| m.is_pending)
            || self.source_picture_icons.iter().any(|(_, m)| m.is_pending)
    }

    pub(crate) fn has_scaled_runs(&self) -> bool {
        self.run_scales.iter().any(|s| *s != RunScale::NORMAL)
    }

    pub(crate) fn needs_rich_layout(&self) -> bool {
        self.has_scaled_runs()
            || !self.formulas.is_empty()
            || !self.inline_pictures.is_empty()
            || !self.source_picture_icons.is_empty()
            || !self.code_spans.is_empty()
            || !self.key_spans.is_empty()
            || !self.footnote_spans.is_empty()
            || !self.def_label_spans.is_empty()
            || !self.abbr_spans.is_empty()
            || !self.ruby_spans.is_empty()
            || !self.bg_pill_spans.is_empty()
            || !self.hard_breaks.is_empty()
            || self.first_line_indent > px(0.)
    }

    pub(crate) fn apply_cell_styling(
        &mut self,
        base_color: Rgba,
        is_header: bool,
        doc_sel: Option<&Range<usize>>,
        theme: &Theme,
    ) -> Option<Range<usize>> {
        let default_text: Hsla = theme.text.primary.into();
        let sel_display = doc_sel
            .filter(|sel| {
                !sel.is_empty() && sel.end > self.source_start && sel.start < self.source_end
            })
            .and_then(|sel| {
                let display = self.display_range(sel);
                (!display.is_empty()).then_some(display)
            });

        let prev_runs = std::mem::take(&mut self.runs);
        let prev_scales = std::mem::take(&mut self.run_scales);
        let mut styled_runs = Vec::with_capacity(prev_runs.len());
        let mut offset = 0;
        for (mut run, orig_scale) in prev_runs
            .into_iter()
            .zip(prev_scales.into_iter().chain(std::iter::repeat(RunScale::NORMAL)))
        {
            let r_start = offset;
            let r_end = offset + run.len;
            offset = r_end;
            if run.len == 0 {
                continue;
            }
            if run.color == default_text && base_color != theme.text.primary {
                run.color = base_color.into();
            }
            if is_header && run.font.weight == FontWeight::NORMAL {
                run.font.weight = FontWeight::BOLD;
            }

            let mut pts = vec![r_start, r_end];
            if let Some(sel) = &sel_display {
                if r_start < sel.start && sel.start < r_end {
                    pts.push(sel.start);
                }
                if r_start < sel.end && sel.end < r_end {
                    pts.push(sel.end);
                }
            }
            for code in &self.code_spans {
                if r_start < code.start && code.start < r_end {
                    pts.push(code.start);
                }
                if r_start < code.end && code.end < r_end {
                    pts.push(code.end);
                }
            }
            for hit in &self.hit_spans {
                if r_start < hit.start && hit.start < r_end {
                    pts.push(hit.start);
                }
                if r_start < hit.end && hit.end < r_end {
                    pts.push(hit.end);
                }
            }
            pts.sort_unstable();
            pts.dedup();

            for pair in pts.windows(2) {
                let p0 = pair[0];
                let p1 = pair[1];
                let mut sub = run.clone();
                sub.len = p1 - p0;
                let is_code = self
                    .code_spans
                    .iter()
                    .any(|code| code.start <= p0 && p1 <= code.end);
                let is_hit = self
                    .hit_spans
                    .iter()
                    .any(|hit| hit.start <= p0 && p1 <= hit.end);
                if is_code && !is_hit {
                    // 代码背景由独立矩形绘制，避免文本装饰占满整行；查找命中背景需保留供富文本单元格绘制。
                    sub.background_color = None;
                }
                styled_runs.push(sub);
                self.run_scales.push(if is_code {
                    RunScale::INLINE_CODE
                } else {
                    orig_scale
                });
            }
        }
        self.runs = styled_runs;
        sel_display
    }

    /// 返回与 `hit_spans` 对应的查找命中高亮区间及背景色（供富文本单元格在不双绘普通高亮胶囊的前提下绘制）。
    pub(crate) fn hit_bg_spans(&self) -> Vec<(Range<usize>, Hsla)> {
        if self.hit_spans.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut d_pos = 0;
        for run in &self.runs {
            let d_end = d_pos + run.len;
            if let Some(bg) = run.background_color
                && self.hit_spans.iter().any(|h| h.start <= d_pos && d_end <= h.end)
            {
                out.push((d_pos..d_end, bg));
            }
            d_pos = d_end;
        }
        out
    }

    /// 将标题行的投影适配为 `[TOC]` 卡片条目样式（对齐本地 Typora 1.14.9 `base.css` 与 `github.css`）：
    /// - 统一正文基准字号与行高，并在 `code_spans` 上恢复 `INLINE_CODE` 缩放；
    /// - H1 全段加粗，H2–H6 仅显式 `**strong**` 加粗；
    /// - 默认与嵌套链接去下划线，保留 `<u>`（1.5px）与 `<del>`（归一化 1px）；
    /// - 悬停时对非键盘/非脚注文本补 `1px` 下划线；
    /// - 保留 `HtmlTextColor`、`Highlight`、`Keyboard`、`Footnote` 的显式颜色，其余统一继承强调色。
    pub(crate) fn apply_toc_styling(
        &mut self,
        level: u8,
        hovered: bool,
        syntax: Option<&Markdown>,
        theme: &Theme,
        scale: EditorScale,
    ) {
        self.font_size = px(scale.body_size());
        self.line_height = px(scale.body_line());
        self.code_padding_y = inline_code::padding_y(scale.text_scale);

        let mut strong_spans = Vec::new();
        let mut underline_spans = Vec::new();
        let mut explicit_color_spans = Vec::new();
        if let Some(md) = syntax {
            for style in md.styles_in(self.source_start..self.source_end) {
                let d_range = self.display_range(&style.range);
                if d_range.is_empty() {
                    continue;
                }
                match style.style {
                    MarkdownStyle::Strong => strong_spans.push(d_range),
                    MarkdownStyle::Underline => underline_spans.push(d_range),
                    MarkdownStyle::HtmlTextColor(_)
                    | MarkdownStyle::Highlight
                    | MarkdownStyle::Keyboard
                    | MarkdownStyle::Footnote => explicit_color_spans.push(d_range),
                    _ => {}
                }
            }
        }

        let contains_range = |spans: &[Range<usize>], p0: usize, p1: usize| {
            spans.iter().any(|s| s.start <= p0 && p1 <= s.end)
        };
        let accent: Hsla = theme.accent.primary.into();
        let prev_runs = std::mem::take(&mut self.runs);
        let prev_scales = std::mem::take(&mut self.run_scales);
        let mut styled_runs = Vec::with_capacity(prev_runs.len());
        let mut offset = 0;

        for (run, orig_scale) in prev_runs
            .into_iter()
            .zip(prev_scales.into_iter().chain(std::iter::repeat(RunScale::NORMAL)))
        {
            let r_start = offset;
            let r_end = offset + run.len;
            offset = r_end;
            if run.len == 0 {
                continue;
            }
            let mut pts = vec![r_start, r_end];
            for span in self
                .code_spans
                .iter()
                .chain(self.key_spans.iter())
                .chain(self.footnote_spans.iter())
                .chain(strong_spans.iter())
                .chain(underline_spans.iter())
                .chain(explicit_color_spans.iter())
            {
                if r_start < span.start && span.start < r_end {
                    pts.push(span.start);
                }
                if r_start < span.end && span.end < r_end {
                    pts.push(span.end);
                }
            }
            pts.sort_unstable();
            pts.dedup();

            for pair in pts.windows(2) {
                let p0 = pair[0];
                let p1 = pair[1];
                let mut sub = run.clone();
                sub.len = p1 - p0;
                let is_code = contains_range(&self.code_spans, p0, p1);
                let is_key = contains_range(&self.key_spans, p0, p1);
                let is_footnote = contains_range(&self.footnote_spans, p0, p1);
                let is_strong = contains_range(&strong_spans, p0, p1);
                let is_underline = contains_range(&underline_spans, p0, p1);
                let has_explicit_color = contains_range(&explicit_color_spans, p0, p1);

                if !has_explicit_color {
                    sub.color = accent;
                }
                sub.font.weight = if level == 1 || is_strong {
                    FontWeight::BOLD
                } else {
                    FontWeight::NORMAL
                };
                if is_code {
                    // 代码背景由独立圆角胶囊绘制，避免文本背景占满整行。
                    sub.background_color = None;
                }
                sub.underline = if is_underline {
                    Some(UnderlineStyle {
                        thickness: px(1.5),
                        color: Some(sub.color),
                        wavy: false,
                    })
                } else if hovered && !is_key && !is_footnote {
                    Some(UnderlineStyle {
                        thickness: px(1.),
                        color: Some(sub.color),
                        wavy: false,
                    })
                } else {
                    None
                };
                if let Some(mut st) = sub.strikethrough {
                    st.thickness = px(1.);
                    st.color = Some(sub.color);
                    sub.strikethrough = Some(st);
                }
                styled_runs.push(sub);
                self.run_scales.push(if is_code {
                    RunScale::INLINE_CODE
                } else {
                    orig_scale
                });
            }
        }
        self.runs = styled_runs;
    }

    pub(super) fn use_table_typography(&mut self, scale: EditorScale) {
        self.font_size = px(scale.grid_font_size());
        self.line_height = px(scale.grid_row_line_h());
        self.code_padding_y = inline_code::padding_y(scale.text_scale);
    }

    /// 返回当前投影中存在的所有胶囊类型的最大单侧水平内边距（供表格列宽测量使用）。
    pub(super) fn max_pill_pad_x(&self) -> f32 {
        let font_scale = (f32::from(self.font_size) / metrics::BODY_SIZE).max(0.5);
        let mut pad = 0.0f32;
        if !self.code_spans.is_empty() {
            pad = pad.max(f32::from(inline_code::padding_x(self.font_size)));
        }
        if !self.key_spans.is_empty() {
            pad = pad.max(metrics::KBD_PAD_X * font_scale);
        }
        if !self.footnote_spans.is_empty() {
            pad = pad.max(metrics::FOOTNOTE_REF_PAD_X * font_scale);
        }
        if !self.bg_pill_spans.is_empty() {
            pad = pad.max(metrics::INLINE_BG_PAD_X * font_scale);
        }
        pad
    }

    pub(crate) fn display_index(&self, source: usize) -> usize {
        self.display_index_at(source, true)
    }

    /// 区间右边界停在下一实体预览前，避免选区覆盖未选中的显示字形。
    /// 遍历当前投影中与 `selection` 相交的真实 ASCII 空格显示字节索引（排除 `\t` 展开空格与指定跳过偏移）。
    pub(crate) fn for_each_selected_source_space(
        &self,
        selection: &Range<usize>,
        skip_source_offset: Option<usize>,
        mut f: impl FnMut(usize),
    ) {
        if selection.is_empty()
            || selection.end <= self.source_start
            || selection.start >= self.source_end
        {
            return;
        }
        let display_bytes = self.display.as_bytes();
        for entry in &self.ranges {
            if entry.is_tab || entry.source.len() != entry.display.len() {
                continue;
            }
            let s0 = entry.source.start.max(selection.start);
            let s1 = entry.source.end.min(selection.end);
            if s0 >= s1 {
                continue;
            }
            let d_base = entry.display.start + (s0 - entry.source.start);
            let len = s1 - s0;
            let Some(slice) = display_bytes.get(d_base..d_base + len) else {
                continue;
            };
            for (rel, &byte) in slice.iter().enumerate() {
                if byte == b' ' {
                    let src_offset = s0 + rel;
                    if skip_source_offset != Some(src_offset) {
                        f(d_base + rel);
                    }
                }
            }
        }
    }

    /// 计算非空显示字节区间在原文中对应的覆盖源码区间（用于判定光标是否位于缩放/位移片段的内容边界内）。
    pub(crate) fn source_span_for_display(&self, display: &Range<usize>) -> Option<Range<usize>> {
        if display.is_empty() {
            return None;
        }
        let mut start = None;
        let mut end = None;
        for entry in &self.ranges {
            if entry.display.end <= display.start || entry.display.start >= display.end {
                continue;
            }
            let d0 = display.start.max(entry.display.start);
            let d1 = display.end.min(entry.display.end);
            let (s0, s1) = if !entry.collapsed_replacement
                && !entry.is_tab
                && entry.preview_len == 0
                && entry.source.len() == entry.display.len()
            {
                (
                    entry.source.start + (d0 - entry.display.start),
                    entry.source.start + (d1 - entry.display.start),
                )
            } else {
                (entry.source.start, entry.source.end)
            };
            start = Some(start.map_or(s0, |cur: usize| cur.min(s0)));
            end = Some(end.map_or(s1, |cur: usize| cur.max(s1)));
        }
        Some(start?..end?)
    }

    pub(crate) fn display_range(&self, source: &Range<usize>) -> Range<usize> {
        let start = self.display_index(source.start);
        let end = self.display_index_at(source.end, false);
        start..end.max(start)
    }

    fn display_index_at(&self, source: usize, after_preview: bool) -> usize {
        let mut ranges = self.ranges.iter().peekable();
        while let Some(entry) = ranges.next() {
            let ProjectedRange {
                source: range,
                display,
                collapsed_replacement,
                preview_len,
                ..
            } = entry;
            let editable_start = display.start + preview_len;
            if source < range.start || (source == range.start && !after_preview) {
                return display.start;
            }
            if source == range.start {
                return editable_start;
            }
            if source <= range.end {
                // 相邻源码段共用一个光标位置，实体开头应定位到预览后的 `&`。
                if after_preview
                    && source == range.end
                    && let Some(next) = ranges.peek()
                    && next.source.start == source
                    && next.preview_len > 0
                {
                    return next.display.start + next.preview_len;
                }
                if !collapsed_replacement
                    && range.len() == display.end - editable_start
                    && self
                        .display
                        .is_char_boundary(editable_start + source - range.start)
                {
                    return editable_start + source - range.start;
                }
                return if source == range.end {
                    display.end
                } else {
                    editable_start
                };
            }
        }
        self.display.len()
    }

    pub(crate) fn source_index(&self, display: usize) -> usize {
        for entry in &self.ranges {
            let ProjectedRange {
                source: range,
                display: visible,
                collapsed_replacement,
                preview_len,
                ..
            } = entry;
            if display < visible.end {
                let editable_start = visible.start + preview_len;
                // 实体即使解码后的字节数相等，折叠态也只映射到原文边界。
                return if !collapsed_replacement
                    && range.len() == visible.end - editable_start
                    && self.display.is_char_boundary(display)
                {
                    // 展开实体的预览字形不占源码位置，点击预览落在 `&` 前。
                    range.start + display.saturating_sub(editable_start)
                } else {
                    range.start
                };
            }
        }
        self.source_end
    }

    pub(super) fn collapsed_replacements(
        &self,
    ) -> impl Iterator<Item = (&Range<usize>, &Range<usize>)> {
        self.ranges
            .iter()
            .filter(|entry| entry.collapsed_replacement)
            .map(|entry| (&entry.source, &entry.display))
    }
}

pub(crate) fn should_draw_heading_underline(
    heading: Option<u8>,
    last_row_of_line: bool,
    setext_line: bool,
) -> bool {
    matches!(heading, Some(1 | 2)) && last_row_of_line && !setext_line
}

/// 已排版的单个 `<ruby>` 注音分段，供绘制层将注音居中绘制于基字正上方。
#[derive(Clone)]
pub(crate) struct ShapedRubySeg {
    pub base: WrappedLine,
    pub rt: WrappedLine,
    pub base_x: Pixels,
    pub rt_x: Pixels,
    pub base_y: Pixels,
    pub rt_y: Pixels,
    pub rt_h: Pixels,
    pub slot_w: Pixels,
}

#[derive(Clone)]
pub(crate) struct RichChunk {
    pub display_range: Range<usize>,
    pub x_start: Pixels,
    pub x_end: Pixels,
    pub y_offset: Pixels,
    pub font_size: Pixels,
    pub shaped: Option<WrappedLine>,
    pub(super) formula: Option<FormulaImage>,
    pub formula_scale: f32,
    pub(crate) ruby: Option<Vec<ShapedRubySeg>>,
    pub(crate) inline_picture: Option<(InlinePictureMeta, Pixels, Pixels)>,
    pub(crate) source_pic_icon: Option<(InlinePictureMeta, Pixels)>,
}

#[derive(Clone)]
pub(crate) struct RichSubline {
    pub display_range: Range<usize>,
    pub chunks: Vec<RichChunk>,
    pub extra_top: Pixels,
    pub extra_bottom: Pixels,
    pub code_pills: Vec<(Range<usize>, Bounds<Pixels>)>,
    pub trailing_pad: Pixels,
}

impl RichSubline {
    pub fn height(&self, line_height: Pixels) -> Pixels {
        line_height + self.extra_top + self.extra_bottom
    }

    pub fn width(&self) -> Pixels {
        let text_right = self
            .chunks
            .last()
            .map_or(px(0.), |chunk| chunk.x_end + self.trailing_pad);
        self.code_pills
            .last()
            .map_or(text_right, |(_, pill)| text_right.max(pill.right()))
    }
}

#[derive(Clone)]
pub(crate) enum RowLayout {
    Wrapped(Vec<WrappedLine>),
    Rich(Vec<RichSubline>),
}

/// 块公式作为一个原子加入命中和选区几何。
pub(super) fn display_formula_shape(
    source: Range<usize>,
    image: FormulaImage,
) -> std::rc::Rc<super::state::ShapeEntry> {
    let height = image.ascent + image.descent;
    let width = image.width;
    std::rc::Rc::new(super::state::ShapeEntry {
        key: super::state::ShapeKey::default(),
        layout: RowLayout::Rich(vec![RichSubline {
            display_range: 0..1,
            extra_top: px(0.),
            extra_bottom: px(0.),
            code_pills: Vec::new(),
            trailing_pad: px(0.),
            chunks: vec![RichChunk {
                display_range: 0..1,
                x_start: px(0.),
                x_end: width,
                y_offset: px(0.),
                font_size: height,
                shaped: None,
                formula: Some(image),
                formula_scale: 1.0,
                ruby: None,
                inline_picture: None,
                source_pic_icon: None,
            }],
        }]),
        projection: Projection {
            source_start: source.start,
            source_end: source.end,
            ranges: vec![ProjectedRange {
                source,
                display: 0..1,
                collapsed_replacement: false,
                preview_len: 0,
                is_tab: false,
            }],
            code_spans: vec![],
            key_spans: vec![],
            footnote_spans: vec![],
            def_label_spans: vec![],
            abbr_spans: vec![],
            ruby_spans: vec![],
            bg_pill_spans: vec![],
            source_bg_spans: vec![],
            hit_spans: vec![],
            display: " ".into(),
            runs: vec![],
            run_scales: vec![],
            formulas: vec![],
            inline_pictures: vec![],
            revealed_pictures: vec![],
            source_picture_icons: vec![],
            collapsed_emojis: vec![],
            hard_breaks: vec![],
            hard_break_sources: vec![],
            space_hard_break_ends: vec![],
            first_line_indent: px(0.),
            break_all_ranges: vec![],
            font_size: height,
            line_height: height,
            code_padding_y: px(0.),
        },
        bg_spans: vec![],
    })
}

impl RowLayout {
    pub fn height(&self, line_height: Pixels) -> Pixels {
        match self {
            Self::Wrapped(lines) => {
                if lines.is_empty() {
                    line_height
                } else {
                    lines
                        .iter()
                        .fold(px(0.), |sum, line| sum + line.size(line_height).height)
                }
            }
            Self::Rich(sublines) => sublines
                .iter()
                .map(|sub| sub.height(line_height))
                .fold(px(0.), |a, b| a + b)
                .max(line_height),
        }
    }

    /// 返回所有子行中的最大水平内容宽度（用于非自动换行代码块的横向滚动范围计算）。
    pub fn max_line_width(&self) -> Pixels {
        match self {
            Self::Wrapped(lines) => lines
                .iter()
                .map(|line| line.unwrapped_layout.width)
                .fold(px(0.), Pixels::max),
            Self::Rich(sublines) => sublines
                .iter()
                .map(RichSubline::width)
                .fold(px(0.), Pixels::max),
        }
    }
}

pub(crate) fn extract_bg_spans(projection: &mut Projection) -> Vec<(Range<usize>, Hsla)> {
    let mut bg_spans = projection.source_bg_spans.clone();
    let mut d_pos = 0;
    let hit_spans = &projection.hit_spans;
    for run in &mut projection.runs {
        let d_end = d_pos + run.len;
        if let Some(bg) = run.background_color.take()
            && hit_spans.iter().any(|h| h.start <= d_pos && d_end <= h.end)
        {
            bg_spans.push((d_pos..d_end, bg));
        }
        d_pos = d_end;
    }
    bg_spans
}

fn slice_runs(run_offsets: &[(Range<usize>, &TextRun)], from: usize, to: usize) -> Vec<TextRun> {
    let mut out = Vec::new();
    for (range, run) in run_offsets {
        if range.end <= from || range.start >= to {
            continue;
        }
        let s = range.start.max(from);
        let e = range.end.min(to);
        if s < e {
            let mut sub = (*run).clone();
            sub.len = e - s;
            out.push(sub);
        }
    }
    out
}

pub(crate) use crate::ui::safe_text::shape_unwrapped_line;

#[derive(Clone, Copy, Debug, Default)]
struct InlineInset {
    outer_x: Pixels,
    pad_x: Pixels,
    has_left_edge: bool,
    has_right_edge: bool,
}

fn inline_inset_for_piece(
    projection: &Projection,
    seg: &Range<usize>,
    is_formula: bool,
) -> InlineInset {
    let font_scale = (f32::from(projection.font_size) / metrics::BODY_SIZE).max(0.5);
    if is_formula
        && let Some((owner, _)) = projection
            .formulas
            .iter()
            .find(|(r, _)| r.start <= seg.start && seg.end <= r.end)
    {
        return InlineInset {
            outer_x: px(metrics::INLINE_MATH_MARGIN_X * font_scale),
            pad_x: px(0.),
            has_left_edge: seg.start == owner.start,
            has_right_edge: seg.end == owner.end,
        };
    }
    if let Some(owner) = projection
        .key_spans
        .iter()
        .find(|r| r.start <= seg.start && seg.end <= r.end)
    {
        return InlineInset {
            outer_x: px(metrics::KBD_MARGIN_X * font_scale),
            pad_x: px(metrics::KBD_PAD_X * font_scale),
            has_left_edge: seg.start == owner.start,
            has_right_edge: seg.end == owner.end,
        };
    }
    if let Some(owner) = projection
        .code_spans
        .iter()
        .find(|r| r.start <= seg.start && seg.end <= r.end)
    {
        return InlineInset {
            outer_x: px(metrics::INLINE_CODE_MARGIN_X * font_scale),
            pad_x: inline_code::padding_x(projection.font_size),
            has_left_edge: seg.start == owner.start,
            has_right_edge: seg.end == owner.end,
        };
    }
    if let Some(owner) = projection
        .footnote_spans
        .iter()
        .find(|r| r.start <= seg.start && seg.end <= r.end)
    {
        return InlineInset {
            outer_x: px(metrics::FOOTNOTE_REF_MARGIN_X * font_scale),
            pad_x: px(metrics::FOOTNOTE_REF_PAD_X * font_scale),
            has_left_edge: seg.start == owner.start,
            has_right_edge: seg.end == owner.end,
        };
    }
    if let Some(owner) = projection
        .def_label_spans
        .iter()
        .find(|r| r.start <= seg.start && seg.end <= r.end)
    {
        return InlineInset {
            outer_x: px(0.),
            pad_x: px(metrics::DEF_LABEL_PAD_X * font_scale),
            has_left_edge: seg.start == owner.start,
            has_right_edge: seg.end == owner.end,
        };
    }
    if let Some((owner, _)) = projection
        .bg_pill_spans
        .iter()
        .find(|(r, _)| r.start <= seg.start && seg.end <= r.end)
    {
        return InlineInset {
            outer_x: px(metrics::INLINE_BG_MARGIN_X * font_scale),
            pad_x: px(metrics::INLINE_BG_PAD_X * font_scale),
            has_left_edge: seg.start == owner.start,
            has_right_edge: seg.end == owner.end,
        };
    }
    InlineInset::default()
}

/// 判断 GPUI 的折行结果是否违反 `pumice_core::wrap` 禁则或需启用 `break_all` 精确折行。
pub(super) fn needs_safe_rewrap(projection: &Projection, lines: &[WrappedLine]) -> bool {
    if lines.is_empty() {
        return false;
    }
    let objs = projection.object_ranges();
    let mut line_start = 0usize;
    for line in lines {
        let line_len = line.len();
        let line_end = (line_start + line_len).min(projection.display.len());
        let wraps = line.wrap_boundaries();
        if !wraps.is_empty() {
            let layout = &line.unwrapped_layout;
            let boundaries: Vec<usize> = wraps
                .iter()
                .map(|b| layout.runs[b.run_ix].glyphs[b.glyph_ix].index)
                .collect();
            let local_ba: Vec<Range<usize>> = projection
                .break_all_ranges
                .iter()
                .filter_map(|r| {
                    let s = r.start.max(line_start);
                    let e = r.end.min(line_end);
                    (s < e).then_some((s - line_start)..(e - line_start))
                })
                .collect();
            let local_objs: Vec<Range<usize>> = objs
                .iter()
                .filter_map(|r| {
                    let s = r.start.max(line_start);
                    let e = r.end.min(line_end);
                    (s < e).then_some((s - line_start)..(e - line_start))
                })
                .collect();
            if pumice_core::wrap::has_unsafe_break(&line.text, &boundaries, &local_ba, &local_objs) {
                return true;
            }
        }
        line_start = (line_end + 1).min(projection.display.len());
    }
    false
}

enum PreparedKind {
    Ruby(Vec<ShapedRubySeg>, Pixels),
    InlinePic(InlinePictureMeta, Pixels, Pixels),
    Formula(FormulaImage, f32, Pixels, Pixels),
    Text {
        shaped: WrappedLine,
        font_size: Pixels,
        y_offset: Pixels,
        source_pic_icon: Option<(InlinePictureMeta, Pixels)>,
    },
}

struct PreparedPiece {
    range: Range<usize>,
    inset: InlineInset,
    kind: PreparedKind,
}

struct WrapAtom {
    piece_idx: usize,
    local_range: Range<usize>,
    at_piece_start: bool,
    at_piece_end: bool,
    item: pumice_core::wrap::BreakItem,
}

fn shape_rich_segment(
    seg_pieces: Vec<PreparedPiece>,
    seg_display_start: usize,
    seg_display_end: usize,
    first_subline_indent: Pixels,
    projection: &Projection,
    run_offsets: &[(Range<usize>, &TextRun)],
    object_ranges: &[Range<usize>],
    norm_baseline: Pixels,
    text_width: Pixels,
    window: &Window,
    flush_subline: &mut impl FnMut(&mut Vec<RichSubline>, &mut Vec<RichChunk>),
    sublines: &mut Vec<RichSubline>,
) {
    let display = projection.display.as_ref();
    let seg_text = &display[seg_display_start..seg_display_end];
    if seg_text.is_empty() || seg_pieces.is_empty() {
        return;
    }
    let local_ba: Vec<Range<usize>> = projection
        .break_all_ranges
        .iter()
        .filter_map(|r| {
            let s = r.start.max(seg_display_start);
            let e = r.end.min(seg_display_end);
            (s < e).then_some((s - seg_display_start)..(e - seg_display_start))
        })
        .collect();
    let local_objs: Vec<Range<usize>> = object_ranges
        .iter()
        .filter_map(|r| {
            let s = r.start.max(seg_display_start);
            let e = r.end.min(seg_display_end);
            (s < e).then_some((s - seg_display_start)..(e - seg_display_start))
        })
        .collect();
    let units = pumice_core::wrap::grapheme_units(seg_text, &local_ba, &local_objs);
    if units.is_empty() {
        return;
    }

    // 展开跨样式分片的统一字形簇原子序列，保证禁则与中缀保护跨样式边界生效。
    let mut atoms: Vec<WrapAtom> = Vec::with_capacity(units.len());
    let mut piece_cursor = 0usize;
    for unit in units {
        let abs_start = seg_display_start + unit.byte_range.start;
        let abs_end = seg_display_start + unit.byte_range.end;
        while piece_cursor + 1 < seg_pieces.len() && seg_pieces[piece_cursor].range.end <= abs_start {
            piece_cursor += 1;
        }
        let mut cur_start = abs_start;
        let mut first_part = true;
        while cur_start < abs_end {
            while piece_cursor + 1 < seg_pieces.len()
                && seg_pieces[piece_cursor].range.end <= cur_start
            {
                piece_cursor += 1;
            }
            let p_idx = piece_cursor;
            let piece = &seg_pieces[p_idx];
            let part_end = abs_end.min(piece.range.end);
            if part_end <= cur_start {
                break;
            }
            let local_start = cur_start - piece.range.start;
            let local_end = part_end - piece.range.start;
            let at_piece_start = cur_start == piece.range.start;
            let at_piece_end = part_end == piece.range.end;
            let legal_before = first_part && unit.legal_break_before;
            first_part = false;
            let (adv, prev_trailing_pad, self_trailing_pad) = match &piece.kind {
                PreparedKind::Ruby(_, total_w) => (f32::from(*total_w), 0.0, 0.0),
                PreparedKind::InlinePic(_, pic_w, _) => (f32::from(*pic_w), 0.0, 0.0),
                PreparedKind::Formula(_, _, width, _) => {
                    let mut w = f32::from(*width);
                    if piece.inset.has_left_edge && at_piece_start {
                        w += f32::from(piece.inset.outer_x);
                    }
                    if piece.inset.has_right_edge && at_piece_end {
                        w += f32::from(piece.inset.outer_x);
                    }
                    (w, 0.0, 0.0)
                }
                PreparedKind::Text {
                    shaped,
                    source_pic_icon,
                    ..
                } => {
                    let layout = &shaped.unwrapped_layout;
                    let mut w = (f32::from(layout.x_for_index(local_end))
                        - f32::from(layout.x_for_index(local_start)))
                    .max(0.0);
                    let icon_w = if at_piece_start {
                        source_pic_icon.as_ref().map_or(0.0, |(_, iw)| f32::from(*iw))
                    } else {
                        0.0
                    };
                    let pad = f32::from(piece.inset.pad_x);
                    let outer = f32::from(piece.inset.outer_x);
                    w += icon_w;
                    if at_piece_start && piece.inset.has_left_edge {
                        w += outer + pad;
                    }
                    if at_piece_end && piece.inset.has_right_edge {
                        w += pad + outer;
                    }
                    let prev_pad = if !at_piece_start && pad > 0.0 { pad } else { 0.0 };
                    let self_pad = if !at_piece_end && pad > 0.0 { pad } else { 0.0 };
                    (w, prev_pad, self_pad)
                }
            };
            atoms.push(WrapAtom {
                piece_idx: p_idx,
                local_range: local_start..local_end,
                at_piece_start,
                at_piece_end,
                item: pumice_core::wrap::BreakItem {
                    advance: adv,
                    prev_trailing_pad,
                    self_trailing_pad,
                    legal_before,
                    is_whitespace: unit.is_whitespace,
                },
            });
            cur_start = part_end;
        }
    }
    if atoms.is_empty() {
        return;
    }

    let break_items: Vec<pumice_core::wrap::BreakItem> = atoms.iter().map(|a| a.item).collect();
    let max_w = f32::from(text_width);
    let mut line_start_atom = 0usize;
    let mut subline_ix = 0usize;
    let mut cur_chunks: Vec<RichChunk> = Vec::new();

    while line_start_atom < atoms.len() {
        let indent = if subline_ix == 0 {
            first_subline_indent
        } else {
            px(0.)
        };
        let first_atom = &atoms[line_start_atom];
        let first_piece = &seg_pieces[first_atom.piece_idx];
        // 行首片段不会绘制左外边距；若从片段中间折行，则补足左内边距。
        let leading_outer_refund = if first_atom.at_piece_start && first_piece.inset.has_left_edge {
            f32::from(first_piece.inset.outer_x)
        } else {
            0.0
        };
        let leading_pad_cost = if !first_atom.at_piece_start && first_piece.inset.pad_x > px(0.) {
            f32::from(first_piece.inset.pad_x)
        } else {
            0.0
        };
        let avail = if text_width == Pixels::MAX {
            f32::INFINITY
        } else {
            (max_w - f32::from(indent) + leading_outer_refund - leading_pad_cost).max(0.0)
        };
        let line_end_atom = if avail.is_infinite() {
            atoms.len()
        } else {
            pumice_core::wrap::choose_break_index(&break_items, line_start_atom, avail)
        };

        let mut cur_x = indent;
        let mut cursor = line_start_atom;
        while cursor < line_end_atom {
            let p_idx = atoms[cursor].piece_idx;
            let mut group_end = cursor + 1;
            while group_end < line_end_atom && atoms[group_end].piece_idx == p_idx {
                group_end += 1;
            }
            let first = &atoms[cursor];
            let last = &atoms[group_end - 1];
            let piece = &seg_pieces[p_idx];
            match &piece.kind {
                PreparedKind::Ruby(segs, total_w) => {
                    cur_chunks.push(RichChunk {
                        display_range: piece.range.clone(),
                        x_start: cur_x,
                        x_end: cur_x + *total_w,
                        y_offset: px(0.),
                        font_size: projection.font_size,
                        shaped: None,
                        formula: None,
                        formula_scale: 1.0,
                        ruby: Some(segs.clone()),
                        inline_picture: None,
                        source_pic_icon: None,
                    });
                    cur_x += *total_w;
                }
                PreparedKind::InlinePic(meta, pic_w, pic_h) => {
                    let x_start = cur_x;
                    cur_chunks.push(RichChunk {
                        display_range: piece.range.clone(),
                        x_start,
                        x_end: x_start + *pic_w,
                        y_offset: (projection.line_height - *pic_h) * 0.5,
                        font_size: projection.font_size,
                        shaped: None,
                        formula: None,
                        formula_scale: 1.0,
                        ruby: None,
                        inline_picture: Some((meta.clone(), *pic_w, *pic_h)),
                        source_pic_icon: None,
                    });
                    cur_x = x_start + *pic_w;
                }
                PreparedKind::Formula(image, scale, width, y_offset) => {
                    let left_gap = if piece.inset.has_left_edge && !cur_chunks.is_empty() {
                        piece.inset.outer_x
                    } else {
                        px(0.)
                    };
                    let x_start = cur_x + left_gap;
                    cur_chunks.push(RichChunk {
                        display_range: piece.range.clone(),
                        x_start,
                        x_end: x_start + *width,
                        y_offset: *y_offset,
                        font_size: projection.font_size,
                        shaped: None,
                        formula: Some(image.clone()),
                        formula_scale: *scale,
                        ruby: None,
                        inline_picture: None,
                        source_pic_icon: None,
                    });
                    cur_x = x_start
                        + *width
                        + if piece.inset.has_right_edge {
                            piece.inset.outer_x
                        } else {
                            px(0.)
                        };
                }
                PreparedKind::Text {
                    shaped,
                    font_size,
                    y_offset,
                    source_pic_icon,
                } => {
                    let abs_r0 = piece.range.start + first.local_range.start;
                    let abs_r1 = piece.range.start + last.local_range.end;
                    let piece_icon = first
                        .at_piece_start
                        .then_some(source_pic_icon.clone())
                        .flatten();
                    let icon_w = piece_icon.as_ref().map_or(px(0.), |(_, w)| *w);
                    let left_pad = if (first.at_piece_start && piece.inset.has_left_edge)
                        || (cur_chunks.is_empty() && piece.inset.pad_x > px(0.))
                    {
                        piece.inset.pad_x
                    } else {
                        px(0.)
                    };
                    let left_outer = if first.at_piece_start
                        && piece.inset.has_left_edge
                        && !cur_chunks.is_empty()
                    {
                        piece.inset.outer_x
                    } else {
                        px(0.)
                    };
                    let left_gap = icon_w + left_outer + left_pad;
                    let right_pad = if last.at_piece_end && piece.inset.has_right_edge {
                        piece.inset.pad_x
                    } else {
                        px(0.)
                    };
                    let right_outer = if last.at_piece_end && piece.inset.has_right_edge {
                        piece.inset.outer_x
                    } else {
                        px(0.)
                    };
                    let is_full_piece = first.at_piece_start && last.at_piece_end;
                    let (chunk_shaped, chunk_y) = if is_full_piece {
                        (shaped.clone(), *y_offset)
                    } else {
                        let sub_runs = slice_runs(run_offsets, abs_r0, abs_r1);
                        let sub_shaped = shape_unwrapped_line(
                            window.text_system(),
                            SharedString::from(display[abs_r0..abs_r1].to_owned()),
                            *font_size,
                            &sub_runs,
                        );
                        let sub_layout = &sub_shaped.unwrapped_layout;
                        let sub_baseline =
                            (projection.line_height - sub_layout.ascent - sub_layout.descent) / 2.
                                + sub_layout.ascent;
                        let rs_shift = *y_offset
                            - (norm_baseline
                                - ((projection.line_height
                                    - shaped.unwrapped_layout.ascent
                                    - shaped.unwrapped_layout.descent)
                                    / 2.
                                    + shaped.unwrapped_layout.ascent));
                        (sub_shaped, norm_baseline - sub_baseline + rs_shift)
                    };
                    let x_start = cur_x + left_gap;
                    let x_end = x_start + chunk_shaped.unwrapped_layout.width;
                    cur_chunks.push(RichChunk {
                        display_range: abs_r0..abs_r1,
                        x_start,
                        x_end,
                        y_offset: chunk_y,
                        font_size: *font_size,
                        shaped: Some(chunk_shaped),
                        formula: None,
                        formula_scale: 1.0,
                        ruby: None,
                        inline_picture: None,
                        source_pic_icon: piece_icon,
                    });
                    cur_x = x_end + right_pad + right_outer;
                }
            }
            cursor = group_end;
        }
        flush_subline(sublines, &mut cur_chunks);
        line_start_atom = line_end_atom;
        subline_ix += 1;
    }
}

pub(crate) fn shape_rich_row(
    projection: &Projection,
    text_width: Pixels,
    window: &Window,
) -> Vec<RichSubline> {
    let display = projection.display.as_ref();
    if display.is_empty() {
        return Vec::new();
    }
    let mut run_offsets = Vec::with_capacity(projection.runs.len());
    let mut pos = 0;
    for run in &projection.runs {
        let end = pos + run.len;
        if run.len > 0 {
            run_offsets.push((pos..end, run));
        }
        pos = end;
    }
    let ref_font = projection
        .runs
        .first()
        .map(|r| r.font.clone())
        .unwrap_or_else(|| font(crate::ui::theme::UI_FONT));
    let ref_run = [TextRun {
        len: 2,
        font: ref_font,
        color: black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    }];
    let ref_line = window
        .text_system()
        .shape_line("Ag".into(), projection.font_size, &ref_run, None);
    let norm_baseline =
        (projection.line_height - ref_line.ascent - ref_line.descent) / 2. + ref_line.ascent;

    let mut groups: Vec<(Range<usize>, RunScale)> = Vec::new();
    let mut g_pos = 0;
    for (run, &scale) in projection.runs.iter().zip(&projection.run_scales) {
        let g_end = g_pos + run.len;
        if run.len > 0 {
            if let Some(last) = groups.last_mut()
                && last.1 == scale
                && last.0.end == g_pos
            {
                last.0.end = g_end;
            } else {
                groups.push((g_pos..g_end, scale));
            }
        }
        g_pos = g_end;
    }

    // 按公式与行内样式胶囊边界切分排版片段，为内边距与外边距预留精确布局宽度。
    let mut cut_points = vec![0usize, display.len()];
    for (range, _) in &groups {
        cut_points.push(range.start);
        cut_points.push(range.end);
    }
    for (formula, _) in &projection.formulas {
        cut_points.push(formula.start.min(display.len()));
        cut_points.push(formula.end.min(display.len()));
    }
    for (pic_range, _, _) in &projection.inline_pictures {
        cut_points.push(pic_range.start.min(display.len()));
        cut_points.push(pic_range.end.min(display.len()));
    }
    for (icon_range, _) in &projection.source_picture_icons {
        cut_points.push(icon_range.start.min(display.len()));
        cut_points.push(icon_range.end.min(display.len()));
    }
    for (ruby_range, _) in &projection.ruby_spans {
        cut_points.push(ruby_range.start.min(display.len()));
        cut_points.push(ruby_range.end.min(display.len()));
    }
    for span in &projection.code_spans {
        cut_points.push(span.start.min(display.len()));
        cut_points.push(span.end.min(display.len()));
    }
    for span in &projection.key_spans {
        cut_points.push(span.start.min(display.len()));
        cut_points.push(span.end.min(display.len()));
    }
    for span in &projection.footnote_spans {
        cut_points.push(span.start.min(display.len()));
        cut_points.push(span.end.min(display.len()));
    }
    for span in &projection.def_label_spans {
        cut_points.push(span.start.min(display.len()));
        cut_points.push(span.end.min(display.len()));
    }
    for (span, _) in &projection.bg_pill_spans {
        cut_points.push(span.start.min(display.len()));
        cut_points.push(span.end.min(display.len()));
    }
    for &br in &projection.hard_breaks {
        cut_points.push(br.min(display.len()));
    }
    cut_points.sort_unstable();
    cut_points.dedup();

    let mut pieces: Vec<(
        Range<usize>,
        RunScale,
        Option<FormulaImage>,
        Option<&[RubySegment]>,
        Option<&InlinePictureMeta>,
        InlineInset,
    )> = Vec::new();
    for pair in cut_points.windows(2) {
        let seg = pair[0]..pair[1];
        if seg.is_empty() {
            continue;
        }
        let rs = groups
            .iter()
            .find(|(r, _)| r.start <= seg.start && seg.end <= r.end)
            .map_or(RunScale::NORMAL, |(_, s)| *s);
        let formula = projection
            .formulas
            .iter()
            .find(|(r, _)| r.start <= seg.start && seg.end <= r.end)
            .map(|(_, img)| img.clone());
        let ruby = projection
            .ruby_spans
            .iter()
            .find(|(r, _)| r.start <= seg.start && seg.end <= r.end)
            .map(|(_, segs)| segs.as_slice());
        let inline_pic = projection
            .inline_pictures
            .iter()
            .find(|(r, _, _)| r.start <= seg.start && seg.end <= r.end)
            .and_then(|(_, _, meta)| meta.as_ref());
        let inset = inline_inset_for_piece(projection, &seg, formula.is_some());
        pieces.push((seg, rs, formula, ruby, inline_pic, inset));
    }

    let mut sublines = Vec::new();
    let mut break_idx = 0usize;
    let object_ranges = projection.object_ranges();

    let mut flush_subline = |sublines: &mut Vec<RichSubline>, chunks: &mut Vec<RichChunk>| {
        if let (Some(first), Some(last)) = (chunks.first(), chunks.last()) {
            let range = first.display_range.start..last.display_range.end;
            let mut top = px(0.);
            let mut bottom = px(0.);
            let mut code_pills = Vec::<(Range<usize>, Bounds<Pixels>)>::new();
            let mut last_code = None;
            for chunk in chunks.iter() {
                if let Some(image) = &chunk.formula {
                    top = top.max(image.ascent * chunk.formula_scale - norm_baseline);
                    bottom = bottom.max(
                        image.descent * chunk.formula_scale
                            - (projection.line_height - norm_baseline),
                    );
                }
                if let Some(ruby_segs) = &chunk.ruby {
                    for seg in ruby_segs {
                        let need_top = (-seg.rt_y).max(px(0.));
                        top = top.max(need_top);
                    }
                }
                if let Some((_, _, pic_h)) = &chunk.inline_picture {
                    let overflow = (*pic_h - projection.line_height) * 0.5;
                    if overflow > px(0.) {
                        top = top.max(overflow);
                        bottom = bottom.max(overflow);
                    }
                }
                let code_index = projection
                    .code_spans
                    .partition_point(|code| code.end <= chunk.display_range.start);
                if let Some(text) = &chunk.shaped
                    && let Some(code) = projection.code_spans.get(code_index)
                    && code.start <= chunk.display_range.start
                    && chunk.display_range.end <= code.end
                {
                    let vertical = VerticalBounds::for_code(
                        &text.unwrapped_layout,
                        &(0..text.len()),
                        window.text_system(),
                        chunk.y_offset,
                        projection.line_height,
                        projection.code_padding_y,
                    );
                    let (above, below) =
                        vertical.overflow(projection.line_height, projection.code_padding_y);
                    top = top.max(above);
                    bottom = bottom.max(below);
                    let rect = Bounds::new(
                        point(chunk.x_start, vertical.top),
                        size(chunk.x_end - chunk.x_start, vertical.bottom - vertical.top),
                    );
                    // 一个代码片段可包含多个排版块，每个折行只绘制一个背景。
                    if last_code == Some(code_index)
                        && let Some((range, last)) = code_pills.last_mut()
                    {
                        range.end = chunk.display_range.end;
                        *last = last.union(&rect);
                    } else {
                        code_pills.push((chunk.display_range.clone(), rect));
                    }
                    last_code = Some(code_index);
                }
            }
            let padding = inline_code::padding_x(projection.font_size);
            for (_, rect) in &mut code_pills {
                rect.origin.x -= padding;
                rect.size.width = (rect.size.width + padding * 2.).max(px(6.));
            }
            let trailing_pad = if last.formula.is_some() || last.inline_picture.is_some() {
                px(0.)
            } else {
                inline_inset_for_piece(projection, &last.display_range, false).pad_x
            };
            sublines.push(RichSubline {
                display_range: range,
                extra_top: top,
                extra_bottom: bottom,
                code_pills,
                trailing_pad,
                chunks: std::mem::take(chunks),
            });
        }
    };

    let push_empty_subline = |sublines: &mut Vec<RichSubline>, pos: usize| {
        sublines.push(RichSubline {
            display_range: pos..pos,
            extra_top: px(0.),
            extra_bottom: px(0.),
            code_pills: Vec::new(),
            trailing_pad: px(0.),
            chunks: Vec::new(),
        });
    };

    let mut seg_pieces: Vec<PreparedPiece> = Vec::new();
    let mut seg_start: Option<usize> = None;
    let mut seg_end = 0usize;
    let mut is_first_segment = true;

    for (group_range, rs, formula, ruby, inline_pic, inset) in pieces {
        while let Some(&br) = projection.hard_breaks.get(break_idx) {
            if br <= group_range.start {
                if !seg_pieces.is_empty() {
                    shape_rich_segment(
                        std::mem::take(&mut seg_pieces),
                        seg_start.take().unwrap_or(0),
                        seg_end,
                        if is_first_segment {
                            projection.first_line_indent
                        } else {
                            px(0.)
                        },
                        projection,
                        &run_offsets,
                        &object_ranges,
                        norm_baseline,
                        text_width,
                        window,
                        &mut flush_subline,
                        &mut sublines,
                    );
                } else {
                    push_empty_subline(&mut sublines, br.min(display.len()));
                }
                is_first_segment = false;
                break_idx += 1;
            } else {
                break;
            }
        }
        seg_start.get_or_insert(group_range.start);
        seg_end = group_range.end;
        if let Some(ruby_segs) = ruby {
            let base_run_tpl = run_offsets
                .iter()
                .find(|(r, _)| r.start <= group_range.start && group_range.start < r.end)
                .map(|(_, run)| (*run).clone())
                .unwrap_or_else(|| TextRun {
                    len: 1,
                    font: font(crate::ui::theme::UI_FONT),
                    color: black(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                });
            let rt_font_size = (projection.font_size * 0.56).max(px(9.));
            let mut shaped_segs = Vec::with_capacity(ruby_segs.len());
            let mut total_w = px(0.);
            for seg in ruby_segs {
                let mut base_run = base_run_tpl.clone();
                base_run.len = seg.base_text.len();
                let mut rt_run = base_run_tpl.clone();
                rt_run.len = seg.rt_text.len();
                rt_run.color = rt_run.color.opacity(0.85);
                let base_shaped = if seg.base_text.is_empty() {
                    WrappedLine::default()
                } else {
                    shape_unwrapped_line(
                        window.text_system(),
                        SharedString::from(seg.base_text.clone()),
                        projection.font_size,
                        &[base_run],
                    )
                };
                let rt_shaped = if seg.rt_text.is_empty() {
                    WrappedLine::default()
                } else {
                    shape_unwrapped_line(
                        window.text_system(),
                        SharedString::from(seg.rt_text.clone()),
                        rt_font_size,
                        &[rt_run],
                    )
                };
                let base_w = base_shaped.unwrapped_layout.width;
                let rt_w = rt_shaped.unwrapped_layout.width;
                let slot_w = base_w.max(rt_w) + px(2.);
                let base_ascent = base_shaped.unwrapped_layout.ascent;
                let base_descent = base_shaped.unwrapped_layout.descent;
                let base_baseline =
                    (projection.line_height - base_ascent - base_descent) / 2. + base_ascent;
                let base_y = norm_baseline - base_baseline;
                let rt_h = (rt_shaped.unwrapped_layout.ascent + rt_shaped.unwrapped_layout.descent)
                    .max(rt_font_size);
                // 注音基线底部紧贴基字顶部上方 1px，必要时由 `extra_top` 抬高子行。
                let rt_y = norm_baseline - base_ascent - rt_h - px(1.);
                shaped_segs.push(ShapedRubySeg {
                    base: base_shaped,
                    rt: rt_shaped,
                    base_x: (slot_w - base_w) * 0.5,
                    rt_x: (slot_w - rt_w) * 0.5,
                    base_y,
                    rt_y,
                    rt_h,
                    slot_w,
                });
                total_w += slot_w;
            }
            seg_pieces.push(PreparedPiece {
                range: group_range,
                inset,
                kind: PreparedKind::Ruby(shaped_segs, total_w),
            });
            continue;
        }
        if let Some(meta) = inline_pic {
            const TABLE_PICTURE_MEASURE_MAX_W: f32 = 520.0;
            let max_w = if text_width == Pixels::MAX {
                TABLE_PICTURE_MEASURE_MAX_W * meta.zoom_scale.max(0.25)
            } else {
                f32::from(text_width)
            };
            let (pw, ph) = super::layout::table_picture_box_sized(
                meta.probed_size,
                meta.sizing,
                max_w,
                meta.zoom_scale,
            );
            seg_pieces.push(PreparedPiece {
                range: group_range,
                inset,
                kind: PreparedKind::InlinePic(meta.clone(), px(pw), px(ph)),
            });
            continue;
        }
        if let Some(image) = formula {
            const MATH_INLINE_MAX_H: f32 = 240.0;
            let total_h = f32::from(image.ascent + image.descent).max(1.0);
            let approx_zoom =
                (f32::from(projection.font_size) / crate::ui::theme::metrics::BODY_SIZE).max(0.25);
            let max_inline_h = (MATH_INLINE_MAX_H * approx_zoom).max(64.0);
            let width_scale = if text_width == Pixels::MAX {
                1.0
            } else {
                (f32::from(text_width) / f32::from(image.width).max(1.0)).min(1.0)
            };
            let height_scale = (max_inline_h / total_h).min(1.0);
            let scale = width_scale.min(height_scale).max(0.01);
            let width = image.width * scale;
            let y_offset = norm_baseline - image.ascent * scale;
            seg_pieces.push(PreparedPiece {
                range: group_range,
                inset,
                kind: PreparedKind::Formula(image, scale, width, y_offset),
            });
            continue;
        }
        let chunk_source_icon = projection
            .source_picture_icons
            .iter()
            .find(|(r, _)| r.start == group_range.start)
            .map(|(_, meta)| {
                let slot_w = px((f32::from(projection.font_size) * 0.95).round() + 2.);
                (meta.clone(), slot_w)
            });
        let chunk_font_size = projection.font_size * rs.scale;
        let rem_runs = slice_runs(&run_offsets, group_range.start, group_range.end);
        let slice = &display[group_range.start..group_range.end];
        let shaped = shape_unwrapped_line(
            window.text_system(),
            SharedString::from(slice.to_owned()),
            chunk_font_size,
            &rem_runs,
        );
        let shaped_layout = &shaped.unwrapped_layout;
        let chunk_baseline =
            (projection.line_height - shaped_layout.ascent - shaped_layout.descent) / 2.
                + shaped_layout.ascent;
        let y_offset = norm_baseline - chunk_baseline + projection.font_size * rs.y_shift;
        seg_pieces.push(PreparedPiece {
            range: group_range,
            inset,
            kind: PreparedKind::Text {
                shaped,
                font_size: chunk_font_size,
                y_offset,
                source_pic_icon: chunk_source_icon,
            },
        });
    }
    if !seg_pieces.is_empty() {
        shape_rich_segment(
            seg_pieces,
            seg_start.unwrap_or(0),
            seg_end,
            if is_first_segment {
                projection.first_line_indent
            } else {
                px(0.)
            },
            projection,
            &run_offsets,
            &object_ranges,
            norm_baseline,
            text_width,
            window,
            &mut flush_subline,
            &mut sublines,
        );
    }
    while let Some(&br) = projection.hard_breaks.get(break_idx) {
        if sublines.is_empty() {
            push_empty_subline(&mut sublines, br.min(display.len()));
        }
        push_empty_subline(&mut sublines, br.min(display.len()));
        break_idx += 1;
    }
    sublines
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use gpui::{FontWeight, Hsla, TextRun, px, rgb};
    use pumice_core::{Markdown, MarkdownOptions};

    use super::{
        Projection, ProjectionOptions, RunScale, should_draw_heading_underline,
    };
    use crate::features::editor::layout::RenderMode;
    use crate::ui::theme::{self, EditorScale, Theme, metrics};

    fn safe_split_at(text: &str, max_width: f32, break_all: &[Range<usize>]) -> usize {
        let units = pumice_core::wrap::grapheme_units(text, break_all, &[]);
        let items: Vec<pumice_core::wrap::BreakItem> = units
            .iter()
            .map(|u| {
                let slice = &text[u.byte_range.clone()];
                let w = if slice.chars().next().is_some_and(|ch| ch.is_ascii()) {
                    1.0
                } else {
                    1.0
                };
                pumice_core::wrap::BreakItem::new(w, u.legal_break_before, u.is_whitespace)
            })
            .collect();
        let end = pumice_core::wrap::choose_break_index(&items, 0, max_width);
        units[end - 1].byte_range.end
    }

    #[test]
    fn rich_wrap_fills_line_after_space_in_chinese_paragraph() {
        let text = format!("{} {}", "中".repeat(12), "文".repeat(24));
        let split = safe_split_at(&text, 30.0, &[]);
        assert_eq!(
            &text[..split],
            format!("{} {}", "中".repeat(12), "文".repeat(17))
        );
    }

    #[test]
    fn rich_wrap_aligns_with_typora_word_break_normal_and_overflow_wrap() {
        assert_eq!(safe_split_at("short paragraphs", 12.0, &[]), "short ".len());
        // 对标 Typora `word-break: normal; overflow-wrap: break-word`：前缀后有合法空格断点时先换行，超长词从下一行顶格硬断。
        assert_eq!(
            safe_split_at("aaa aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", 12.0, &[]),
            "aaa ".len()
        );
        // 整行无合法断点时按字形硬断。
        assert_eq!(safe_split_at("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", 12.0, &[]), 12);
    }

    #[test]
    fn plain_wrap_detects_unsafe_fullwidth_colon_and_break_all_urls() {
        let repro = "超长单行（测自动换行开关 vs 横向滚动，以及横向滚动条是否劫持垂直滚轮）：0123456789_ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let full_colon = repro.find('：').unwrap();
        let zero = repro.find('0').unwrap();
        assert!(pumice_core::wrap::has_unsafe_break(repro, &[full_colon], &[], &[]));
        assert!(!pumice_core::wrap::has_unsafe_break(repro, &[zero], &[], &[]));

        let url_line = "标签：https://example.com/api/v2/very/long/segment/abcdefghijklmnopqrstuvwxyz";
        let url_start = url_line.find("https://").unwrap();
        let slash_at = url_line.find("/api").unwrap();
        assert!(pumice_core::wrap::has_unsafe_break(
            url_line,
            &[url_start],
            &[url_start..url_line.len()],
            &[]
        ));
        assert!(pumice_core::wrap::has_unsafe_break(
            url_line,
            &[slash_at],
            &[],
            &[]
        ));
    }

    #[test]
    fn break_all_ranges_populated_only_in_live_mode_for_urls_and_revealed_images() {
        let md_text = "访问 [官网](https://example.com/long/path) 与 https://bare.example.com";
        let md = Markdown::parse(md_text);
        let live = project(md_text, RenderMode::Live, &[]);
        assert!(!live.break_all_ranges.is_empty());
        let src = project(md_text, RenderMode::Source, &[]);
        assert!(src.break_all_ranges.is_empty());
        let code = Projection::new(
            md_text,
            0,
            Some(&md),
            &[],
            None,
            RenderMode::Live,
            true,
            &[],
            None,
            None,
            None,
            &theme::light(),
            EditorScale::default(),
            &[],
            None,
        );
        assert!(code.break_all_ranges.is_empty());

        let img_text = "图 ![alt](https://example.com/very/long/image.png)";
        let img_md = Markdown::parse(img_text);
        let img_range = img_md.pictures[0].range.clone();
        let img_live = project(img_text, RenderMode::Live, &[img_range]);
        assert!(!img_live.break_all_ranges.is_empty());
    }

    #[test]
    fn emoji_keycap_and_vs16_sequences_use_emoji_font_without_breaking_zwj() {
        let src = "**序列**：1️⃣、#️⃣、*️⃣、1\u{20E3}、©️、®️、™️、©、1、#、👨🏻‍⚖️、❤️‍🔥";
        let md = Markdown::parse(src);
        let theme = theme::light();
        let scale = EditorScale::default();
        for mode in [RenderMode::Live, RenderMode::Source] {
            let proj = Projection::new_with_options(
                src,
                0,
                Some(&md),
                &[],
                None,
                mode,
                false,
                &[],
                None,
                None,
                None,
                &theme,
                scale,
                &[],
                None,
                ProjectionOptions::default(),
            );
            let font_of = |needle: &str| {
                let target = proj.display.find(needle).unwrap();
                let mut pos = 0;
                for run in &proj.runs {
                    let end = pos + run.len;
                    if pos <= target && target < end {
                        return (run.font.family.to_string(), &proj.display[pos..end]);
                    }
                    pos = end;
                }
                panic!("missing run for {needle}");
            };
            for seq in ["1️⃣", "#️⃣", "*️⃣", "1\u{20E3}", "©️", "®️", "™️", "👨🏻‍⚖️", "❤️‍🔥"] {
                let (family, slice) = font_of(seq);
                assert_eq!(family, metrics::EMOJI_FONT, "{mode:?} {seq:?}");
                assert_eq!(slice, seq, "{mode:?} {seq:?} should stay in one run");
            }
            for plain in ["、©、", "、1、", "、#、"] {
                let at = proj.display.find(plain).unwrap() + "、".len();
                let mut pos = 0;
                let mut found = None;
                for run in &proj.runs {
                    let end = pos + run.len;
                    if pos <= at && at < end {
                        found = Some(run.font.family.to_string());
                        break;
                    }
                    pos = end;
                }
                assert_ne!(found.as_deref(), Some(metrics::EMOJI_FONT), "{mode:?} {plain:?}");
            }
        }
        // 单独星号与代码内按键序列对照。
        let plain_star = Projection::new_with_options(
            "a * b",
            0,
            None,
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            scale,
            &[],
            None,
            ProjectionOptions::default(),
        );
        assert!(plain_star.runs.iter().all(|r| r.font.family.as_ref() != metrics::EMOJI_FONT));
        // 代码块同样适用。
        let code = Projection::new_with_options(
            "let x = \"1️⃣ #️⃣\";",
            0,
            None,
            &[],
            None,
            RenderMode::Live,
            true,
            &[],
            None,
            None,
            None,
            &theme,
            scale,
            &[],
            None,
            ProjectionOptions::default(),
        );
        let mut pos = 0;
        let mut emoji_slices = Vec::new();
        for run in &code.runs {
            let end = pos + run.len;
            if run.font.family.as_ref() == metrics::EMOJI_FONT {
                emoji_slices.push(&code.display[pos..end]);
            }
            pos = end;
        }
        assert_eq!(emoji_slices, vec!["1️⃣", "#️⃣"]);
    }

    #[test]
    fn tab_expansion_aligns_display_columns_and_preserves_source_mapping() {
        let src = "Tab 分隔：`colA\tcolB\tcolC\tcolD`";
        let md = Markdown::parse(src);
        let theme = theme::light();
        let scale = EditorScale::default();
        let opts = ProjectionOptions {
            tab_size: 4,
            ..ProjectionOptions::default()
        };
        let live = Projection::new_with_options(
            src,
            0,
            Some(&md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            scale,
            &[],
            None,
            opts,
        );
        // Live: `Tab ` (4) + `分隔：` (6) + `colA` (4) = 14 → 补 2 格到 16；colB/colC 均停在 4 的倍数 → 各补 4 格。
        assert_eq!(live.display.as_ref(), "Tab 分隔：colA  colB    colC    colD");
        assert_eq!(live.collapsed_replacements().count(), 0);
        let first_tab = src.find('\t').unwrap();
        let d_start = live.display_index(first_tab);
        let d_end = live.display_index(first_tab + 1);
        assert_eq!(d_end - d_start, 2);
        assert_eq!(live.source_index(d_start), first_tab);
        assert_eq!(live.source_index(d_start + 1), first_tab);
        assert_eq!(live.source_index(d_end), first_tab + 1);
        assert_eq!(live.code_spans().len(), 1);
        assert_eq!(
            &live.display[live.code_spans()[0].clone()],
            "colA  colB    colC    colD"
        );

        let source = Projection::new_with_options(
            src,
            0,
            Some(&md),
            &[],
            None,
            RenderMode::Source,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            scale,
            &[],
            None,
            opts,
        );
        // Source: `Tab ` (4) + `分隔：` (6) + `` ` `` (1) + `colA` (4) = 15 → 补 1 格到 16；后续各补 4 格。
        assert_eq!(source.display.as_ref(), "Tab 分隔：`colA colB    colC    colD`");
        let src_tab = src.find('\t').unwrap();
        let s_d_start = source.display_index(src_tab);
        assert_eq!(source.display_index(src_tab + 1) - s_d_start, 1);
        assert_eq!(source.source_index(s_d_start), src_tab);

        let code = Projection::new_with_options(
            "a\tb\tcd\te",
            0,
            None,
            &[],
            None,
            RenderMode::Live,
            true,
            &[],
            None,
            None,
            None,
            &theme,
            scale,
            &[],
            None,
            opts,
        );
        assert_eq!(code.display.as_ref(), "a   b   cd  e");

        let custom = Projection::new_with_options(
            "a\tb",
            0,
            None,
            &[],
            None,
            RenderMode::Source,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            scale,
            &[],
            None,
            ProjectionOptions {
                tab_size: 2,
                ..ProjectionOptions::default()
            },
        );
        assert_eq!(custom.display.as_ref(), "a b");
    }

    fn project_with(
        text: &str,
        mode: RenderMode,
        revealed: &[Range<usize>],
        options: MarkdownOptions,
    ) -> Projection {
        let theme = theme::light();
        let parsed = Markdown::parse_with(text, options);
        Projection::new(
            text,
            0,
            Some(&parsed),
            revealed,
            None,
            mode,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            super::EditorScale::default(),
            &[],
            None,
        )
    }

    fn project(text: &str, mode: RenderMode, revealed: &[Range<usize>]) -> Projection {
        project_with(text, mode, revealed, MarkdownOptions::default())
    }

    fn runs_of(projection: &Projection) -> Vec<(String, Hsla, bool)> {
        let mut offset = 0;
        projection
            .runs
            .iter()
            .map(|run| {
                let text = projection.display[offset..offset + run.len].to_owned();
                offset += run.len;
                (text, run.color, run.underline.is_some())
            })
            .collect()
    }

    #[test]
    fn live_mode_hides_markers_and_source_mode_keeps_them_dimmed() {
        let theme = theme::light();
        let dim: Hsla = theme.text.muted.into();
        let body: Hsla = theme.text.primary.into();
        let text = "# 标题";

        let live = project(text, RenderMode::Live, &[]);
        assert_eq!(live.display.as_ref(), "标题");
        assert!(live.runs.iter().all(|run| run.color != dim));

        let source = project(text, RenderMode::Source, &[]);
        assert_eq!(source.display.as_ref(), "# 标题");
        assert_eq!(source.runs[0].len, 2);
        assert_eq!(source.runs[0].color, dim);
        assert!(source.font_size > px(metrics::BODY_SIZE));
        assert_eq!(source.runs[1].font.weight, theme.heading_weight(1));
        assert_eq!(source.runs[1].color, body);
    }

    #[test]
    fn heading_focus_preserves_inline_preview() {
        for level in 1..=6 {
            let hashes = "#".repeat(level);
            let text = format!("{hashes} 安装**步骤** {hashes}");
            let md = Markdown::parse(&text);
            let prefix = md.heading_prefix_range(0, &text).unwrap();
            let live = project(&text, RenderMode::Live, &[prefix]);
            assert_eq!(live.display.as_ref(), format!("{hashes} 安装步骤"));
            let preview = project(&text, RenderMode::Live, &[]);
            assert_eq!(preview.display.as_ref(), "安装步骤");
            assert_eq!(live.line_height, preview.line_height);
        }
    }

    #[test]
    fn trailing_blanks_keep_width_and_source_mapping() {
        let text = format!("# 吴鸿荣{}", " ".repeat(4));
        let visible = format!("吴鸿荣{}", " ".repeat(4));
        let parsed = Markdown::parse(&text);
        let theme = theme::light();
        let project_row = |mode: RenderMode| {
            Projection::new(
                &text,
                0,
                Some(&parsed),
                &[],
                None,
                mode,
                false,
                &[],
                None,
                None,
                None,
                &theme,
                super::EditorScale::default(),
                &[],
                None,
            )
        };

        let live = project_row(RenderMode::Live);
        assert_eq!(live.display.as_ref(), visible);
        assert_eq!(live.source_end, text.len());
        // 行尾空格应保留在显示文本中，光标落在空格之后映射到显示末尾。
        assert_eq!(live.display_index(text.len()), live.display.len());
        assert!(live.display_index(text.len() - 1) < live.display_index(text.len()));

        let source = project_row(RenderMode::Source);
        assert_eq!(source.display.as_ref(), text);
        assert_eq!(source.display_index(text.len()), text.len());
        assert_eq!(source.source_index(text.len()), text.len());
    }

    #[test]
    fn revealed_inline_markers_are_muted_in_live_mode() {
        let body: Hsla = theme::light().text.muted.into();
        let text = "**标题**";
        let revealed = [0..text.len()];
        let live = project(text, RenderMode::Live, &revealed);
        assert_eq!(live.display.as_ref(), text);
        assert_eq!(live.runs[0].color, body);

        for em in ["*斜体*", "_斜体_"] {
            let em_live = project(em, RenderMode::Live, &[0..em.len()]);
            assert_eq!(em_live.display.as_ref(), em);
            assert_eq!(em_live.runs[0].font.style, gpui::FontStyle::Normal);
            assert_eq!(em_live.runs[1].font.style, gpui::FontStyle::Italic);
            assert_eq!(em_live.runs[2].font.style, gpui::FontStyle::Normal);
        }
    }

    #[test]
    fn revealed_link_dims_url_but_keeps_label_accent() {
        let theme = theme::light();
        let accent: Hsla = theme.accent.primary.into();
        let dim: Hsla = theme.text.muted.into();
        let text = "[文档](https://example.com)";
        let revealed = [0..text.len()];
        let projection = project(text, RenderMode::Live, &revealed);
        assert_eq!(projection.display.as_ref(), text);

        let runs = runs_of(&projection);
        let label = runs.iter().find(|(text, _, _)| text == "文档").unwrap();
        assert_eq!(label.1, accent);
        assert!(label.2);
        let url = runs
            .iter()
            .find(|(text, _, _)| text.starts_with(']'))
            .expect("URL 应单独成段");
        assert_eq!(url.1, dim);
        assert!(!url.2);
    }

    #[test]
    fn revealed_linked_image_matches_typora_link_and_url_styling() {
        let theme = theme::light();
        let accent: Hsla = theme.accent.primary.into();
        let dim: Hsla = theme.text.muted.into();
        let text = "前 [![可点击的图片链接][img-badge]](https://typora.io)\n\n[img-badge]: https://example.com/badge.png";
        let md = Markdown::parse(text);
        let line_end = text.find('\n').unwrap();
        let pic = md.pictures[0].range.clone();
        let link = md.links[0].range.clone();
        let revealed = [link, pic.clone()];
        let projection = Projection::new(
            &text[..line_end],
            0,
            Some(&md),
            &revealed,
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        let runs = runs_of(&projection);
        let open_bracket = runs.iter().find(|(s, _, _)| s == "[").unwrap();
        assert_eq!(open_bracket.1, dim);
        assert!(!open_bracket.2);

        let img_syntax = runs
            .iter()
            .find(|(s, _, _)| s.contains("![可点击的图片链接][img-badge]"))
            .expect("展开态图片语法应保留");
        assert_eq!(img_syntax.1, accent);
        assert!(img_syntax.2);

        let close_paren_prefix = runs.iter().find(|(s, _, _)| s == "](").unwrap();
        assert_eq!(close_paren_prefix.1, dim);
        assert!(!close_paren_prefix.2);

        let url = runs
            .iter()
            .find(|(s, _, _)| s == "https://typora.io")
            .expect("链接 URL 应高亮并带下划线");
        assert_eq!(url.1, accent);
        assert!(url.2);

        let close_paren = runs.iter().find(|(s, _, _)| s == ")").unwrap();
        assert_eq!(close_paren.1, dim);
        assert!(!close_paren.2);
    }

    #[test]
    fn revealed_standalone_inline_image_has_no_underline() {
        let theme = theme::light();
        let primary: Hsla = theme.text.primary.into();
        let text = "前 ![徽章](https://example.com/a.png) 后";
        let md = Markdown::parse(text);
        let pic = md.pictures[0].range.clone();
        let revealed = [pic];
        let projection = project(text, RenderMode::Live, &revealed);
        let runs = runs_of(&projection);
        let img_syntax = runs
            .iter()
            .find(|(s, _, _)| s.contains("![徽章]"))
            .expect("独立行内图片展开态语法应保留");
        assert_eq!(img_syntax.1, primary);
        assert!(!img_syntax.2);
        let img_offset = projection.display.find("![徽章]").unwrap();
        let mut cur = 0;
        let img_run = projection
            .runs
            .iter()
            .find(|r| {
                let hit = cur <= img_offset && img_offset < cur + r.len;
                cur += r.len;
                hit
            })
            .expect("应存在图片语法 run");
        assert_eq!(img_run.color, primary);
        assert_eq!(img_run.font.family.as_ref(), theme.mono());
    }

    #[test]
    fn linked_picture_url_stays_underlined_across_rows_and_uses_normal_scale() {
        let theme = theme::light();
        let accent = Hsla::from(theme.accent.primary);
        let text = "前 <sup>[![图](local.png)](https://example.com/a(b)\n \"标题\")</sup> 后";
        let md = Markdown::parse_with(text, MarkdownOptions::all());
        let revealed = [md.links[0].range.clone(), md.pictures[0].range.clone()];
        let url = md.links[0].destination.clone().unwrap();
        // 模拟 URL 在两个显示分片上分别投影，闭合括号在下一物理行。
        let middle = url.start + "https://".len();
        for span in [url.start..middle, middle..url.end] {
            let projection = Projection::new(
                &text[span.clone()],
                span.start,
                Some(&md),
                &revealed,
                None,
                RenderMode::Live,
                false,
                &[],
                None,
                None,
                None,
                &theme,
                EditorScale::default(),
                &[],
                None,
            );
            assert_eq!(projection.display.as_ref(), &text[span]);
            assert!(projection.runs.iter().all(|run| run.color == accent && run.underline.is_some()));
            assert!(!projection.has_scaled_runs());
        }
    }

    #[test]
    fn escapes_and_entities_render_decoded_text() {
        let theme = theme::light();
        let mark_bg: Hsla = theme.markdown.mark_bg.into();
        let text = "\\*高亮==甲==&amp;";

        let live = project_with(text, RenderMode::Live, &[], MarkdownOptions::all());
        assert_eq!(live.display.as_ref(), "*高亮甲&");
        assert!(live.runs.iter().any(|run| run.background_color == Some(mark_bg)));

        let source = project_with(text, RenderMode::Source, &[], MarkdownOptions::all());
        assert_eq!(source.display.as_ref(), text);
    }

    #[test]
    fn replacement_projection_expands_in_place_and_maps_utf8_boundaries() {
        let text = "前\\*&copy;&#20013;&#x1F680;&NotEqualTilde;&caps;后";
        let md = Markdown::parse(text);
        let raw_ranges: Vec<_> = md
            .replacements
            .iter()
            .map(|item| item.range.clone())
            .collect();
        let collapsed = project(text, RenderMode::Live, &[]);
        assert_eq!(collapsed.display.as_ref(), "前*©中🚀≂\u{0338}∩\u{fe00}后");
        assert_eq!(collapsed.collapsed_replacements().count(), raw_ranges.len());

        // &caps; 的原文和两个 Unicode 码点都占六字节，折叠时仍应作为一个标记命中。
        let (caps, displayed) = collapsed.collapsed_replacements().last().unwrap();
        assert_eq!(caps.len(), displayed.len());
        assert_eq!(collapsed.display_index(caps.start + 3), displayed.start);
        assert_eq!(collapsed.source_index(displayed.start + 3), caps.start);
        assert_eq!(collapsed.source_index(displayed.end), caps.end);

        let expanded = project(text, RenderMode::Live, &raw_ranges);
        assert_eq!(
            expanded.display.as_ref(),
            "前\\*©&copy;中&#20013;🚀&#x1F680;≂\u{0338}&NotEqualTilde;∩\u{fe00}&caps;后"
        );
        assert_eq!(expanded.collapsed_replacements().count(), 0);
        for item in &md.replacements[1..] {
            let editable = expanded.display_index(item.range.start);
            let preview = editable - item.text.len();
            let end = editable + item.range.len();
            assert_eq!(&expanded.display[preview..editable], item.text);
            assert_eq!(&expanded.display[editable..end], &text[item.range.clone()]);
            assert_eq!(expanded.source_index(end), item.range.end);
            assert_eq!(expanded.display_range(&item.range), editable..end);
            assert_eq!(expanded.display_range(&(0..item.range.start)).end, preview);
            // 多码点预览的每个字节都命中同一个源码起点，包含和 `&` 相接的边界。
            for display in preview..=editable {
                assert_eq!(expanded.source_index(display), item.range.start);
            }
        }
        for source in text.char_indices().map(|(source, _)| source).chain([text.len()]) {
            assert_eq!(expanded.source_index(expanded.display_index(source)), source);
        }

        let source = project(text, RenderMode::Source, &raw_ranges);
        assert_eq!(source.display.as_ref(), text);
        assert_eq!(source.collapsed_replacements().count(), 0);
        for (index, _) in text.char_indices() {
            assert_eq!(source.display_index(index), index);
            assert_eq!(source.source_index(index), index);
        }
        let one = project(text, RenderMode::Live, &raw_ranges[1..2]);
        assert_eq!(one.display.as_ref(), "前*©&copy;中🚀≂\u{0338}∩\u{fe00}后");
    }

    #[test]
    fn revealed_replacement_source_keeps_its_color_across_find_and_ime_boundaries() {
        let text = "前\\*&copy;后";
        let md = Markdown::parse(text);
        let revealed: Vec<_> = md
            .replacements
            .iter()
            .map(|item| item.range.clone())
            .collect();
        let entity = &revealed[1];
        let hit = entity.start..entity.start + 3;
        let marked = entity.start + 2..entity.end - 1;

        for theme in [theme::light(), theme::dark()] {
            let projection = Projection::new(
                text,
                0,
                Some(&md),
                &revealed,
                Some(&marked),
                RenderMode::Live,
                false,
                &[],
                None,
                None,
                None,
                &theme,
                EditorScale::default(),
                std::slice::from_ref(&hit),
                Some(&hit),
            );
            assert_eq!(projection.display.as_ref(), "前\\*©&copy;后");
            let primary = Hsla::from(theme.text.primary);
            let muted = Hsla::from(theme.text.muted);
            assert_eq!(
                runs_of(&projection),
                [
                    ("前".into(), primary, false),
                    ("\\".into(), muted, false),
                    ("*".into(), primary, false),
                    ("©".into(), primary, false),
                    ("&c".into(), muted, false),
                    ("o".into(), muted, true),
                    ("py".into(), muted, true),
                    (";".into(), muted, false),
                    ("后".into(), primary, false),
                ]
            );
            assert_eq!(projection.runs[3].background_color, None);
            assert_eq!(
                projection.runs[4].background_color,
                Some(theme.states.find_current.into())
            );
            assert_eq!(projection.hit_spans, ["前\\*©".len().."前\\*©&co".len()]);
            assert_eq!(projection.display_index(marked.start), "前\\*©&c".len());
            assert_eq!(projection.display_index(marked.end), "前\\*©&copy".len());
        }
    }

    #[test]
    fn alert_text_matches_paragraph_in_light_and_dark_themes() {
        let text = concat!(
            "> [!NOTE]\n> 正文 [链接](https://example.com) ==高亮==\n\n",
            "> [!TIP]\n> 正文\n\n> [!IMPORTANT]\n> 正文\n\n",
            "> [!WARNING]\n> 正文\n>\n> > 引用\n\n> [!CAUTION]\n> 正文\n\n",
            "> 引用\n>\n> > [!NOTE]\n> > 正文",
        );
        let md = Markdown::parse_with(text, MarkdownOptions::all());
        assert_eq!(md.alerts.len(), 6);
        for theme in [theme::light(), theme::dark()] {
            let mut offset = 0;
            let mut body_count = 0;
            let mut quote_count = 0;
            for line in text.split_inclusive('\n') {
                let projected = Projection::new(
                    line.trim_end_matches('\n'),
                    offset,
                    Some(&md),
                    &[],
                    None,
                    RenderMode::Live,
                    false,
                    &[],
                    None,
                    None,
                    None,
                    &theme,
                    EditorScale::default(),
                    &[],
                    None,
                );
                offset += line.len();
                for (part, color, _) in runs_of(&projected) {
                    match part.trim() {
                        "正文" => {
                            assert_eq!(color, Hsla::from(theme.text.primary));
                            body_count += 1;
                        }
                        "引用" => {
                            assert_eq!(color, Hsla::from(theme.text.secondary));
                            quote_count += 1;
                        }
                        "链接" => assert_eq!(color, Hsla::from(theme.accent.primary)),
                        "高亮" => assert_eq!(color, Hsla::from(theme.markdown.mark_fg)),
                        _ => {}
                    }
                }
            }
            assert_eq!((body_count, quote_count), (6, 2));
        }
    }

    #[test]
    fn heading_strikethrough_uses_heading_weight_and_scales_its_stroke() {
        let scale = EditorScale::default();
        let theme = theme::light();
        for level in 1..=6 {
            let hashes = "#".repeat(level as usize);
            let live = project(
                &format!("{hashes} 标题 ~~甲~~ <del>乙</del>"),
                RenderMode::Live,
                &[],
            );
            let (size, _) = scale.heading(level);
            assert_eq!(live.display.as_ref(), "标题 甲 乙");
            assert_eq!(live.font_size, px(size));
            let strokes: Vec<_> = live
                .runs
                .iter()
                .filter_map(|run| {
                    run.strikethrough
                        .as_ref()
                        .map(|strike| (run.font.weight, strike.thickness))
                })
                .collect();
            let expected = (theme.heading_weight(level), px(size / scale.body_size()));
            assert_eq!(strokes, vec![expected; 2]);
        }
    }

    #[test]
    fn explicit_underline_keeps_its_thickness_on_a_link() {
        let theme = theme::light();
        for (text, thickness, color) in [
            ("<u>文字</u>", 1.5, theme.text.primary),
            ("<u>[文字](https://example.com)</u>", 1.5, theme.accent.primary),
            ("[<u>文字</u>](https://example.com)", 1.5, theme.accent.primary),
            ("[文字](https://example.com)", 1., theme.accent.primary),
        ] {
            let live = project(text, RenderMode::Live, &[]);
            assert_eq!(live.display.as_ref(), "文字");
            let underline = live.runs[0].underline.as_ref().unwrap();
            assert_eq!(underline.thickness, px(thickness));
            assert_eq!(underline.color, Some(Hsla::from(color)));
        }
    }

    #[test]
    fn inline_styles_match_typora_scaling_and_colors() {
        let theme = theme::light();
        let text = "~~删除线~~ X^2^ H~2~O `code` <kbd>P</kbd> <u>下划线</u>";
        let live = project_with(text, RenderMode::Live, &[], MarkdownOptions::all());
        assert_eq!(live.display.as_ref(), "删除线 X2 H2O code P 下划线");
        assert!(live.has_scaled_runs());

        let strike_run = &live.runs[0];
        assert!(strike_run.strikethrough.is_some());
        assert_eq!(strike_run.color, Hsla::from(theme.text.primary));

        let ul_run = live.runs.last().unwrap();
        assert_eq!(
            ul_run.underline.as_ref().and_then(|u| u.color),
            Some(Hsla::from(theme.text.primary))
        );

        assert!(
            live.run_scales
                .iter()
                .any(|s| (s.scale - metrics::SUP_SUB_SCALE).abs() < 0.001 && s.y_shift < 0.)
        );
        assert!(
            live.run_scales
                .iter()
                .any(|s| (s.scale - metrics::SUP_SUB_SCALE).abs() < 0.001 && s.y_shift > 0.)
        );
        assert!(
            live.run_scales
                .iter()
                .any(|s| (s.scale - metrics::INLINE_CODE_SCALE).abs() < 0.001)
        );
        assert!(
            live.run_scales
                .iter()
                .any(|s| (s.scale - metrics::KBD_SCALE).abs() < 0.001)
        );
    }

    #[test]
    fn focusing_nested_inline_styles_reveals_all_layers_in_live_mode() {
        let text = "前 ***粗斜体*** 与 ~~**<u>混合</u>**~~ 后";
        let md = Markdown::parse(text);

        let bi_start = text.find("***粗斜体***").unwrap();
        let bi_end = bi_start + "***粗斜体***".len();
        for pos in [bi_start, bi_start + 1, text.find('斜').unwrap(), bi_end] {
            let proj = project(text, RenderMode::Live, &md.inline_owners_at(pos));
            assert_eq!(proj.display.as_ref(), "前 ***粗斜体*** 与 混合 后");
        }

        let mix_start = text.find("~~**<u>混合</u>**~~").unwrap();
        let mix_end = mix_start + "~~**<u>混合</u>**~~".len();
        for pos in [mix_start, mix_start + 2, text.find('混').unwrap(), mix_end - 1, mix_end] {
            let proj = project(text, RenderMode::Live, &md.inline_owners_at(pos));
            assert_eq!(proj.display.as_ref(), "前 粗斜体 与 ~~**<u>混合</u>**~~ 后");
        }
    }

    #[test]
    fn source_mode_dims_code_fences_and_clears_code_background() {
        let theme = theme::light();
        let dim: Hsla = theme.text.muted.into();

        let fence = project("```rust", RenderMode::Source, &[]);
        assert_eq!(fence.display.as_ref(), "```rust");
        assert!(fence.runs.iter().all(|run| run.color == dim));
        assert!(fence.runs.iter().all(|run| run.background_color.is_none()));

        let inline = project("`code`", RenderMode::Source, &[]);
        assert!(inline.code_spans().is_empty());
        assert!(inline.runs.iter().all(|run| run.background_color.is_none()));
        assert_eq!(inline.display.as_ref(), "`code`");

        let fenced = "```rust\nlet x = 1;\n```";
        let md = Markdown::parse(fenced);
        let body_start = fenced.find("let").unwrap();
        let body_end = fenced.find("\n```").unwrap();
        let body_proj = Projection::new(
            &fenced[body_start..body_end],
            body_start,
            Some(&md),
            &[],
            None,
            RenderMode::Source,
            true,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        assert!(body_proj.runs.iter().all(|run| run.background_color.is_none()));
    }

    #[test]
    fn live_alert_header_hides_tag_by_default_and_reveals_editable_tag_when_expanded() {
        let text = "> [!NOTE]\n> 正文";
        let md = Markdown::parse(text);
        let line0_end = text.find('\n').unwrap();
        let line0 = &text[..line0_end];
        let theme = theme::light();

        let collapsed = Projection::new(
            line0,
            0,
            Some(&md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        assert_eq!(collapsed.display.as_ref(), "");
        assert!((f32::from(collapsed.font_size) - 14.4).abs() < 0.01);

        let expanded = Projection::new(
            line0,
            0,
            Some(&md),
            &[md.alerts[0].tag.clone()],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        assert_eq!(expanded.display.as_ref(), "[!NOTE]");
    }

    #[test]
    fn live_mode_keeps_pending_fence_visible_with_muted_delimiter_and_plain_lang() {
        let theme = theme::light();
        let dim: Hsla = theme.text.muted.into();
        let primary: Hsla = theme.text.primary.into();

        let proj = project("```rust", RenderMode::Live, &[]);
        assert_eq!(proj.display.as_ref(), "```rust");
        assert!(proj.code_spans().is_empty());
        assert_eq!(proj.runs.len(), 2);
        assert_eq!(proj.runs[0].len, 3);
        assert_eq!(proj.runs[0].color, dim);
        assert_eq!(proj.runs[1].len, 4);
        assert_eq!(proj.runs[1].color, primary);
    }

    #[test]
    fn heading_underline_draws_for_h1_and_h2_last_row() {
        assert!(should_draw_heading_underline(Some(1), true, false));
        assert!(should_draw_heading_underline(Some(2), true, false));
        assert!(!should_draw_heading_underline(Some(1), false, false));
        assert!(!should_draw_heading_underline(Some(2), false, false));
        assert!(!should_draw_heading_underline(Some(1), true, true));
        for level in 3..=6 {
            assert!(!should_draw_heading_underline(Some(level), true, false));
        }
        assert!(!should_draw_heading_underline(None, true, false));
    }

    #[test]
    fn table_cell_styling_highlights_selected_text_and_inline_code() {
        let theme = theme::dark();
        let text = "`Ctrl+/` 后体验断崖";
        let mut projection = project(text, RenderMode::Live, &[]);
        let full = 0..text.len();
        let selection =
            projection.apply_cell_styling(theme.text.secondary, false, Some(&full), &theme);
        assert_eq!(projection.display.as_ref(), "Ctrl+/ 后体验断崖");
        assert!(projection.runs.len() >= 2);
        assert_eq!(selection, Some(0..projection.display.len()));
        assert_eq!(projection.code_spans(), &[0..6]);
        // 选区由富文本渲染层复用正文选区几何绘制，不再污染 run.background_color。
        assert!(projection.runs.iter().all(|run| run.background_color.is_none()));
    }

    #[test]
    fn table_cell_styling_preserves_pills_scales_and_bold_header() {
        let theme = theme::light();
        let scale = EditorScale::default();
        let text = "==高亮== <kbd>K</kbd> [^1] X^2^ H~2~O `c`";
        let mut projection = project_with(text, RenderMode::Live, &[], MarkdownOptions::all());
        projection.apply_cell_styling(theme.text.primary, true, None, &theme);
        projection.use_table_typography(scale);

        assert!(projection.needs_rich_layout());
        assert_eq!(projection.bg_pill_spans().len(), 1);
        assert_eq!(&projection.display[projection.bg_pill_spans()[0].0.clone()], "高亮");
        assert_eq!(projection.key_spans.len(), 1);
        assert_eq!(&projection.display[projection.key_spans[0].clone()], "K");
        assert_eq!(projection.footnote_spans.len(), 1);
        assert_eq!(&projection.display[projection.footnote_spans[0].clone()], "1");
        assert_eq!(projection.code_spans().len(), 1);
        assert!(
            projection
                .run_scales
                .iter()
                .any(|s| (s.scale - metrics::SUP_SUB_SCALE).abs() < 0.001 && s.y_shift < 0.)
        );
        assert!(
            projection
                .run_scales
                .iter()
                .any(|s| (s.scale - metrics::SUP_SUB_SCALE).abs() < 0.001 && s.y_shift > 0.)
        );
        assert!(
            projection
                .run_scales
                .iter()
                .any(|s| (s.scale - metrics::KBD_SCALE).abs() < 0.001)
        );
        assert!(
            projection
                .run_scales
                .iter()
                .any(|s| (s.scale - metrics::FOOTNOTE_REF_SCALE).abs() < 0.001)
        );
        assert!(
            projection
                .runs
                .iter()
                .all(|run| run.font.weight == gpui::FontWeight::BOLD)
        );
        assert!(projection.max_pill_pad_x() > 0.);
    }

    #[test]
    fn table_selection_preserves_inline_code_scale_across_split_runs() {
        let theme = theme::dark();
        let text = "`代码gyp` 后";
        let mut projection = project(text, RenderMode::Live, &[]);
        let selection = 1..1 + "代码".len();
        projection.apply_cell_styling(theme.text.secondary, true, Some(&selection), &theme);

        // 选区拆分中文与拉丁字符后，整段代码仍应采用正文的字号比例。
        assert_eq!(projection.runs.len(), projection.run_scales.len());
        assert_eq!(projection.runs[0].len, "代码".len());
        assert_eq!(projection.run_scales[0].scale, metrics::INLINE_CODE_SCALE);
        assert_eq!(projection.run_scales[1].scale, metrics::INLINE_CODE_SCALE);
        assert_eq!(projection.run_scales[2].scale, 1.);
    }

    #[test]
    fn nested_strong_inside_emphasis_with_inline_code_keeps_bold_when_unfocused() {
        let text = "*(请确保在 **偏好设置 -> Markdown -> 图表** 中勾选了 `图表 (Sequence, Flowchart, Mermaid)`)*";
        let em_only = [0..text.len()];

        for revealed in [&[][..], &em_only[..]] {
            let proj = project(text, RenderMode::Live, revealed);
            assert!(proj.has_scaled_runs());
            let mut offset = 0;
            let bold_run = proj.runs.iter().find_map(|run| {
                let slice = &proj.display[offset..offset + run.len];
                offset += run.len;
                (slice == "偏好设置 -> Markdown -> 图表").then_some(run)
            });
            let bold_run = bold_run.expect("应保留加粗文本分段");
            assert_eq!(bold_run.font.weight, gpui::FontWeight::BOLD);
            assert_eq!(bold_run.font.style, gpui::FontStyle::Italic);
        }
    }

    #[test]
    fn emoji_collapses_by_default_and_expands_with_muted_colons_when_revealed() {
        let text = "hello :smile: world";
        let md = Markdown::parse(text);
        let emoji_range = md.emojis[0].range.clone();
        let theme = theme::light();
        let muted: Hsla = theme.text.muted.into();

        let collapsed = project(text, RenderMode::Live, &[]);
        assert_eq!(collapsed.display.as_ref(), "hello 😄 world");
        assert_eq!(collapsed.collapsed_emojis.len(), 1);

        let expanded = project(text, RenderMode::Live, &[emoji_range]);
        assert_eq!(expanded.display.as_ref(), "hello :smile: world");
        assert!(expanded.collapsed_emojis.is_empty());
        let runs = runs_of(&expanded);
        assert!(runs.iter().any(|(s, c, _)| s == ":" && *c == muted));
    }

    #[test]
    fn expanded_inline_code_and_pills_exclude_delimiters_and_separate_hits() {
        let theme = theme::light();
        let text = "前 `code` 中 <kbd>Ctrl</kbd> ==高亮== $x^2$ 后";
        let md = Markdown::parse_with(text, MarkdownOptions::all());
        let code_pos = text.find("code").unwrap();
        let kbd_pos = text.find("Ctrl").unwrap();
        let mark_pos = text.find("高亮").unwrap();
        let math_pos = text.find("x^2").unwrap();
        let mut revealed = md.inline_owners_at(code_pos);
        revealed.extend(md.inline_owners_at(kbd_pos));
        revealed.extend(md.inline_owners_at(mark_pos));
        revealed.extend(md.inline_owners_at(math_pos));
        let hit_range = text.find("中").unwrap()..text.find("中").unwrap() + "中".len();

        let mut proj = Projection::new(
            text,
            0,
            Some(&md),
            &revealed,
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[hit_range],
            None,
        );

        assert_eq!(proj.display.as_ref(), text);
        assert_eq!(proj.code_spans().len(), 1);
        let code_span = &proj.code_spans()[0];
        assert_eq!(&proj.display[code_span.clone()], "code");

        assert_eq!(proj.key_spans.len(), 1);
        assert_eq!(&proj.display[proj.key_spans[0].clone()], "Ctrl");

        // 高亮与展开态行内公式进入 bg_pill_spans，不含定界符，且不包含纯检索命中 `hit_spans`。
        assert_eq!(proj.bg_pill_spans().len(), 2);
        assert_eq!(&proj.display[proj.bg_pill_spans()[0].0.clone()], "高亮");
        assert_eq!(&proj.display[proj.bg_pill_spans()[1].0.clone()], "x^2");

        let extracted_hits = super::extract_bg_spans(&mut proj);
        assert_eq!(extracted_hits.len(), 1);
        assert_eq!(&proj.display[extracted_hits[0].0.clone()], "中");
        assert!(proj.runs.iter().all(|r| r.background_color.is_none()));
    }

    #[test]
    fn heading_inline_code_and_highlight_request_rich_layout() {
        let code_heading = project("# `code`", RenderMode::Live, &[]);
        assert!(code_heading.needs_rich_layout());

        let highlight_para =
            project_with("==重点==", RenderMode::Live, &[], MarkdownOptions::all());
        assert!(highlight_para.needs_rich_layout());
    }

    #[test]
    fn footnote_ref_pill_and_definition_align_with_typora() {
        let theme = theme::light();
        let text = "正文[^1]结尾\n\n[^1]: 说明内容";
        let md = Markdown::parse_with(text, MarkdownOptions::all());

        // 脚注引用收起态：隐藏 `[^` 与 `]`，仅标签进入上标胶囊。
        let collapsed = Projection::new(
            "正文[^1]结尾",
            0,
            Some(&md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        assert_eq!(collapsed.display.as_ref(), "正文1结尾");
        assert!(collapsed.needs_rich_layout());
        assert_eq!(collapsed.footnote_spans.len(), 1);
        assert_eq!(&collapsed.display[collapsed.footnote_spans[0].clone()], "1");

        // 脚注引用展开态：展开 `[^` 与 `]` 且整段保持上标胶囊与弱化标记色。
        let fn_pos = text.find("[^1]").unwrap() + 2;
        let revealed = md.inline_owners_at(fn_pos);
        let expanded = Projection::new(
            "正文[^1]结尾",
            0,
            Some(&md),
            &revealed,
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        assert_eq!(expanded.display.as_ref(), "正文[^1]结尾");
        assert_eq!(expanded.footnote_spans.len(), 1);
        assert_eq!(&expanded.display[expanded.footnote_spans[0].clone()], "[^1]");
        let muted: Hsla = theme.text.muted.into();
        let exp_runs = runs_of(&expanded);
        assert!(exp_runs.iter().any(|(s, c, _)| s == "[^" && *c == muted));
        assert!(exp_runs.iter().any(|(s, c, _)| s == "]" && *c == muted));

        // 脚注定义失焦态：`[^` 与 `]:` 呈弱化色，标签加粗并带留白，整体使用 0.9rem 脚注字号。
        let def_start = text.find("[^1]:").unwrap();
        let def_proj = Projection::new(
            &text[def_start..],
            def_start,
            Some(&md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        assert_eq!(def_proj.font_size, px(EditorScale::default().footnote_size()));
        assert_eq!(def_proj.def_label_spans.len(), 1);
        assert_eq!(&def_proj.display[def_proj.def_label_spans[0].clone()], "1");
        let mut off = 0;
        let label_run = def_proj.runs.iter().find(|r| {
            let s = &def_proj.display[off..off + r.len];
            off += r.len;
            s == "1"
        });
        assert_eq!(label_run.unwrap().font.weight, gpui::FontWeight::BOLD);
        let def_runs = runs_of(&def_proj);
        assert!(def_runs.iter().any(|(s, c, _)| s == "[^" && *c == muted));
        assert!(def_runs.iter().any(|(s, c, _)| s == "]:" && *c == muted));

        // 脚注定义聚焦态：收起留白、取消粗体，符号保持弱化可编辑。
        let fn_def_range = md.footnote_defs[0].range.clone();
        let def_focused = Projection::new(
            &text[def_start..],
            def_start,
            Some(&md),
            &[fn_def_range],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        assert!(def_focused.def_label_spans.is_empty());
        let mut off = 0;
        let label_run = def_focused.runs.iter().find(|r| {
            let s = &def_focused.display[off..off + r.len];
            off += r.len;
            s == "1"
        });
        assert_eq!(label_run.unwrap().font.weight, gpui::FontWeight::NORMAL);
        let def_focus_runs = runs_of(&def_focused);
        assert!(def_focus_runs.iter().any(|(s, c, _)| s == "[^" && *c == muted));
        assert!(def_focus_runs.iter().any(|(s, c, _)| s == "]:" && *c == muted));
    }

    #[test]
    fn live_mode_hides_list_indent_spaces_while_source_mode_keeps_them() {
        let theme = theme::light();
        let text = "1. 父项\n   1. 有序子项\n   - 无序子项\n   - [x] 任务子项\n     续行\n";
        let md = Markdown::parse(text);

        let project_line = |needle: &str, mode: RenderMode, task_hide: Option<Range<usize>>| {
            let hit = text.find(needle).unwrap();
            let ls = text[..hit].rfind('\n').map_or(0, |i| i + 1);
            let le = text[ls..].find('\n').map_or(text.len(), |i| ls + i);
            let hide = (!mode.is_source())
                .then(|| md.list_indent_hide_range(ls, &text[ls..le]))
                .flatten();
            Projection::new(
                &text[ls..le],
                ls,
                Some(&md),
                &[],
                None,
                mode,
                false,
                &[],
                task_hide.as_ref(),
                hide.as_ref(),
                None,
                &theme,
                EditorScale::default(),
                &[],
                None,
            )
        };

        assert_eq!(
            project_line("有序子项", RenderMode::Live, None).display.as_ref(),
            "有序子项"
        );
        assert_eq!(
            project_line("无序子项", RenderMode::Live, None).display.as_ref(),
            "无序子项"
        );
        let task_hit = text.find("- [x] 任务子项").unwrap();
        let task_hide = task_hit..task_hit + "- [x] ".len();
        assert_eq!(
            project_line("任务子项", RenderMode::Live, Some(task_hide))
                .display
                .as_ref(),
            "任务子项"
        );
        assert_eq!(
            project_line("续行", RenderMode::Live, None).display.as_ref(),
            "续行"
        );
        assert_eq!(
            project_line("有序子项", RenderMode::Source, None)
                .display
                .as_ref(),
            "   1. 有序子项"
        );
    }

    #[test]
    fn hard_break_replacement_collapses_when_unrevealed_and_splits_when_revealed() {
        let doc_text = "| h |\n| - |\n| A<br>B<br><br>C |";
        let md = Markdown::parse(doc_text);
        let start = doc_text.find("A<br>").unwrap();
        let end = start + "A<br>B<br><br>C".len();
        let raw = &doc_text[start..end];
        let theme = theme::light();

        let collapsed = Projection::new(
            raw,
            start,
            Some(&md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        assert_eq!(collapsed.display.as_ref(), "ABC");
        assert_eq!(collapsed.hard_breaks, vec![1, 2, 2]);
        assert_eq!(collapsed.hard_break_sources.len(), 3);
        assert!(collapsed.needs_rich_layout());

        let first_br = start + 1..start + 5;
        let revealed = Projection::new(
            raw,
            start,
            Some(&md),
            &[first_br],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        assert_eq!(revealed.display.as_ref(), "A<br>BC");
        assert_eq!(revealed.hard_breaks, vec![5, 6, 6]);
    }

    #[test]
    fn ruby_abbr_small_and_data_url_link_def_project_and_reveal() {
        let theme = theme::light();
        let line = r#"<abbr title="GitHub">GH</abbr> <small>小</small> <ruby>汉<rt>hàn</rt></ruby>"#;
        let md = Markdown::parse(line);
        let collapsed = Projection::new(
            line,
            0,
            Some(&md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        assert_eq!(collapsed.display.as_ref(), "GH 小 汉");
        assert_eq!(collapsed.abbr_spans.len(), 1);
        assert_eq!(collapsed.ruby_spans.len(), 1);
        assert!(collapsed.needs_rich_layout());

        let ruby_range = md.rubies[0].range.clone();
        let expanded = Projection::new(
            line,
            0,
            Some(&md),
            &[ruby_range],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        assert!(expanded.ruby_spans.is_empty());
        assert!(expanded.display.contains("<ruby>汉<rt>hàn</rt></ruby>"));

        let b64 = "B".repeat(100);
        let def_line = format!("[badge]: data:image/png;base64,{b64} \"标题\"");
        let def_md = Markdown::parse(&def_line);
        let def_collapsed = Projection::new(
            &def_line,
            0,
            Some(&def_md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        // 完全对齐 Typora：失焦态完整显示 `data:` URL 并带下划线，不再折叠为摘要胶囊。
        assert_eq!(def_collapsed.display.as_ref(), def_line);
        assert_eq!(def_collapsed.def_label_spans.len(), 1);
        assert_eq!(
            &def_collapsed.display[def_collapsed.def_label_spans[0].clone()],
            "badge"
        );
        let mut off = 0;
        let url_run = def_collapsed
            .runs
            .iter()
            .find(|r| {
                let s = &def_collapsed.display[off..off + r.len];
                off += r.len;
                s.starts_with("data:image/png;base64,")
            })
            .unwrap();
        assert!(url_run.underline.is_some());

        // 聚焦态收起留白、去除下划线与粗体。
        let def_range = def_md.link_defs[0].range.clone();
        let def_expanded = Projection::new(
            &def_line,
            0,
            Some(&def_md),
            &[def_range],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        assert_eq!(def_expanded.display.as_ref(), def_line);
        assert!(def_expanded.def_label_spans.is_empty());
        let mut off = 0;
        let url_run = def_expanded
            .runs
            .iter()
            .find(|r| {
                let s = &def_expanded.display[off..off + r.len];
                off += r.len;
                s.starts_with("data:image/png;base64,")
            })
            .unwrap();
        assert!(url_run.underline.is_none());

        // 模拟超长 `data:` URL 被行分片切成多个 Row：续行分片应完整保留 URL 片段并继续带下划线。
        let cont_start = def_md.link_defs[0].dest.start + 30;
        let cont_end = def_md.link_defs[0].dest.end;
        let def_cont_collapsed = Projection::new(
            &def_line[cont_start..cont_end],
            cont_start,
            Some(&def_md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        assert_eq!(def_cont_collapsed.display.as_ref(), &def_line[cont_start..cont_end]);
        assert!(def_cont_collapsed.runs.iter().all(|r| r.underline.is_some()));
    }

    #[test]
    fn link_def_unfocused_and_focused_align_with_typora() {
        let theme = theme::light();
        let muted: Hsla = theme.text.muted.into();
        let line = "[Typora]: https://support.typora.io \"Typora 支持中心\"";
        let md = Markdown::parse(line);
        let def_range = md.link_defs[0].range.clone();

        // 失焦态：留白标签加粗、`[`/`]:` 弱化正体、URL 带下划线、标题正体弱化。
        let unfocused = Projection::new(
            line,
            0,
            Some(&md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        assert_eq!(unfocused.font_size, px(EditorScale::default().footnote_size()));
        assert_eq!(unfocused.def_label_spans.len(), 1);
        assert_eq!(&unfocused.display[unfocused.def_label_spans[0].clone()], "Typora");
        let mut off = 0;
        for r in &unfocused.runs {
            let s = &unfocused.display[off..off + r.len];
            off += r.len;
            match s {
                "[" | "]:" => {
                    assert_eq!(r.color, muted);
                    assert_eq!(r.font.weight, gpui::FontWeight::NORMAL);
                }
                "Typora" => assert_eq!(r.font.weight, gpui::FontWeight::BOLD),
                "https://support.typora.io" => assert!(r.underline.is_some()),
                "\"Typora 支持中心\"" => {
                    assert_eq!(r.color, muted);
                    assert_eq!(r.font.style, gpui::FontStyle::Normal);
                }
                _ => {}
            }
        }

        // 聚焦态：收起留白、取消粗体与下划线，完整呈现可编辑源码。
        let focused = Projection::new(
            line,
            0,
            Some(&md),
            &[def_range],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
        );
        assert!(focused.def_label_spans.is_empty());
        let mut off = 0;
        for r in &focused.runs {
            let s = &focused.display[off..off + r.len];
            off += r.len;
            match s {
                "[" | "]:" => {
                    assert_eq!(r.color, muted);
                    assert_eq!(r.font.weight, gpui::FontWeight::NORMAL);
                }
                "Typora" => assert_eq!(r.font.weight, gpui::FontWeight::NORMAL),
                "https://support.typora.io" => assert!(r.underline.is_none()),
                "\"Typora 支持中心\"" => {
                    assert_eq!(r.color, muted);
                    assert_eq!(r.font.style, gpui::FontStyle::Normal);
                }
                _ => {}
            }
        }
    }

    #[test]
    fn space_hard_break_decoration_preserves_physical_and_merged_line_mapping() {
        let text = "甲   \r\n乙<br/>丙\\\r\n丁";
        let md = Markdown::parse(text);
        let space_start = "甲".len();
        let line_end = "甲   ".len();
        let make_projection = |raw: &str, mode, merge_soft_breaks, show_br_tags| {
            Projection::new_with_options(
                raw,
                0,
                Some(&md),
                &[],
                None,
                mode,
                false,
                &[],
                None,
                None,
                None,
                &theme::light(),
                EditorScale::default(),
                &[],
                None,
                super::ProjectionOptions {
                    show_br_tags,
                    collapse_whitespace: true,
                    merge_soft_breaks,
                    ..Default::default()
                },
            )
        };

        for show_br in [false, true] {
            let physical = make_projection(&text[..line_end], RenderMode::Live, false, show_br);
            assert_eq!(physical.display.as_ref(), "甲   ");
            assert_eq!(physical.space_hard_break_ends, [line_end]);
            for offset in space_start..=line_end {
                assert_eq!(physical.display_index(offset), offset);
                assert_eq!(physical.source_index(offset), offset);
            }

            let merged = make_projection(text, RenderMode::Live, true, show_br);
            assert_eq!(merged.display.as_ref(), if show_br { "甲   乙<br/>丙丁" } else { "甲   乙丙丁" });
            assert_eq!(merged.space_hard_break_ends, [line_end]);
            assert_eq!(merged.hard_break_sources.len(), 3);
            assert_eq!(merged.hard_break_sources[0], line_end..line_end + "\r\n".len());
            assert_eq!(merged.display_range(&(space_start..line_end)), space_start..line_end);
            assert_eq!(merged.display_index(line_end + "\r\n".len()), line_end);
        }

        let source = make_projection(&text[..line_end], RenderMode::Source, false, true);
        assert_eq!(source.display.as_ref(), "甲   ");
        assert!(source.space_hard_break_ends.is_empty());
    }

    #[test]
    fn show_br_tags_collapse_whitespace_and_merge_soft_breaks_keep_mapping() {
        use super::ProjectionOptions;
        let theme = crate::ui::theme::presets::preset(crate::ui::theme::presets::ThemeId::Light);

        // 1. 开启 show_br_tags 时折叠态 `<br>` 显示淡色 `<br/>` 并在其后断行；关闭时零宽隐藏。
        let br_src = "第一行<br>第二行";
        let br_md = Markdown::parse(br_src);
        let shown = Projection::new_with_options(
            br_src,
            0,
            Some(&br_md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
            ProjectionOptions {
                show_br_tags: true,
                ..ProjectionOptions::default()
            },
        );
        assert_eq!(shown.display.as_ref(), "第一行<br/>第二行");
        assert_eq!(shown.hard_breaks, vec!["第一行<br/>".len()]);

        // 2. 连续空格折叠：非光标所在空白段折叠为单空格，光标所在空白段保持展开。
        let ws_src = "a    b   c";
        let ws_md = Markdown::parse(ws_src);
        let ws_collapsed = Projection::new_with_options(
            ws_src,
            0,
            Some(&ws_md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
            ProjectionOptions {
                collapse_whitespace: true,
                active_caret: Some(2), // 光标位于第一段空格内
                ..ProjectionOptions::default()
            },
        );
        assert_eq!(ws_collapsed.display.as_ref(), "a    b c");
        assert_eq!(
            ws_collapsed.source_index(ws_collapsed.display.find('c').unwrap()),
            ws_src.find('c').unwrap()
        );

        // 3. 段落单换行合并：英文行间投影为空格，中文行间投影为空串，硬换行保留在 hard_breaks。
        let merged_src = "hello\nworld\n中文\n段落  \n硬换";
        let merged_md = Markdown::parse(merged_src);
        let merged = Projection::new_with_options(
            merged_src,
            0,
            Some(&merged_md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
            ProjectionOptions {
                collapse_whitespace: true,
                merge_soft_breaks: true,
                first_line_indent: px(32.),
                ..ProjectionOptions::default()
            },
        );
        assert_eq!(merged.display.as_ref(), "hello world 中文段落  硬换");
        assert_eq!(merged.hard_breaks, vec!["hello world 中文段落  ".len()]);
        assert!(merged.needs_rich_layout());
        assert_eq!(
            merged.source_index(merged.display.find("硬换").unwrap()),
            merged_src.find("硬换").unwrap()
        );
    }

    fn build_toc_projection(
        raw: &str,
        md: &Markdown,
        level: u8,
        hovered: bool,
        theme: &Theme,
    ) -> Projection {
        let mut proj = Projection::new_with_options(
            raw,
            0,
            Some(md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            theme,
            EditorScale::default(),
            &[],
            None,
            ProjectionOptions {
                picture_alt_fallback: true,
                ..ProjectionOptions::default()
            },
        );
        proj.apply_toc_styling(level, hovered, Some(md), theme, EditorScale::default());
        proj
    }

    fn run_at<'a>(proj: &'a Projection, needle: &str) -> (&'a TextRun, RunScale) {
        let start = proj.display.find(needle).unwrap_or_else(|| {
            panic!("missing {needle:?} in {:?}", proj.display.as_ref())
        });
        let mut offset = 0;
        for (run, scale) in proj.runs.iter().zip(&proj.run_scales) {
            if offset <= start && start < offset + run.len {
                return (run, *scale);
            }
            offset += run.len;
        }
        panic!("no run covering {needle:?} at {start}");
    }

    #[test]
    fn toc_styling_aligns_heading_weights_and_code_inheritance() {
        let theme = crate::ui::theme::light();
        let accent: Hsla = theme.accent.primary.into();
        let scale = EditorScale::default();

        let h1_src = "# 标题 `code`";
        let h1_md = Markdown::parse(h1_src);
        let h1 = build_toc_projection(h1_src, &h1_md, 1, false, &theme);
        assert_eq!(h1.font_size, px(scale.body_size()));
        assert_eq!(h1.line_height, px(scale.body_line()));
        let (h1_text, h1_text_scale) = run_at(&h1, "标题");
        assert_eq!(h1_text.font.weight, FontWeight::BOLD);
        assert_eq!(h1_text.color, accent);
        assert_eq!(h1_text_scale, RunScale::NORMAL);
        let (h1_code, h1_code_scale) = run_at(&h1, "code");
        assert_eq!(h1_code.font.weight, FontWeight::BOLD);
        assert_eq!(h1_code.color, accent);
        assert_eq!(h1_code.background_color, None);
        assert_eq!(h1_code_scale, RunScale::INLINE_CODE);

        let h2_src = "## 普通 **加粗** `code`";
        let h2_md = Markdown::parse(h2_src);
        let h2 = build_toc_projection(h2_src, &h2_md, 2, false, &theme);
        assert_eq!(run_at(&h2, "普通").0.font.weight, FontWeight::NORMAL);
        assert_eq!(run_at(&h2, "加粗").0.font.weight, FontWeight::BOLD);
        let (h2_code, h2_code_scale) = run_at(&h2, "code");
        assert_eq!(h2_code.font.weight, FontWeight::NORMAL);
        assert_eq!(h2_code.color, accent);
        assert_eq!(h2_code_scale, RunScale::INLINE_CODE);

        let h6_src = "###### 六级标题";
        let h6_md = Markdown::parse(h6_src);
        let h6 = build_toc_projection(h6_src, &h6_md, 6, false, &theme);
        let (h6_text, _) = run_at(&h6, "六级标题");
        assert_eq!(h6_text.font.weight, FontWeight::NORMAL);
        assert_eq!(h6_text.color, accent);
    }

    #[test]
    fn toc_styling_handles_links_underlines_strike_and_explicit_colors() {
        let theme = crate::ui::theme::light();
        let accent: Hsla = theme.accent.primary.into();
        let src = r##"# [链接](https://example.com) <u>下划线</u> ~~删除~~ ==高亮== <span style="color: #e74c3c;">红字</span> <kbd>Ctrl</kbd> [^1]"##;
        let md = Markdown::parse_with(
            src,
            MarkdownOptions {
                highlight: true,
                ..MarkdownOptions::default()
            },
        );
        let idle = build_toc_projection(src, &md, 1, false, &theme);
        assert!(run_at(&idle, "链接").0.underline.is_none());
        assert_eq!(run_at(&idle, "下划线").0.underline.unwrap().thickness, px(1.5));
        let strike = run_at(&idle, "删除").0.strikethrough.unwrap();
        assert_eq!(strike.thickness, px(1.));
        assert_eq!(strike.color, Some(accent));
        assert_eq!(run_at(&idle, "高亮").0.color, Hsla::from(theme.markdown.mark_fg));
        assert_eq!(idle.bg_pill_spans().len(), 1);
        assert_eq!(
            &idle.display[idle.bg_pill_spans()[0].0.clone()],
            "高亮"
        );
        assert_eq!(run_at(&idle, "红字").0.color, Hsla::from(rgb(0xe74c3c)));
        assert_eq!(run_at(&idle, "Ctrl").0.color, Hsla::from(theme.markdown.kbd_fg));
        assert_eq!(
            run_at(&idle, "1").0.color,
            Hsla::from(theme.markdown.footnote_fg)
        );

        let hovered = build_toc_projection(src, &md, 1, true, &theme);
        assert_eq!(run_at(&hovered, "链接").0.underline.unwrap().thickness, px(1.));
        assert_eq!(run_at(&hovered, "下划线").0.underline.unwrap().thickness, px(1.5));
        assert!(run_at(&hovered, "Ctrl").0.underline.is_none());
        assert!(run_at(&hovered, "1").0.underline.is_none());
    }

    #[test]
    fn toc_styling_inline_image_falls_back_to_alt_text() {
        let theme = crate::ui::theme::light();
        let src = "## 前 **![图标](a.png)** ![](empty.png) 后";
        let md = Markdown::parse(src);

        let default_proj = Projection::new_with_options(
            src,
            0,
            Some(&md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
            ProjectionOptions::default(),
        );
        assert!(!default_proj.display.contains("图标"));

        let toc_proj = build_toc_projection(src, &md, 2, false, &theme);
        assert!(toc_proj.display.contains("图标"));
        assert!(!toc_proj.display.contains("empty.png"));
        assert_eq!(run_at(&toc_proj, "图标").0.font.weight, FontWeight::BOLD);
        assert_eq!(
            run_at(&toc_proj, "图标").0.color,
            Hsla::from(theme.accent.primary)
        );

        let linked_src = "## [![外链图](b.png)](https://example.com)";
        let linked_md = Markdown::parse(linked_src);
        let linked = build_toc_projection(linked_src, &linked_md, 2, false, &theme);
        assert_eq!(linked.display.as_ref(), "外链图");
        assert!(run_at(&linked, "外链图").0.underline.is_none());
    }

    #[test]
    fn toc_styling_renders_emoji_sub_sup_replacements_and_ruby() {
        let theme = crate::ui::theme::light();
        let accent: Hsla = theme.accent.primary.into();
        let src = "## :rocket: H~2~O x^2^ &amp; <ruby>汉<rt>hàn</rt></ruby>";
        let md = Markdown::parse_with(
            src,
            MarkdownOptions {
                superscript: true,
                subscript: true,
                ..MarkdownOptions::default()
            },
        );
        let proj = build_toc_projection(src, &md, 2, false, &theme);

        assert!(proj.display.contains('🚀'));
        assert!(proj.display.contains('&'));
        assert!(!proj.display.contains("&amp;"));
        let (_, sub_scale) = run_at(&proj, "2");
        assert_eq!(sub_scale.scale, metrics::SUP_SUB_SCALE);
        assert!(sub_scale.y_shift > 0.);
        let sup_idx = proj.display.rfind('2').unwrap();
        let mut offset = 0;
        let mut sup_scale = RunScale::NORMAL;
        for (run, scale) in proj.runs.iter().zip(&proj.run_scales) {
            if offset <= sup_idx && sup_idx < offset + run.len {
                sup_scale = *scale;
                break;
            }
            offset += run.len;
        }
        assert_eq!(sup_scale.scale, metrics::SUP_SUB_SCALE);
        assert!(sup_scale.y_shift < 0.);
        assert_eq!(proj.ruby_spans.len(), 1);
        assert_eq!(run_at(&proj, "汉").0.color, accent);
    }

    #[test]
    fn table_picture_placeholders_collapse_to_atom_and_reveal_source() {
        let theme = crate::ui::theme::light();
        let src = "| 图 |\n| --- |\n| 前 ![示例](a.png) 后 |";
        let md = Markdown::parse(src);
        let pic = &md.pictures[0];
        let cell_start = src.find("前 ").unwrap();
        let cell_end = cell_start + src[cell_start..].find(" |").unwrap();
        let cell = &src[cell_start..cell_end];

        let collapsed = Projection::new_with_options(
            cell,
            cell_start,
            Some(&md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
            ProjectionOptions {
                table_picture_placeholders: true,
                ..ProjectionOptions::default()
            },
        );
        assert_eq!(collapsed.display.as_ref(), "前 \u{FFFC} 后");
        assert!(collapsed.needs_rich_layout());
        assert_eq!(collapsed.inline_pictures.len(), 1);
        assert_eq!(collapsed.inline_pictures[0].1, pic.range);
        assert_eq!(collapsed.source_index(collapsed.inline_pictures[0].0.start), pic.range.start);
        assert_eq!(collapsed.source_index(collapsed.inline_pictures[0].0.end), pic.range.end);

        let revealed = Projection::new_with_options(
            cell,
            cell_start,
            Some(&md),
            std::slice::from_ref(&pic.range),
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
            ProjectionOptions {
                table_picture_placeholders: true,
                ..ProjectionOptions::default()
            },
        );
        assert_eq!(revealed.display.as_ref(), cell);
        assert!(revealed.inline_pictures.is_empty());
    }

    #[test]
    fn table_source_only_picture_keeps_source_and_registers_icon_slot() {
        let theme = crate::ui::theme::light();
        let src = "| 图 |\n| --- |\n| 前 ![缺失](./a b.png) 后 |";
        let md = Markdown::parse(src);
        let pic = &md.pictures[0];
        let cell_start = src.find("前 ").unwrap();
        let cell_end = cell_start + src[cell_start..].find(" |").unwrap();
        let cell = &src[cell_start..cell_end];

        let mut proj = Projection::new_with_options(
            cell,
            cell_start,
            Some(&md),
            std::slice::from_ref(&pic.range),
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
            ProjectionOptions {
                table_picture_placeholders: true,
                ..ProjectionOptions::default()
            },
        );
        proj.attach_table_picture(
            &pic.range,
            super::InlinePictureMeta {
                pic_range: pic.range.clone(),
                alt_range: pic.alt_range(&src[pic.range.clone()]),
                target: pic.target.clone(),
                alt: pic.alt.clone(),
                sizing: pic.sizing,
                probed_size: None,
                zoom_scale: 1.0,
                is_pending: true,
                is_source_only: true,
                is_failed: false,
                in_link: false,
            },
            true,
        );
        assert_eq!(proj.display.as_ref(), cell);
        assert!(proj.inline_pictures.is_empty());
        assert!(proj.revealed_pictures.is_empty());
        assert_eq!(proj.source_picture_icons.len(), 1);
        assert_eq!(&cell[proj.source_picture_icons[0].0.clone()], "![缺失](./a b.png)");
        assert!(proj.needs_rich_layout());
        assert!(proj.has_pending_table_image());

        // 已就绪且展开态的表格图片同时保留前置图标槽位与下方预览。
        let mut ready_revealed = Projection::new_with_options(
            cell,
            cell_start,
            Some(&md),
            std::slice::from_ref(&pic.range),
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            None,
            None,
            &theme,
            EditorScale::default(),
            &[],
            None,
            ProjectionOptions {
                table_picture_placeholders: true,
                ..ProjectionOptions::default()
            },
        );
        ready_revealed.attach_table_picture(
            &pic.range,
            super::InlinePictureMeta {
                pic_range: pic.range.clone(),
                alt_range: pic.alt_range(&src[pic.range.clone()]),
                target: pic.target.clone(),
                alt: pic.alt.clone(),
                sizing: pic.sizing,
                probed_size: Some((100, 60)),
                zoom_scale: 1.0,
                is_pending: false,
                is_source_only: false,
                is_failed: false,
                in_link: false,
            },
            true,
        );
        assert_eq!(ready_revealed.source_picture_icons.len(), 1);
        assert_eq!(ready_revealed.revealed_pictures.len(), 1);
        assert!(!ready_revealed.has_pending_table_image());
    }

    #[test]
    fn table_cells_project_typora_1_14_9_display_for_quote_overflow_backslash_and_code_pipe() {
        let theme = crate::ui::theme::light();
        let src = concat!(
            "> 一级引用\n>\n> | 列1 | 列2 |\n> | --- | --- |\n> | 引用表 | OK |\n\n",
            "a | b\n- | -\n1 | 2\n紧跟表格无空行的段落（GFM 应正确收束表格并另起段落）。\n\n",
            "| 表头1 | 表头2 | 表头3 |\n| --- | --- | --- |\n| 少一列 | 仅两列 |\n| 多一列 | 2 | 3 | 溢出第4列 |\n\n",
            "| H1 | H2 |\n| --- | --- |\n\n",
            "| A | B | C |\n| --- | --- |\n\n",
            "| 列1 | 列2 |\n| --- | --- |\n| \\\\| 会拆列 |\n| `x | y` | 结束 |\n",
        );
        let md = Markdown::parse_with(src, pumice_core::MarkdownOptions::all());
        // 共 5 张有效表格，第 5 段列数不匹配保持普通文本。
        assert_eq!(md.tables.len(), 5);

        let project_grid = |range: &std::ops::Range<usize>| -> Vec<Vec<String>> {
            let slice = &src[range.clone()];
            let table = pumice_core::Table::parse_with(slice, true).expect("表格必须可解析");
            let spans = pumice_core::Table::raw_cell_spans_with(slice, true);
            assert_eq!(spans.len(), table.rows.len());
            spans
                .into_iter()
                .map(|row| {
                    row.into_iter()
                        .map(|rel| {
                            let abs = (range.start + rel.start)..(range.start + rel.end);
                            let raw = &src[abs.clone()];
                            let proj = Projection::new_with_options(
                                raw,
                                abs.start,
                                Some(&md),
                                &[],
                                None,
                                RenderMode::Live,
                                false,
                                &[],
                                None,
                                None,
                                None,
                                &theme,
                                EditorScale::default(),
                                &[],
                                None,
                                ProjectionOptions::default(),
                            );
                            proj.display.to_string()
                        })
                        .collect()
                })
                .collect()
        };

        assert_eq!(
            project_grid(&md.tables[0]),
            vec![vec!["列1", "列2"], vec!["引用表", "OK"]]
        );
        assert_eq!(
            project_grid(&md.tables[1]),
            vec![vec!["a", "b"], vec!["1", "2"]]
        );
        let trailing_para_start = src.find("紧跟表格无空行的段落").unwrap();
        assert!(
            md.blocks.iter().any(|b| {
                b.kind == pumice_core::BlockKind::Paragraph
                    && b.range.start <= trailing_para_start
                    && trailing_para_start < b.range.end
            }),
            "紧跟最简表格无空行的段落应解析为独立 Paragraph 块"
        );
        assert_eq!(
            project_grid(&md.tables[2]),
            vec![
                vec!["表头1", "表头2", "表头3"],
                vec!["少一列", "仅两列", ""],
                vec!["多一列", "2", "3"],
            ]
        );
        assert_eq!(project_grid(&md.tables[3]), vec![vec!["H1", "H2"]]);
        assert_eq!(
            project_grid(&md.tables[4]),
            vec![
                vec!["列1", "列2"],
                vec!["\\", "会拆列"],
                vec!["x | y", "结束"],
            ]
        );
    }

    #[test]
    fn live_projection_hides_outer_indent_and_marker_on_loose_four_space_subitem() {
        let src = "- 宽松项 1 第一段\n\n  宽松项 1 第二段（2 空格缩进；严格模式 vs 4 空格对齐）\n\n    - 缩进 4 空格的子项（注意不要误判成代码块）";
        let md = pumice_core::Markdown::parse(src);
        let line_start = src.rfind('\n').unwrap() + 1;
        let line_text = &src[line_start..];
        let indent_hide = md.list_indent_hide_range(line_start, line_text);
        assert_eq!(indent_hide, Some(line_start..line_start + 4));
        assert_eq!(md.item_depth_on_line(line_start, line_text), 2);
        let mark = md
            .item_mark_on_line(line_start, line_text)
            .expect("二级 4 空格子项应命中 ItemMark 以绘制空心圆项目符号");
        assert_eq!(&src[mark.marker.clone()], "- ");

        let proj = Projection::new(
            line_text,
            line_start,
            Some(&md),
            &[],
            None,
            RenderMode::Live,
            false,
            &[],
            None,
            indent_hide.as_ref(),
            None,
            &crate::ui::theme::light(),
            EditorScale::default(),
            &[],
            None,
        );
        assert_eq!(
            proj.display.as_ref(),
            "缩进 4 空格的子项（注意不要误判成代码块）"
        );
    }

    #[test]
    fn inline_html_compound_style_projects_color_bg_bold_and_underline() {
        let text = r#"<span style="color:#1a73e8;background:#e8f0fe;font-weight:bold;text-decoration:underline">复合 style 样式</span>"#;
        let live = project_with(text, RenderMode::Live, &[], MarkdownOptions::all());
        assert_eq!(live.display.as_ref(), "复合 style 样式");
        assert!(live.needs_rich_layout());
        assert_eq!(live.bg_pill_spans().len(), 1);
        assert_eq!(live.bg_pill_spans()[0].0, 0..live.display.len());
        assert_eq!(live.bg_pill_spans()[0].1, Hsla::from(gpui::rgba(0xe8f0feff)));

        let run = live.runs.iter().find(|r| r.len > 0).expect("应存在非空样式段");
        assert_eq!(run.color, Hsla::from(gpui::rgba(0x1a73e8ff)));
        assert_eq!(run.font.weight, FontWeight::BOLD);
        assert_eq!(
            run.underline.as_ref().and_then(|u| u.color),
            Some(Hsla::from(gpui::rgba(0x1a73e8ff)))
        );
    }

    #[test]
    fn highlight_adapts_dark_live_nested_code_and_source_mode_colors() {
        let line = "==高亮内嵌套 **加粗** 与 `code`==、a == b == c";
        let md = Markdown::parse_with(line, MarkdownOptions::all());
        for dark in [false, true] {
            let theme = if dark {
                crate::ui::theme::dark()
            } else {
                crate::ui::theme::light()
            };

            // 1. 实时模式：高亮主体用 mark_bg + mark_fg，内嵌 code 胶囊保持独立底色与 theme.text.primary。
            let live = Projection::new(
                line,
                0,
                Some(&md),
                &[],
                None,
                RenderMode::Live,
                false,
                &[],
                None,
                None,
                None,
                &theme,
                EditorScale::default(),
                &[],
                None,
            );
            let run_for = |proj: &Projection, needle: &str| {
                let target = proj.display.find(needle).expect(needle);
                let mut pos = 0;
                proj.runs
                    .iter()
                    .find(|run| {
                        let hit = pos <= target && target < pos + run.len;
                        pos += run.len;
                        hit
                    })
                    .cloned()
                    .expect(needle)
            };
            assert_eq!(run_for(&live, "加粗").color, Hsla::from(theme.markdown.mark_fg));
            assert_eq!(run_for(&live, "code").color, Hsla::from(theme.text.primary));
            assert_eq!(live.code_spans().len(), 1);
            assert_eq!(&live.display[live.code_spans()[0].clone()], "code");
            // `a == b == c` 中的 `b` 不应进入 bg_pill_spans。
            assert!(
                live.bg_pill_spans()
                    .iter()
                    .all(|(r, _)| !live.display[r.clone()].contains('b')),
                "带空格的 `a == b == c` 不应高亮"
            );

            // 2. 源码模式：正文保留可读主色 + 柔和半透明高亮底色，`==` 定界符保持弱化灰且无底色。
            let mut src_proj = Projection::new(
                line,
                0,
                Some(&md),
                &[],
                None,
                RenderMode::Source,
                false,
                &[],
                None,
                None,
                None,
                &theme,
                EditorScale::default(),
                &[],
                None,
            );
            assert_eq!(run_for(&src_proj, "高亮内嵌套").color, Hsla::from(theme.text.primary));
            assert_eq!(run_for(&src_proj, "code").color, Hsla::from(theme.text.primary));
            assert_eq!(src_proj.runs[0].color, Hsla::from(theme.text.muted));
            let bg_spans = super::extract_bg_spans(&mut src_proj);
            assert_eq!(bg_spans.len(), 1);
            assert_eq!(
                &src_proj.display[bg_spans[0].0.clone()],
                "高亮内嵌套 **加粗** 与 `code`"
            );
            assert_eq!(bg_spans[0].1, Hsla::from(theme.markdown.mark_source_bg));
        }
    }
}
