//! 公式编辑复用文档选区、普通输入命令与撤销历史。

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ops::Range,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{prelude::*, *};
use pumice_core::{CodeBlock, Document, MathDelimiter, MathDocIndex, MathKind, MathSpan, Selection};

use super::{
    EditorView,
    code_block,
    layout,
    math_render::{
        FormulaImage, Key, MathRenderer, MathTagsMode, Rendered, TagImage, hash_labels,
        hash_preamble,
    },
    offset::{ShiftRule, remap_offset_map, shift_offset, shift_offset_map},
    preview_state::{ERROR_GRACE_DELAY, PreviewState},
    source_reveal::{PREVIEW_GAP, RevealKind},
};
use crate::ui::theme::{Theme, metrics};

/// 每个公式（块级与行内共用）的编辑期保底预览状态（Stale-While-Revalidate）。
pub(super) type MathPreviewState = PreviewState<FormulaImage, Key>;

/// 文档级宏定义前缀与标签表的缓存，按 `(generation, parsed_revision)` 复用，
/// 避免每帧为每个可见公式重复拼接 `macro_defs` 与哈希全篇标签。
struct MathDocContextCache {
    generation: u64,
    revision: u64,
    /// 各条宏定义所在块的起点，用于按公式位置二分定位可见前缀。
    macro_block_starts: Vec<usize>,
    /// 累积宏前缀表：`macro_prefixes[k - 1]` 为前 `k` 条宏拼接后的 `(文本, 哈希, 是否含交叉引用)`。
    macro_prefixes: Vec<(Arc<str>, u64, bool)>,
    /// 全篇已编号标签列表及其预计算哈希。
    known_labels: Option<(Arc<[(String, String)]>, u64)>,
}

/// 编辑器内公式渲染器、编辑态与预览缓存的统一状态容器。
pub(super) struct MathFeatureState {
    pub(super) renderer: Rc<MathRenderer>,
    pub(super) watch: Option<Task<()>>,
    pub(super) edit: Option<(MathKind, usize)>,
    pub(super) press: Option<usize>,
    pub(super) previews: RefCell<HashMap<usize, MathPreviewState>>,
    context_cache: RefCell<Option<MathDocContextCache>>,
    pub(super) error_wake_pending: Cell<bool>,
    pub(super) error_timer: Option<Task<()>>,
}

impl MathFeatureState {
    pub(super) fn new() -> Self {
        Self {
            renderer: Rc::new(MathRenderer::default()),
            watch: None,
            edit: None,
            press: None,
            previews: RefCell::new(HashMap::new()),
            context_cache: RefCell::new(None),
            error_wake_pending: Cell::new(false),
            error_timer: None,
        }
    }

    /// 文档替换编辑后按 `StickyLeft` 规则平移编辑态与预览缓存偏移。
    pub(super) fn on_edit(&mut self, range: &Range<usize>, inserted_len: usize) {
        self.edit = self.edit.and_then(|(kind, start)| {
            shift_offset(start, range, inserted_len, ShiftRule::StickyLeft)
                .map(|next| (kind, next))
        });
        shift_offset_map(
            &mut self.previews.borrow_mut(),
            range,
            inserted_len,
            ShiftRule::StickyLeft,
        );
    }

    /// 撤销/重做前按文档历史锚点采集重映射后的预览缓存。
    pub(super) fn collect_history_previews(
        &self,
        doc: &Document,
        redo: bool,
    ) -> HashMap<usize, MathPreviewState> {
        remap_offset_map(&self.previews.borrow(), |pos| doc.history_anchor(pos, redo))
    }

    /// 撤销/重做成功后提交已重映射的预览缓存。
    pub(super) fn apply_history_previews(&self, previews: HashMap<usize, MathPreviewState>) {
        *self.previews.borrow_mut() = previews;
    }

    /// 退出瞬态公式编辑与按压（保留后台渲染器与已有预览缓存）。
    pub(super) fn clear_edit_session(&mut self) {
        self.edit = None;
        self.press = None;
    }

    /// 切换/重载文档时清空全部文档级公式编辑与缓存态（保留后台渲染器线程句柄）。
    pub(super) fn reset_for_document(&mut self) {
        self.edit = None;
        self.press = None;
        self.previews.borrow_mut().clear();
        self.context_cache.borrow_mut().take();
        self.error_wake_pending.set(false);
        self.error_timer = None;
    }
}

/// 块级公式主体与右对齐编号之间的最小间距与右侧留白。
pub(super) const MATH_TAG_GAP: f32 = 16.0;
pub(super) const MATH_TAG_RIGHT_PAD: f32 = 4.0;

/// 将 ` ```math ` 围栏代码块适配为统一的 `MathSpan`，复用编辑、渲染与灯箱逻辑。
pub(super) fn math_span_from_fence(block: &CodeBlock) -> MathSpan {
    MathSpan {
        range: block.range.clone(),
        open: block.open_line.clone(),
        close: block
            .close_line
            .clone()
            .unwrap_or(block.range.end..block.range.end),
        content: block.content.clone(),
        kind: MathKind::Display,
        delimiter: MathDelimiter::Fence,
    }
}

/// 计算公式（含可选编号）的联合纵向高度（按基线对齐）。
pub(super) fn formula_display_height(image: &FormulaImage) -> Pixels {
    let body_h = image.ascent + image.descent;
    if let Some(tag) = &image.tag_image {
        let max_ascent = image.ascent.max(tag.ascent);
        let max_descent = image.descent.max(tag.descent);
        (max_ascent + max_descent).max(body_h)
    } else {
        body_h
    }
}

fn tex_uses_eq_ref(tex: &str) -> bool {
    tex.contains("\\eqref") || tex.contains("\\ref")
}

/// 渲染键和异步完成回调使用同一份去除容器前缀的 TeX。
fn formula_tex(doc: &Document, formula: &MathSpan) -> String {
    let body = doc.slice(formula.content.clone());
    if formula.kind != MathKind::Display || formula.delimiter != MathDelimiter::DoubleDollar {
        return body;
    }
    let start = doc.line_start(doc.line_at(formula.open.start));
    let prefix = doc.slice(start..formula.open.start);
    match formula.display_tex(&prefix, &body) {
        std::borrow::Cow::Borrowed(_) => body,
        std::borrow::Cow::Owned(tex) => tex,
    }
}

impl EditorView {
    fn ensure_math_doc_context(&self, doc: &Document, md: &pumice_core::Markdown) {
        let generation = self.editor.generation;
        let revision = self.editor.parsed_revision;
        {
            let guard = self.math.context_cache.borrow();
            if guard
                .as_ref()
                .is_some_and(|c| c.generation == generation && c.revision == revision)
            {
                return;
            }
        }
        let mut macro_block_starts = Vec::with_capacity(md.math_index.macro_defs.len());
        let mut macro_prefixes = Vec::with_capacity(md.math_index.macro_defs.len());
        let mut acc = String::new();
        let mut acc_uses_ref = false;
        for def in &md.math_index.macro_defs {
            if def.range.end > doc.len() {
                continue;
            }
            let piece = doc.slice(def.range.clone());
            let trimmed = piece.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !acc.is_empty() {
                acc.push('\n');
            }
            acc.push_str(trimmed);
            acc_uses_ref = acc_uses_ref || tex_uses_eq_ref(trimmed);
            let arc: Arc<str> = Arc::from(acc.as_str());
            let hash = hash_preamble(Some(arc.as_ref()));
            macro_block_starts.push(def.block_start);
            macro_prefixes.push((arc, hash, acc_uses_ref));
        }
        let list = md.math_index.known_labels();
        let known_labels = (!list.is_empty()).then(|| {
            let arc: Arc<[(String, String)]> = Arc::from(list);
            let hash = hash_labels(Some(arc.as_ref()));
            (arc, hash)
        });
        *self.math.context_cache.borrow_mut() = Some(MathDocContextCache {
            generation,
            revision,
            macro_block_starts,
            macro_prefixes,
            known_labels,
        });
    }

    pub(super) fn math_key(&self, formula: &MathSpan, em: Pixels, dark: bool) -> Key {
        let (doc, _) = self.editor.view();
        let tex = formula_tex(doc, formula);
        let syntax = self.editor.view_syntax();
        let tags_mode = MathTagsMode::from(self.markdown_options.auto_numbering);
        let physics = self.markdown_options.allow_physics_conflict;
        let eq_seed = if formula.kind == MathKind::Display {
            syntax.map_or(0, |md| md.math_index.eq_seed_for(formula.range.start))
        } else {
            0
        };
        let em_x10 = (f32::from(em) * 10.0).round() as u16;
        if self.editor.composition.is_none()
            && let Some(md) = syntax
        {
            self.ensure_math_doc_context(doc, md);
            let guard = self.math.context_cache.borrow();
            if let Some(ctx) = guard.as_ref() {
                let count = ctx
                    .macro_block_starts
                    .partition_point(|&start| start < formula.range.start);
                let (macro_preamble, macro_hash, preamble_uses_ref) = if count > 0 {
                    let (arc, hash, uses_ref) = &ctx.macro_prefixes[count - 1];
                    (Some(arc.clone()), *hash, *uses_ref)
                } else {
                    (None, 0, false)
                };
                let needs_labels = tex_uses_eq_ref(&tex) || preamble_uses_ref;
                let (known_labels, labels_hash) = if needs_labels {
                    match &ctx.known_labels {
                        Some((arc, hash)) => (Some(arc.clone()), *hash),
                        None => (None, 0),
                    }
                } else {
                    (None, 0)
                };
                return Key::with_prehashed_context(
                    tex,
                    formula.kind,
                    em_x10,
                    dark,
                    tags_mode,
                    physics,
                    eq_seed,
                    macro_hash,
                    labels_hash,
                    macro_preamble,
                    known_labels,
                );
            }
        }
        let macro_preamble = syntax.and_then(|md| {
            let mut out = String::new();
            for def in &md.math_index.macro_defs {
                if def.block_start >= formula.range.start {
                    break;
                }
                if def.range.end <= doc.len() {
                    let piece = doc.slice(def.range.clone());
                    let trimmed = piece.trim();
                    if !trimmed.is_empty() {
                        if !out.is_empty() {
                            out.push('\n');
                        }
                        out.push_str(trimmed);
                    }
                }
            }
            (!out.is_empty()).then(|| Arc::<str>::from(out))
        });
        let needs_labels = tex_uses_eq_ref(&tex)
            || macro_preamble
                .as_deref()
                .is_some_and(tex_uses_eq_ref);
        let known_labels = if needs_labels {
            syntax.and_then(|md| {
                let list = md.math_index.known_labels();
                (!list.is_empty()).then(|| Arc::<[(String, String)]>::from(list))
            })
        } else {
            None
        };
        Key::with_context(
            tex,
            formula.kind,
            em_x10,
            dark,
            tags_mode,
            physics,
            eq_seed,
            macro_preamble,
            known_labels,
        )
    }

    pub(super) fn math_by_start(&self, start: usize) -> Option<MathSpan> {
        let syntax = self.editor.view_syntax()?;
        if let Ok(i) = syntax
            .math
            .binary_search_by_key(&start, |formula| formula.range.start)
        {
            return Some(syntax.math[i].clone());
        }
        syntax
            .code_block_at(start)
            .filter(|block| {
                block.is_math_fence_with(self.markdown_options.code_block_math)
                    && block.range.start == start
            })
            .map(math_span_from_fence)
    }

    pub(super) fn math_at(&self, offset: usize) -> Option<MathSpan> {
        let syntax = self.editor.view_syntax()?;
        let i = syntax
            .math
            .partition_point(|formula| formula.range.start <= offset);
        if let Some(formula) = i
            .checked_sub(1)
            .and_then(|idx| syntax.math.get(idx))
            .filter(|formula| offset <= formula.range.end)
        {
            return Some(formula.clone());
        }
        syntax
            .code_block_at(offset)
            .filter(|block| block.is_math_fence_with(self.markdown_options.code_block_math))
            .map(math_span_from_fence)
    }

    pub(super) fn empty_inline_math(&self) -> Option<Range<usize>> {
        let (MathKind::Inline, start) = self.math.edit? else {
            return None;
        };
        let (doc, selection) = self.editor.view();
        let head = selection.head;
        let width = head.checked_sub(start)?;
        if !selection.range().is_empty() || !(1..=2).contains(&width) || head + width > doc.len() {
            return None;
        }
        let range = start..head + width;
        doc.slice(range.clone())
            .bytes()
            .all(|byte| byte == b'$')
            .then_some(range)
    }

    pub(super) fn editing_math(&self, formula: &MathSpan, focused: bool) -> bool {
        if self.editor.source {
            return false;
        }
        if formula.kind == MathKind::Display {
            if self.math.press.is_some() || !focused {
                return false;
            }
            let (_, selection) = self.editor.view();
            let selection = selection.range();
            let overlaps =
                selection.start <= formula.range.end && selection.end >= formula.range.start;
            // 块级公式必须显式进入编辑（点击/回车/插入），避免失焦收起后重新聚焦自动展开；
            // 失焦时由 `stop_blink` 统一收起并清除 `math_edit`。
            return self.math.edit == Some((MathKind::Display, formula.range.start)) && overlaps;
        }
        if self.math.press == Some(formula.range.start) {
            return false;
        }
        let Some(syntax) = self.editor.view_syntax() else {
            return false;
        };
        let ctx = self.reveal_context(syntax, focused);
        super::reveal::is_inline_math_revealed(&ctx, self.active_reveal_freeze(), formula)
    }

    /// 当前正在编辑的块级公式（用于渲染源码面板与高度估算）。
    pub(super) fn editing_display_math(&self) -> Option<MathSpan> {
        if self.editor.source {
            return None;
        }
        let (MathKind::Display, start) = self.math.edit? else {
            return None;
        };
        self.math_by_start(start)
            .filter(|formula| formula.kind == MathKind::Display)
    }

    /// 估算块级公式源码面板自身的自然像素高度（用于展开首帧与高度表估算）。
    pub(super) fn estimate_math_source_height(
        &self,
        formula: &MathSpan,
        content_width: f32,
    ) -> f32 {
        let doc = &self.editor.doc;
        let code_font = self.scale.code_font_size();
        let code_line = self.scale.code_line_height();
        let open_line = doc.line_at(formula.open.start);
        let close_line = doc.line_at(formula.close.start);
        let mut source_h = if open_line == close_line {
            let gutter = layout::code_gutter_width(1);
            let code_w = (content_width - gutter - 48.0).max(80.0);
            let (_, raw) = doc.line(open_line);
            (layout::estimate_wrapped_lines(&raw, code_w, code_font, true) * code_line)
                .max(code_line)
        } else if formula.content.is_empty() {
            code_line
        } else {
            let first = doc.line_at(formula.content.start);
            let last = close_line.saturating_sub(1).max(first);
            let total = last.saturating_sub(first) + 1;
            let gutter = layout::code_gutter_width(total);
            let code_w = (content_width - gutter - 48.0).max(80.0);
            let mut h = 0.0f32;
            for line in first..=last {
                let (_, raw) = doc.line(line);
                h += layout::estimate_wrapped_lines(&raw, code_w, code_font, true) * code_line;
            }
            h.max(code_line)
        };
        source_h += metrics::CODE_PAD_TOP + metrics::CODE_PAD_BOTTOM;
        source_h
    }

    pub(super) fn open_math(&mut self, start: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.readonly {
            return;
        }
        let Some(formula) = self.math_by_start(start) else {
            return;
        };
        self.math.edit = Some((formula.kind, start));
        if formula.kind == MathKind::Display {
            self.diagram.edit = None;
        }
        self.editor.focus.focus(window);
        self.editor.caret_on = true;
        self.editor.selection = match formula.kind {
            MathKind::Inline => Selection {
                anchor: formula.content.start,
                head: formula.content.end,
            },
            MathKind::Display => {
                let content = self.editor.doc.slice(formula.content.clone());
                Selection::caret(
                    formula.content.start + content.trim_end_matches(['\r', '\n']).len(),
                )
            }
        };
        self.editor.preferred_x.set(None);
        if formula.kind == MathKind::Display {
            self.sync_source_reveals_for(RevealKind::Math, Some(start));
            cx.notify();
        } else {
            self.relayout_math([start], cx);
        }
    }

    pub(crate) fn insert_math_block(
        &mut self,
        fence: Option<Range<usize>>,
        cx: &mut Context<Self>,
    ) {
        self.insert_math_block_with_delim(fence, "$$", "$$", cx);
    }

    fn insert_math_block_with_delim(
        &mut self,
        fence: Option<Range<usize>>,
        open: &str,
        close: &str,
        cx: &mut Context<Self>,
    ) {
        let doc = &self.editor.doc;
        let range = fence
            .clone()
            .unwrap_or_else(|| self.editor.selection.range());
        let body = if fence.is_some() {
            String::new()
        } else {
            doc.slice(range.clone())
        };
        let line = doc.line_at(range.start);
        let nl = self.newline();
        let at_line_start = range.start == doc.line_start(line) || fence.is_some();
        let at_line_end = range.end == doc.line_end(doc.line_at(range.end));
        let prefix = if at_line_start { "" } else { nl };
        let suffix = if at_line_end { "" } else { nl };
        let start = range.start + prefix.len();
        let head = start + open.len() + nl.len() + body.len();
        let text = [prefix, open, nl, &body, nl, close, suffix].concat();
        self.math.edit = Some((MathKind::Display, start));
        self.replace_with_selection(range, &text, Selection::caret(head), cx);
    }

    pub(super) fn handle_math_enter(&mut self, cx: &mut Context<Self>) -> bool {
        let head = self.editor.selection.head;
        if let Some(formula) = self.math_at(head)
            && formula.kind == MathKind::Display
        {
            let doc = &self.editor.doc;
            let single_line = doc.line_at(formula.open.start) == doc.line_at(formula.close.start);
            let outside_body = if single_line {
                head < formula.content.start || head > formula.close.start
            } else {
                head < formula.content.start || head >= formula.close.start
            };
            if outside_body {
                let target = formula.content.start;
                self.math.edit = Some((MathKind::Display, formula.range.start));
                self.editor.move_to(target, false);
                cx.notify();
            } else {
                self.insert(self.newline(), cx);
            }
            return true;
        }
        let doc = &self.editor.doc;
        let line = doc.line_at(head);
        let start = doc.line_start(line);
        let end = doc.line_end(line);
        if self.editor.selection.range().is_empty()
            && head == end
            && self
                .editor
                .parsed
                .code_block_at(head.saturating_sub(1))
                .is_none()
        {
            let line_text = doc.slice(start..end);
            match line_text.trim() {
                "$$" => {
                    self.insert_math_block_with_delim(Some(start..end), "$$", "$$", cx);
                    return true;
                }
                "\\[" => {
                    self.insert_math_block_with_delim(Some(start..end), "\\[", "\\]", cx);
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    /// 方向键只能定位到公式正文，正文末尾的换行仍归闭合围栏。
    pub(super) fn math_navigation_span(&self, formula: &MathSpan) -> Range<usize> {
        math_navigation_span(&self.editor.doc, formula)
    }

    pub(super) fn math_navigation_exit(&self, head: usize, direction: &str) -> Option<usize> {
        let formula = self.editing_display_math()?;
        let doc = &self.editor.doc;
        let span = self.math_navigation_span(&formula);
        let row = doc.line_at(head);
        let open = doc.line_at(formula.open.start);
        let close = doc.line_at(formula.close.start);
        let forward = match direction {
            "up" if row <= doc.line_at(span.start) => false,
            "left" if head <= span.start => false,
            "down" if row >= doc.line_at(span.end) => true,
            "right" if head >= span.end => true,
            _ => return None,
        };
        if matches!(direction, "up" | "down")
            && self.keyboard_visual_subline(head, forward)
                .is_some_and(|offset| (span.start..=span.end).contains(&offset))
        {
            return None;
        }
        let edge = if forward { close } else { open };
        Some(self.next_keyboard_line(edge, forward).map_or(head, |line| {
            if forward {
                self.live_content_start(line)
            } else {
                doc.line_end(line)
            }
        }))
    }

    pub(super) fn finish_math_block(&mut self, start: usize, cx: &mut Context<Self>) {
        let Some(formula) = self.math_by_start(start) else {
            return;
        };
        let close_line = self.editor.doc.line_at(formula.range.end);
        self.math.edit = None;
        self.sync_source_reveals_for(RevealKind::Math, None);
        self.move_out_after_block_line(close_line, cx);
    }

    pub(super) fn close_or_complete_math(&mut self, cx: &mut Context<Self>) -> bool {
        if self.editor.source {
            return false;
        }
        if let Some((MathKind::Display, start)) = self.math.edit
            && self
                .math_by_start(start)
                .is_some_and(|formula| formula.kind == MathKind::Display)
        {
            self.finish_math_block(start, cx);
            return true;
        }
        if let Some(empty) = self.empty_inline_math() {
            self.math.edit = None;
            self.editor.move_to(empty.end, false);
            self.relayout_math([empty.start], cx);
            return true;
        }
        let doc = &self.editor.doc;
        let head = self.editor.selection.head;
        if self.math.edit.is_some()
            && let Some(formula) = self.math_at(head)
            && formula.kind == MathKind::Inline
        {
            let start = formula.range.start;
            let end = formula.range.end;
            self.math.edit = None;
            self.editor.move_to(end, false);
            self.relayout_math([start], cx);
            return true;
        }
        if !self.editor.selection.range().is_empty()
            || !self.markdown_options.inline_math
            || self.math_at(head).is_some()
        {
            return false;
        }
        let line = doc.line_at(head);
        let before = doc.slice(doc.line_start(line)..head);
        let width = before
            .bytes()
            .rev()
            .take_while(|&byte| byte == b'$')
            .count();
        if !(1..=2).contains(&width)
            || before[..before.len() - width]
                .bytes()
                .rev()
                .take_while(|&b| b == b'\\')
                .count()
                % 2
                != 0
            || self
                .editor
                .parsed
                .code_block_at(head.saturating_sub(1))
                .is_some()
            || self
                .editor
                .parsed
                .styles_in(head - width..head)
                .any(|style| style.style == pumice_core::Style::Code)
        {
            return false;
        }
        let delimiter = if width == 1 { "$" } else { "$$" };
        self.math.edit = Some((MathKind::Inline, head - width));
        self.replace_with_selection(head..head, delimiter, Selection::caret(head), cx);
        true
    }

    pub(super) fn watch_math(&mut self, cx: &mut Context<Self>) {
        if self.math.watch.is_some() || !self.math.renderer.pending() {
            return;
        }
        let notify = self.math.renderer.notifier();
        self.math.watch = Some(cx.spawn(async move |weak, cx| {
            loop {
                let notified = notify.notified();
                let still_pending = weak
                    .update(cx, |this, cx| {
                        let changed = this.math.renderer.poll();
                        if !changed.is_empty() && !this.editor.source {
                            // 只刷新当前文档中仍使用该 TeX 内容的公式（涵盖 `$`/`$$`/`\(`/`\[`/` ```math `）。
                            let mut offsets = this.editor.view_syntax().map_or_else(Vec::new, |md| {
                                let (doc, _) = this.editor.view();
                                let mut out: Vec<usize> = md
                                    .math
                                    .iter()
                                    .filter(|formula| {
                                        changed.iter().any(|key| {
                                            formula.kind == key.kind
                                                && formula_tex(doc, formula) == key.tex
                                        })
                                    })
                                    .map(|formula| formula.range.start)
                                    .collect();
                                for block in md.code_blocks.iter().filter(|b| {
                                    b.is_math_fence_with(this.markdown_options.code_block_math)
                                }) {
                                    if changed.iter().any(|key| {
                                        key.kind == MathKind::Display
                                            && doc.slice(block.content.clone()) == key.tex
                                    }) {
                                        out.push(block.range.start);
                                    }
                                }
                                out
                            });
                            // 连续快速输入期间，刚完成的前序在途帧（key 可能已落后当前源码）也立即晋升为保底预览并刷新画面。
                            {
                                let mut previews = this.math.previews.borrow_mut();
                                for (&start, state) in previews.iter_mut() {
                                    for key in &changed {
                                        if let Some(image) = this.math.renderer.peek_ok(key)
                                            && state.promote_if_newer(key, image)
                                        {
                                            offsets.push(start);
                                        }
                                    }
                                }
                            }
                            this.relayout_math(offsets, cx);
                        }
                        if !changed.is_empty() {
                            this.refresh_lightbox(cx);
                        }
                        let pending = this.math.renderer.pending();
                        if !pending {
                            this.math.watch = None;
                        }
                        pending
                    })
                    .unwrap_or(false);
                if !still_pending {
                    break;
                }
                notified.await;
            }
        }));
    }

    /// 文档级 `\label` / 自动编号 / 顶层宏索引变化时，仅联动刷新受影响的公式与交叉引用。
    pub(super) fn relayout_math_for_index_change(
        &mut self,
        prev: &MathDocIndex,
        cx: &mut Context<Self>,
    ) {
        if self.editor.source {
            return;
        }
        let next = &self.editor.parsed.math_index;
        if prev == next {
            return;
        }
        let labels_changed = prev.labels != next.labels;
        let macros_changed = prev.macro_defs != next.macro_defs;
        let blocks_changed = prev.blocks != next.blocks;

        let earliest_macro_change = if macros_changed {
            let mut idx = 0;
            while idx < prev.macro_defs.len()
                && idx < next.macro_defs.len()
                && prev.macro_defs[idx] == next.macro_defs[idx]
            {
                idx += 1;
            }
            let a = prev.macro_defs.get(idx).map(|d| d.block_start);
            let b = next.macro_defs.get(idx).map(|d| d.block_start);
            match (a, b) {
                (Some(x), Some(y)) => Some(x.min(y)),
                (x, y) => x.or(y),
            }
        } else {
            None
        };

        let mut offsets = Vec::new();
        let doc = &self.editor.doc;
        if blocks_changed {
            for entry in &next.blocks {
                let prev_seed = prev.eq_seed_for(entry.start);
                if prev_seed != entry.eq_seed {
                    offsets.push(entry.start);
                }
            }
        }
        if labels_changed || earliest_macro_change.is_some() {
            for formula in &self.editor.parsed.math {
                let after_macro = earliest_macro_change
                    .is_some_and(|cut| formula.range.start > cut);
                let has_ref = labels_changed
                    && formula.content.end <= doc.len()
                    && tex_uses_eq_ref(&doc.slice(formula.content.clone()));
                if after_macro || has_ref {
                    offsets.push(formula.range.start);
                }
            }
            for block in self
                .editor
                .parsed
                .code_blocks
                .iter()
                .filter(|b| b.is_math_fence_with(self.markdown_options.code_block_math))
            {
                let after_macro = earliest_macro_change
                    .is_some_and(|cut| block.range.start > cut);
                let has_ref = labels_changed
                    && block.content.end <= doc.len()
                    && tex_uses_eq_ref(&doc.slice(block.content.clone()));
                if after_macro || has_ref {
                    offsets.push(block.range.start);
                }
            }
        }
        if !offsets.is_empty() {
            self.relayout_math(offsets, cx);
        }
    }

    /// 取走“需调度公式错误宽限唤醒”的一次性标记。
    pub(super) fn take_math_error_wake(&self) -> bool {
        self.math.error_wake_pending.replace(false)
    }

    pub(super) fn schedule_math_error_wake(&mut self, cx: &mut Context<Self>) {
        if self.math.error_timer.is_some() {
            return;
        }
        let next_wait = {
            let previews = self.math.previews.borrow();
            previews
                .values()
                .filter_map(|state| {
                    state
                        .error
                        .as_ref()
                        .map(|(_, _, since)| ERROR_GRACE_DELAY.saturating_sub(since.elapsed()))
                })
                .filter(|wait| !wait.is_zero())
                .min()
        };
        let Some(wait) = next_wait else {
            return;
        };
        self.math.error_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(wait + Duration::from_millis(8))
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.math.error_timer = None;
                cx.notify();
            });
        }));
    }

    /// 维护编辑态公式的保底预览状态并解析应展示的错误与保底图像。
    ///
    /// `result` 为当前输入的即时渲染结果；返回 `(last_good, 已过宽限的错误)`。
    /// 测高路径（`measure_only`）只读取既有状态，不写回、不设置错误唤醒标记。
    pub(super) fn math_preview_state(
        &self,
        start: usize,
        key: &Key,
        result: Option<&Rendered>,
        measure_only: bool,
    ) -> (Option<FormulaImage>, Option<String>) {
        match result {
            Some(Ok(_)) => {
                if !measure_only {
                    let mut previews = self.math.previews.borrow_mut();
                    let state = previews.entry(start).or_default();
                    state.record_key(key);
                    if let Some(Ok(image)) = result {
                        state.last_good = Some(image.clone());
                        state.last_good_key = Some(key.clone());
                    }
                    state.error = None;
                }
                (None, None)
            }
            Some(Err(err)) => {
                if measure_only {
                    let previews = self.math.previews.borrow();
                    let state = previews.get(&start);
                    let show = state.and_then(|s| s.error.as_ref()).is_some_and(
                        |(err_key, _, since)| {
                            err_key == key && since.elapsed() >= ERROR_GRACE_DELAY
                        },
                    );
                    (
                        state.and_then(|s| s.last_good.clone()),
                        show.then(|| err.clone()),
                    )
                } else {
                    let mut previews = self.math.previews.borrow_mut();
                    let state = previews.entry(start).or_default();
                    state.record_key(key);
                    let since = match &state.error {
                        Some((prev_key, _, since)) if prev_key == key => *since,
                        _ => {
                            let now = Instant::now();
                            state.error = Some((key.clone(), err.clone(), now));
                            now
                        }
                    };
                    let show = since.elapsed() >= ERROR_GRACE_DELAY;
                    if !show {
                        self.math.error_wake_pending.set(true);
                    }
                    (state.last_good.clone(), show.then(|| err.clone()))
                }
            }
            None => {
                if measure_only {
                    let previews = self.math.previews.borrow();
                    (
                        previews.get(&start).and_then(|s| s.last_good.clone()),
                        None,
                    )
                } else {
                    let mut previews = self.math.previews.borrow_mut();
                    let state = previews.entry(start).or_default();
                    state.record_key(key);
                    (state.last_good.clone(), None)
                }
            }
        }
    }

    /// 编辑态首帧尚未就绪时的空白占位高度（命中缓存逻辑尺寸则沿用，否则为 0）。
    pub(super) fn math_placeholder_height(&self, key: &Key) -> Pixels {
        self.math.renderer
            .size_hint(key)
            .map_or(px(0.), |(_, h)| px(h))
    }

    pub(super) fn copy_math_source(&mut self, start: usize, cx: &mut Context<Self>) {
        let Some(formula) = self.math_by_start(start) else {
            return;
        };
        if formula.kind != MathKind::Display {
            return;
        }
        let range = math_copy_range(&self.editor.doc, &formula);
        code_block::copy_code_block(self, start, range, cx);
    }

    /// 估算块级公式（折叠态图片或编辑态源码面板+实时预览）的像素高度。
    pub(super) fn estimate_math_block_height(
        &self,
        formula: &MathSpan,
        content_width: f32,
        dark: bool,
    ) -> Option<f32> {
        if self.editor.source || formula.kind != MathKind::Display {
            return None;
        }
        let key = self.math_key(
            formula,
            px(self.scale.body_size() * metrics::MATH_DISPLAY_SCALE),
            dark,
        );
        let snap = self
            .source_reveals
            .borrow()
            .snapshot(RevealKind::Math, formula.range.start);
        if snap.is_some() || self.math.edit == Some((formula.kind, formula.range.start)) {
            let progress = snap.map_or(1.0, |s| s.progress);
            let image_h = self
                .math.previews
                .borrow()
                .get(&formula.range.start)
                .and_then(|state| state.last_good.as_ref())
                .map(|image| {
                    if image.empty_macro {
                        self.scale.body_line()
                    } else {
                        f32::from(formula_display_height(image))
                    }
                })
                .or_else(|| self.math.renderer.size_hint(&key).map(|(_, h)| h))
                .unwrap_or(0.0);
            let source_h = snap
                .and_then(|s| s.measured_height)
                .unwrap_or_else(|| self.estimate_math_source_height(formula, content_width));
            // 无外壳实时预览：仅按进度插值间距与公式图高度（无图时为空占位 0 高）。
            let preview_h = if image_h > 0.0 {
                PREVIEW_GAP * progress + image_h
            } else {
                0.0
            };
            return Some(source_h * progress + preview_h);
        }
        match self.math.renderer.get(&key, false, false) {
            Some(Ok(image)) => {
                if image.empty_macro {
                    Some(self.scale.body_line())
                } else {
                    Some(f32::from(formula_display_height(&image)))
                }
            }
            _ => None,
        }
    }

    /// 折叠卡片与实时预览共用的公式右上角工具条（LaTeX 标签 + 灯箱预览 + 复制）。
    pub(super) fn math_preview_toolbar(
        &self,
        start: usize,
        previewable: bool,
        theme: Theme,
        entity: &Entity<Self>,
        scope: code_block::ToolbarScope,
    ) -> AnyElement {
        let hover_key: SharedString = format!("math:{start}").into();
        let hovered = self.hover.is_hovered(&hover_key);
        let copied = self.code_block.is_copied(start);
        let visible = hovered || copied;
        let label = code_block::render_readonly_lang_label(
            "LaTeX",
            visible,
            code_block::ToolbarSurface::FloatingPreview,
            theme,
        );
        let preview_owner = entity.clone();
        let on_preview = previewable.then(|| {
            Box::new(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                preview_owner.update(cx, |this, cx| {
                    this.open_math_lightbox(start, window, cx);
                });
            }) as Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>
        });
        let copy_owner = entity.clone();
        code_block::render_block_toolbar(
            start,
            scope,
            Some(label),
            copied,
            visible,
            code_block::ToolbarSurface::FloatingPreview,
            on_preview,
            move |_, _, cx| {
                copy_owner.update(cx, |this, cx| {
                    this.copy_math_source(start, cx);
                });
            },
        )
    }

    /// 编辑态公式的实时预览：位于源码面板下方，无卡片外壳；编辑中点击预览不退出源码编辑，收起动画中点击可重新展开。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_math_live_preview(
        &self,
        start: usize,
        width: Pixels,
        content: AnyElement,
        reveal_progress: f32,
        reopen_owner: Option<Entity<Self>>,
        show_toolbar: bool,
        previewable: bool,
        theme: Theme,
        entity: &Entity<Self>,
    ) -> AnyElement {
        let right_owner = entity.clone();
        let mut container = div()
            .id(("math-live-preview", start))
            .mt(px(PREVIEW_GAP * reveal_progress))
            .w(width)
            .flex()
            .justify_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                let pos = event.position;
                right_owner.update(cx, |this, cx| {
                    this.handle_editor_right_click(
                        pos,
                        Some(super::context::ExplicitRightClickTarget::MathBlock(start)),
                        window,
                        cx,
                    );
                });
            })
            .child(content);
        if show_toolbar {
            let toolbar = self.math_preview_toolbar(
                start,
                previewable,
                theme,
                entity,
                code_block::ToolbarScope::LivePreview,
            );
            container = self.attach_preview_hover_toolbar(
                container,
                format!("math:{start}").into(),
                entity,
                toolbar,
            );
        }
        if let Some(owner) = reopen_owner {
            container = container.cursor_pointer().on_click(move |_, win, cx| {
                owner.update(cx, |this, cx| {
                    this.open_math(start, win, cx);
                });
            });
        }
        container.into_any_element()
    }

    pub(super) fn relayout_math(
        &mut self,
        offsets: impl IntoIterator<Item = usize>,
        cx: &mut Context<Self>,
    ) {
        let offsets: Vec<_> = offsets.into_iter().collect();
        if offsets.is_empty() || self.editor.source {
            return;
        }
        let anchor = self.capture_viewport_anchor();
        let width = self.fallback_content_width();
        let mut items = Vec::new();
        for offset in offsets {
            let row = self.editor.rows.row(&self.editor.doc, offset);
            let (_, span) = self.editor.rows.range(&self.editor.doc, row);
            self.editor.shapes.borrow_mut().remove(&span.start);
            items.push(self.editor.item_at(offset));
        }
        items.sort_unstable();
        items.dedup();
        let item_count = self.editor.list_len();
        for ix in items.into_iter().filter(|&ix| ix < item_count) {
            let estimate = self.estimate_item_height(ix, width);
            self.editor.heights.invalidate(ix, Some(estimate));
            self.editor.list.splice(ix..ix + 1, 1);
        }
        self.restore_viewport_anchor(anchor);
        cx.notify();
    }
}

/// 块级公式可复制正文范围（去掉末尾换行，保留全部源码空白）。
pub(super) fn math_copy_range(
    doc: &pumice_core::Document,
    formula: &MathSpan,
) -> Range<usize> {
    let content = doc.slice(formula.content.clone());
    let len = content.trim_end_matches(['\r', '\n']).len();
    formula.content.start..formula.content.start + len
}

pub(super) fn preview_image(image: FormulaImage, width: Pixels, fit: bool) -> AnyElement {
    let scale = if fit {
        (width / image.width).min(1.0)
    } else {
        1.0
    };
    let height = (image.ascent + image.descent) * scale;
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let _ = window.paint_image(bounds, Corners::default(), image.image.clone(), 0, false);
        },
    )
    .w(image.width * scale)
    .h(height)
    .flex_shrink_0()
    .into_any_element()
}

pub(super) fn preview_tag_image(tag: TagImage, row_height: Pixels, y_offset: Pixels) -> AnyElement {
    let tag_h = tag.ascent + tag.descent;
    let tag_w = tag.width;
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let rect = Bounds::new(
                point(bounds.left(), bounds.top() + y_offset),
                size(tag_w, tag_h),
            );
            let _ = window.paint_image(rect, Corners::default(), tag.image.clone(), 0, false);
        },
    )
    .w(tag_w)
    .h(row_height)
    .flex_shrink_0()
    .into_any_element()
}

pub(super) fn math_message(message: impl Into<SharedString>, theme: Theme, error: bool) -> Div {
    div()
        .text_size(px(metrics::BODY_SIZE * 0.8))
        .text_color(if error {
            theme.accent.danger
        } else {
            theme.text.secondary
        })
        .child(message.into())
}

fn math_navigation_span(doc: &Document, formula: &MathSpan) -> Range<usize> {
    let start = formula.content.start;
    let last = doc.line_at(formula.content.end.saturating_sub(1).max(start));
    start..formula.content.end.min(doc.line_end(last)).max(start)
}

#[cfg(test)]
mod tests {
    use super::math_navigation_span;
    use pumice_core::{Document, Markdown};

    #[test]
    fn keyboard_math_landing_uses_formula_body_and_empty_insertion_point() {
        let source = "上方\r\n\r\n$$\r\nα+1\r\n$$\r\n\r\n下方";
        let doc = Document::new(source);
        let md = Markdown::parse(source);
        assert_eq!(doc.slice(math_navigation_span(&doc, &md.math[0])), "α+1");

        let source = "$$\n$$";
        let doc = Document::new(source);
        let md = Markdown::parse(source);
        assert_eq!(math_navigation_span(&doc, &md.math[0]), 3..3);
    }
}
