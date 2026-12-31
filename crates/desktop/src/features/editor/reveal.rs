//! 实时模式（Live）语法展开与拖选冻结的单一真相源。
//!
//! 对齐 Typora 1.14.9 的 `.md-expand` 交互语义：
//! - 折叠光标（空选区）展开光标所在行内语法（含嵌套祖先）、替换/实体、Emoji、Ruby、
//!   行内公式/图片以及受设置控制的简单块级前缀；
//! - 鼠标按下与拖选全过程（`TextDrag::Pressed | TextDrag::Selecting`）严格锁定按下前
//!   捕获的完整 [`RevealSnapshot`]，彻底消除按下、滑动与命中偏移反馈引发的闪烁；
//! - 非空选区（拖选松手、双击/三击、`Shift+方向键`、`Ctrl+A`）默认保持行内富文本收起，
//!   仅在「零不可见选区保护」、显式编辑或选区继续覆盖已展开图片时维持对应源码。

use std::ops::Range;

use pumice_core::{Document, Markdown, MathKind, MathSpan, Picture, Selection, Style};

use super::state::TextDrag;

/// 实时模式计算语法展开态所需的只读上下文。
pub(super) struct RevealContext<'a> {
    pub doc: &'a Document,
    pub syntax: &'a Markdown,
    pub selection: Selection,
    /// 生效光标偏移：IME 预编辑期取 `ime.original.start`，其余取 `selection.head`。
    pub reveal_head: usize,
    pub composing: bool,
    pub focused: bool,
    pub expand_simple_block: bool,
    pub expanded_inline: Option<&'a Range<usize>>,
    pub math_edit: Option<(MathKind, usize)>,
    pub selected_picture: Option<PictureEdit>,
    pub dismissed_picture: Option<usize>,
    pub ignore_line_break: bool,
    pub find_hits: &'a [Range<usize>],
}

/// 预览点击进入属性编辑，拖选或键盘扩选则允许选区跨过图片边界。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PictureEdit {
    Explicit(usize),
    Selection(usize),
}

impl PictureEdit {
    fn start(self) -> usize {
        match self {
            Self::Explicit(start) | Self::Selection(start) => start,
        }
    }

    fn retains(self, picture: &Picture, sel: &Range<usize>) -> bool {
        self.start() == picture.range.start
            && match self {
                Self::Explicit(_) => is_explicit_edit_retained(&picture.range, sel),
                Self::Selection(_) => picture_selection_retains(&picture.range, sel),
            }
    }
}

/// 按下鼠标瞬间捕获的完整展开快照。
///
/// 在 `TextDrag::Pressed | TextDrag::Selecting` 期间作为正文行、合并段落、块级视图、
/// 行内公式、图片与表格单元格的唯一展开来源，确保整个按下与拖选周期零重排。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RevealSnapshot {
    /// 通用展开区间（行内 owner、替换/实体、Emoji、Ruby、标题前缀、Alert 标签、TOC、LinkDef、FootnoteDef、Rule）。
    pub spans: Vec<Range<usize>>,
    /// 处于源码展开态的行内公式起点（`MathKind::Inline`）。
    pub inline_maths: Vec<usize>,
    /// 处于源码展开态的块级或行内图片起点。
    pub pictures: Vec<usize>,
    /// 处于源码编辑态的 `[TOC]` 首行号，防止拖动期间突然折叠成目录卡片引发垂直跳动。
    pub toc_lines: Vec<usize>,
    /// 处于高亮编辑态的 `LinkDef` / `FootnoteDef` 块起点，供 `block_view` 与行渲染共享。
    pub focused_defs: Vec<usize>,
    /// 开启 `ignore_line_break` 时按下前未折叠连续空格的光标锚点。
    pub active_caret: Option<usize>,
}

/// 实时模式下 `Shift+←/→` 视觉步进结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VisualStep {
    /// 目标落在当前行内的精确字节偏移。
    Offset(usize),
    /// 当前行剩余内容均为隐藏定界符，需跨至上一可见行行尾。
    PrevLine,
    /// 当前行剩余内容均为隐藏定界符，需跨至下一可见行正文起点。
    NextLine,
}

/// 根据当前拖选阶段返回生效的冻结快照；仅在非 IME 预编辑且处于按下/拖动期生效。
pub(super) fn active_freeze<'a>(
    text_drag: &TextDrag,
    snapshot: Option<&'a RevealSnapshot>,
    composing: bool,
) -> Option<&'a RevealSnapshot> {
    if composing {
        return None;
    }
    match text_drag {
        TextDrag::Idle => None,
        TextDrag::Pressed(_) | TextDrag::Selecting => snapshot,
    }
}

/// 捕获鼠标按下前的完整展开快照，保证按下与拖动全过程与按下前一帧像素级一致。
pub(super) fn capture_press_snapshot(ctx: &RevealContext<'_>) -> RevealSnapshot {
    if ctx.composing {
        return RevealSnapshot::default();
    }
    let mut snap = RevealSnapshot::default();
    let sel = ctx.selection.range();
    let doc_len = ctx.doc.len();

    // 1. 行内定界符与退格进入态（与 `resolve_line_reveals` 保持一致）。
    if sel.is_empty() {
        for owner in ctx.syntax.inline_owners_at(ctx.reveal_head) {
            push_unique(&mut snap.spans, owner);
        }
        if let Some(owner) = ctx.expanded_inline
            && owner.start <= ctx.reveal_head
            && ctx.reveal_head <= owner.end
        {
            push_unique(&mut snap.spans, owner.clone());
        }
    } else {
        for owner in ctx.syntax.inline_owners_for_selection(sel.clone()) {
            push_unique(&mut snap.spans, owner);
        }
    }

    for picture in revealed_pictures(ctx, None) {
        snap.pictures.push(picture.range.start);
        collect_picture_spans(ctx.syntax, picture, None, &mut snap.spans);
    }

    // 查找命中驱动的展开不依赖 `focused`，按下拖选前同步捕获以避免拖动期闪烁。
    if !ctx.find_hits.is_empty() {
        let mut seen_lines = Vec::new();
        for hit in ctx.find_hits {
            for owner in ctx.syntax.inline_owners_overlapping_hidden(hit.clone()) {
                push_unique(&mut snap.spans, owner);
            }
            collect_find_atoms(ctx, hit, &mut snap.spans);

            let m_idx = ctx
                .syntax
                .math
                .partition_point(|f| f.range.end <= hit.start);
            for formula in &ctx.syntax.math[m_idx..] {
                if formula.range.start >= hit.end {
                    break;
                }
                if formula.kind == MathKind::Inline && !snap.inline_maths.contains(&formula.range.start) {
                    snap.inline_maths.push(formula.range.start);
                }
            }

            let ld_idx = ctx
                .syntax
                .link_defs
                .partition_point(|d| d.range.end <= hit.start);
            for def in &ctx.syntax.link_defs[ld_idx..] {
                if def.range.start >= hit.end {
                    break;
                }
                if !snap.focused_defs.contains(&def.range.start) {
                    snap.focused_defs.push(def.range.start);
                }
                push_unique(&mut snap.spans, def.range.clone());
            }

            let fn_idx = ctx
                .syntax
                .footnote_defs
                .partition_point(|d| d.range.end <= hit.start);
            for def in &ctx.syntax.footnote_defs[fn_idx..] {
                if def.range.start >= hit.end {
                    break;
                }
                if !snap.focused_defs.contains(&def.range.start) {
                    snap.focused_defs.push(def.range.start);
                }
                push_unique(&mut snap.spans, def.range.clone());
            }

            let first_line = ctx.doc.line_at(hit.start.min(doc_len));
            let last_line = ctx
                .doc
                .line_at(hit.end.saturating_sub(1).max(hit.start).min(doc_len));
            for line in first_line..=last_line {
                if seen_lines.contains(&line) {
                    continue;
                }
                seen_lines.push(line);
                let line_start = ctx.doc.line_start(line);
                let line_end = ctx.doc.line_end(line);
                let line_span = line_start..line_end;
                collect_find_line_block_reveals(
                    ctx,
                    line,
                    line_start,
                    line_start,
                    &line_span,
                    &mut snap.spans,
                );
                if is_toc_editing(ctx, None, line) && !snap.toc_lines.contains(&line) {
                    snap.toc_lines.push(line);
                }
                for block in ctx.syntax.blocks_at_line(line) {
                    if matches!(
                        block.kind,
                        pumice_core::BlockKind::FootnoteDef | pumice_core::BlockKind::LinkDef
                    ) && has_find_hit(ctx.find_hits, &block.range)
                        && !snap.focused_defs.contains(&block.range.start)
                    {
                        snap.focused_defs.push(block.range.start);
                    }
                }
            }
        }
    }

    if !ctx.focused {
        return snap;
    }

    // 2. 替换/实体、Emoji、Ruby。
    collect_replacements(ctx, None, &mut snap.spans);
    collect_emojis(ctx, None, &mut snap.spans);
    collect_rubies(ctx, None, &mut snap.spans);

    // 3. 简单块级元素（标题前缀、Alert 标签、`[TOC]`、水平分割线）。
    let head_line = ctx.doc.line_at(ctx.reveal_head.min(doc_len));
    let mut candidate_lines = vec![head_line];
    if !sel.is_empty() {
        let start_line = ctx.doc.line_at(sel.start.min(doc_len));
        let end_line = ctx.doc.line_at(sel.end.min(doc_len));
        if !candidate_lines.contains(&start_line) {
            candidate_lines.push(start_line);
        }
        if !candidate_lines.contains(&end_line) {
            candidate_lines.push(end_line);
        }
    }
    for line in candidate_lines {
        let line_start = ctx.doc.line_start(line);
        let line_end = ctx.doc.line_end(line);
        let line_span = line_start..line_end;
        collect_line_block_reveals(ctx, line, line_start, line_start, &line_span, &mut snap.spans);
        if is_toc_editing(ctx, None, line) && !snap.toc_lines.contains(&line) {
            snap.toc_lines.push(line);
        }
    }

    // 4. 引用链接定义与脚注定义（行展开 + 块透明度同步捕获）。
    let probe_start = sel.start.min(ctx.reveal_head);
    let probe_end = sel.end.max(ctx.reveal_head);
    let ld_idx = ctx
        .syntax
        .link_defs
        .partition_point(|d| d.range.end < probe_start);
    for def in &ctx.syntax.link_defs[ld_idx..] {
        if def.range.start > probe_end {
            break;
        }
        if def_range_hit(ctx, &def.range) {
            if !snap.focused_defs.contains(&def.range.start) {
                snap.focused_defs.push(def.range.start);
            }
            if ctx.expand_simple_block {
                push_unique(&mut snap.spans, def.range.clone());
            }
        }
    }
    let fn_idx = ctx
        .syntax
        .footnote_defs
        .partition_point(|d| d.range.end < probe_start);
    for def in &ctx.syntax.footnote_defs[fn_idx..] {
        if def.range.start > probe_end {
            break;
        }
        if def_range_hit(ctx, &def.range) {
            if !snap.focused_defs.contains(&def.range.start) {
                snap.focused_defs.push(def.range.start);
            }
            if ctx.expand_simple_block {
                push_unique(&mut snap.spans, def.range.clone());
            }
        }
    }
    // 脚注定义可能存在多段续行，`block_view` 以 `TopBlock.range` 判定高亮态，需一并捕获。
    for block in ctx.syntax.blocks_at_line(head_line) {
        if matches!(
            block.kind,
            pumice_core::BlockKind::FootnoteDef | pumice_core::BlockKind::LinkDef
        ) && def_range_hit(ctx, &block.range)
            && !snap.focused_defs.contains(&block.range.start)
        {
            snap.focused_defs.push(block.range.start);
        }
    }

    // 5. 行内数学公式。
    let math_idx = ctx
        .syntax
        .math
        .partition_point(|f| f.range.end < probe_start);
    for formula in &ctx.syntax.math[math_idx..] {
        if formula.range.start > probe_end {
            break;
        }
        if formula.kind == MathKind::Inline && is_inline_math_revealed(ctx, None, formula) {
            snap.inline_maths.push(formula.range.start);
        }
    }
    if let Some((MathKind::Inline, start)) = ctx.math_edit
        && !snap.inline_maths.contains(&start)
        && let Some(formula) = ctx
            .syntax
            .math
            .iter()
            .find(|f| f.kind == MathKind::Inline && f.range.start == start)
        && is_inline_math_revealed(ctx, None, formula)
    {
        snap.inline_maths.push(start);
    }

    // 6. 忽略换行模式下的空白折叠锚点。
    if ctx.ignore_line_break && sel.is_empty() {
        snap.active_caret = Some(ctx.reveal_head);
    }

    snap
}

/// 从冻结快照中截取与 `span` 相交的已展开区间。
fn frozen_spans_in(snap: &RevealSnapshot, span: &Range<usize>) -> Vec<Range<usize>> {
    snap.spans
        .iter()
        .filter(|r| r.start <= span.end && r.end >= span.start)
        .cloned()
        .collect()
}

/// 解析正文行与表格单元格共用的行内定界符、退格进入态以及替换/Emoji/Ruby 展开区间。
fn resolve_common_inline_reveals(
    ctx: &RevealContext<'_>,
    span: &Range<usize>,
) -> Vec<Range<usize>> {
    let sel = ctx.selection.range();
    let mut revealed = if ctx.composing || sel.is_empty() {
        ctx.syntax.inline_owners_at(ctx.reveal_head)
    } else {
        ctx.syntax.inline_owners_for_selection(sel.clone())
    };

    if !ctx.composing
        && sel.is_empty()
        && let Some(owner) = ctx.expanded_inline
        && owner.start <= ctx.reveal_head
        && ctx.reveal_head <= owner.end
    {
        push_unique(&mut revealed, owner.clone());
    }

    for picture in revealed_pictures(ctx, Some(span)) {
        collect_picture_spans(ctx.syntax, picture, Some(span), &mut revealed);
    }

    // 查找框聚焦时 `ctx.focused` 为 false，查找驱动的按需展开独立于焦点状态运行。
    if !ctx.find_hits.is_empty() {
        for hit in pumice_core::hits_in_row(ctx.find_hits, span.clone()) {
            for owner in ctx.syntax.inline_owners_overlapping_hidden(hit.clone()) {
                push_unique(&mut revealed, owner);
            }
        }
        collect_find_atoms(ctx, span, &mut revealed);
    }

    if !ctx.focused {
        return revealed;
    }

    collect_replacements(ctx, Some(span), &mut revealed);
    collect_emojis(ctx, Some(span), &mut revealed);
    collect_rubies(ctx, Some(span), &mut revealed);

    revealed
}

/// 解析正文行（或合并段落）当前应展开的所有源文区间。
pub(super) fn resolve_line_reveals(
    ctx: &RevealContext<'_>,
    freeze: Option<&RevealSnapshot>,
    line: usize,
    start: usize,
    line_start: usize,
    span: &Range<usize>,
    empty_placeholder: bool,
) -> Vec<Range<usize>> {
    if let Some(snap) = freeze {
        return frozen_spans_in(snap, span);
    }

    let mut revealed = resolve_common_inline_reveals(ctx, span);
    if !ctx.find_hits.is_empty() && !empty_placeholder {
        collect_find_line_block_reveals(ctx, line, start, line_start, span, &mut revealed);
    }
    if !ctx.find_hits.is_empty() {
        let line_end = ctx.doc.line_end(line);
        if let Some(def) = ctx.syntax.link_def_on_line(line_start, line_end)
            && has_find_hit(ctx.find_hits, &def.range)
        {
            push_unique(&mut revealed, def.range.clone());
        }
        if let Some(def) = ctx.syntax.footnote_def_at(span.start)
            && has_find_hit(ctx.find_hits, &def.range)
        {
            push_unique(&mut revealed, def.range.clone());
        }
    }
    if !ctx.focused {
        return revealed;
    }

    if !empty_placeholder {
        collect_line_block_reveals(ctx, line, start, line_start, span, &mut revealed);
    }

    if ctx.expand_simple_block {
        let line_end = ctx.doc.line_end(line);
        if let Some(def) = ctx.syntax.link_def_on_line(line_start, line_end)
            && def_range_hit(ctx, &def.range)
        {
            push_unique(&mut revealed, def.range.clone());
        }
        if let Some(def) = ctx.syntax.footnote_def_at(span.start)
            && def_range_hit(ctx, &def.range)
        {
            push_unique(&mut revealed, def.range.clone());
        }
    }

    revealed
}

/// 解析表格单元格内当前应展开的行内/替换/Emoji/Ruby 区间（与正文共用同一规则与冻结快照）。
pub(super) fn resolve_cell_reveals(
    ctx: &RevealContext<'_>,
    freeze: Option<&RevealSnapshot>,
    span: &Range<usize>,
) -> Vec<Range<usize>> {
    if let Some(snap) = freeze {
        return frozen_spans_in(snap, span);
    }
    resolve_common_inline_reveals(ctx, span)
}

/// 判断行内公式是否应处于源码展开态。
pub(super) fn is_inline_math_revealed(
    ctx: &RevealContext<'_>,
    freeze: Option<&RevealSnapshot>,
    formula: &MathSpan,
) -> bool {
    debug_assert_eq!(formula.kind, MathKind::Inline);
    if let Some(snap) = freeze {
        return snap.inline_maths.contains(&formula.range.start);
    }
    if has_find_hit(ctx.find_hits, &formula.range) {
        return true;
    }
    if !ctx.focused {
        return false;
    }
    let sel = ctx.selection.range();
    if ctx.math_edit == Some((MathKind::Inline, formula.range.start)) {
        // 仅当选区仍完全位于该公式内时维持编辑态；拖出公式到正文后松手自动收起。
        return is_explicit_edit_retained(&formula.range, &sel);
    }
    if ctx.composing || sel.is_empty() {
        return ctx.reveal_head > formula.range.start && ctx.reveal_head < formula.range.end;
    }
    is_atomic_revealed_for_selection(&formula.range, &sel)
}

/// 判断行内或块级图片是否应展开为源码编辑态。
pub(super) fn is_picture_revealed(
    ctx: &RevealContext<'_>,
    freeze: Option<&RevealSnapshot>,
    pic: &Picture,
) -> bool {
    let hit = has_find_hit(ctx.find_hits, &pic.range);
    if !hit && ctx.dismissed_picture == Some(pic.range.start) {
        return false;
    }
    if let Some(snap) = freeze {
        return snap.pictures.contains(&pic.range.start);
    }
    if hit {
        return true;
    }
    let sel = ctx.selection.range();
    if ctx.selected_picture.is_some_and(|edit| edit.retains(pic, &sel)) {
        return true;
    }
    if !ctx.focused {
        return false;
    }
    if ctx.composing || sel.is_empty() {
        if pic.block {
            // 按整张图覆盖的物理行判断，跨行 title 和跨分片图片共用一个展开态。
            let line = ctx.doc.line_at(ctx.reveal_head.min(ctx.doc.len()));
            pic.range.start < ctx.doc.line_end(line) && ctx.doc.line_start(line) < pic.range.end
        } else {
            pic.range.start <= ctx.reveal_head && ctx.reveal_head <= pic.range.end
        }
    } else {
        is_atomic_revealed_for_selection(&pic.range, &sel)
    }
}

/// 拖选及键盘扩选只需与已展开图片的源码相交。
fn picture_selection_retains(range: &Range<usize>, sel: &Range<usize>) -> bool {
    !sel.is_empty() && range.start < sel.end && sel.start < range.end
}

/// 只从选区变化前已展开的候选中保留图片，完整覆盖折叠图片不会创建编辑态。
pub(super) fn retain_revealed_picture(
    syntax: &Markdown,
    candidates: impl IntoIterator<Item = usize>,
    selection: Selection,
    dismissed: Option<usize>,
) -> Option<usize> {
    let sel = selection.range();
    candidates.into_iter().find(|&start| {
        dismissed != Some(start)
            && picture_by_start(syntax, start)
                .is_some_and(|picture| picture_selection_retains(&picture.range, &sel))
    })
}

pub(super) fn picture_by_start(syntax: &Markdown, start: usize) -> Option<&Picture> {
    let index = syntax
        .pictures
        .binary_search_by_key(&start, |p| p.range.start)
        .ok()?;
    syntax.pictures.get(index)
}

/// 冻结期间动画目标跟随按下时的图片，选区端点移出图片所在行也不会开始收起。
pub(super) fn active_picture_start(
    ctx: &RevealContext<'_>,
    freeze: Option<&RevealSnapshot>,
) -> Option<usize> {
    if let Some(snap) = freeze {
        return snap
            .pictures
            .iter()
            .copied()
            .find(|start| ctx.dismissed_picture != Some(*start));
    }
    revealed_pictures(ctx, None).first().map(|pic| pic.range.start)
}

/// 普通投影和按下快照共用图片查找，包含选区两端都已移出范围的显式展开图片与查找命中的图片。
fn revealed_pictures<'a>(
    ctx: &RevealContext<'a>,
    visible_span: Option<&Range<usize>>,
) -> Vec<&'a Picture> {
    let selection = ctx.selection.range();
    let probes = if ctx.composing || selection.is_empty() {
        let line = ctx.doc.line_at(ctx.reveal_head.min(ctx.doc.len()));
        [Some(ctx.doc.line_start(line)..=ctx.doc.line_end(line)), None]
    } else {
        [Some(selection.start..=selection.start), Some(selection.end..=selection.end)]
    };
    let mut pictures = Vec::new();
    if let Some(picture) = ctx
        .selected_picture
        .and_then(|edit| picture_by_start(ctx.syntax, edit.start()))
        && is_picture_revealed(ctx, None, picture)
    {
        pictures.push(picture);
    }
    for probe in probes.into_iter().flatten() {
        let index = ctx.syntax.pictures.partition_point(|p| p.range.end < *probe.start());
        for picture in ctx.syntax.pictures[index..]
            .iter()
            .take_while(|p| p.range.start <= *probe.end())
        {
            if is_picture_revealed(ctx, None, picture)
                && !pictures.iter().any(|other| other.range.start == picture.range.start)
            {
                pictures.push(picture);
            }
        }
    }
    if !ctx.find_hits.is_empty() {
        let scan_span = visible_span;
        if let Some(span) = scan_span {
            for picture in ctx.syntax.pictures_in(span.clone()) {
                if has_find_hit(ctx.find_hits, &picture.range)
                    && !pictures.iter().any(|other| other.range.start == picture.range.start)
                {
                    pictures.push(picture);
                }
            }
        } else {
            for hit in ctx.find_hits {
                for picture in ctx.syntax.pictures_in(hit.clone()) {
                    if !pictures.iter().any(|other| other.range.start == picture.range.start) {
                        pictures.push(picture);
                    }
                }
            }
        }
    }
    pictures
}

fn collect_picture_spans(
    syntax: &Markdown,
    picture: &Picture,
    visible: Option<&Range<usize>>,
    revealed: &mut Vec<Range<usize>>,
) {
    let mut push = |range: &Range<usize>| {
        if visible.is_none_or(|span| range.start < span.end && span.start < range.end) {
            push_unique(revealed, range.clone());
        }
    };
    push(&picture.range);
    if !picture.block {
        for link in syntax.links_enclosing(&picture.range) {
            push(&link.range);
        }
    }
}

/// 清理已越界的行内公式、Emoji 与图片显式编辑态（与本模块的展开判定共享同一真相源）。
pub(super) fn prune_stale_inline_edits(
    syntax: Option<&Markdown>,
    sel: &Range<usize>,
    math_edit: &mut Option<(MathKind, usize)>,
    emoji_edit: &mut Option<usize>,
    selected_picture: &mut Option<PictureEdit>,
) {
    if let Some((MathKind::Inline, start)) = *math_edit {
        let keep = syntax
            .and_then(|s| {
                s.math
                    .binary_search_by_key(&start, |f| f.range.start)
                    .ok()
                    .map(|idx| &s.math[idx])
            })
            .is_some_and(|formula| {
                formula.kind == MathKind::Inline && is_explicit_edit_retained(&formula.range, sel)
            });
        if !keep {
            *math_edit = None;
        }
    }
    if let Some(start) = *emoji_edit {
        let keep = syntax
            .and_then(|s| s.emojis.iter().find(|e| e.range.start == start))
            .is_some_and(|e| {
                if sel.is_empty() {
                    e.range.start < sel.start && sel.start < e.range.end
                } else {
                    is_atomic_revealed_for_selection(&e.range, sel)
                }
            });
        if !keep {
            *emoji_edit = None;
        }
    }
    if let Some(edit) = *selected_picture {
        let keep = syntax
            .and_then(|s| picture_by_start(s, edit.start()))
            .is_some_and(|p| edit.retains(p, sel));
        if !keep {
            *selected_picture = None;
        }
    }
}

/// 判断 `[TOC]` 块当前是否应保持原文源码编辑态（而非渲染目录卡片）。
pub(super) fn is_toc_editing(
    ctx: &RevealContext<'_>,
    freeze: Option<&RevealSnapshot>,
    first_line: usize,
) -> bool {
    if let Some(snap) = freeze {
        return snap.toc_lines.contains(&first_line);
    }
    let line_start = ctx.doc.line_start(first_line);
    let line_end = ctx.doc.line_end(first_line);
    let is_toc_line = ctx
        .doc
        .slice(line_start..line_end)
        .trim()
        .eq_ignore_ascii_case("[toc]");
    if !is_toc_line {
        return false;
    }
    if has_find_hit(ctx.find_hits, &(line_start..line_end)) {
        return true;
    }
    ctx.focused
        && ctx.selection.range().is_empty()
        && ctx.doc.line_at(ctx.reveal_head.min(ctx.doc.len())) == first_line
}

/// 判断 `LinkDef` / `FootnoteDef` 顶层块是否处于高亮聚焦态（供 `block_view` 控制透明度）。
pub(super) fn is_def_block_focused(
    ctx: &RevealContext<'_>,
    freeze: Option<&RevealSnapshot>,
    block_range: &Range<usize>,
) -> bool {
    if let Some(snap) = freeze {
        return snap.focused_defs.contains(&block_range.start);
    }
    has_find_hit(ctx.find_hits, block_range) || (ctx.focused && def_range_hit(ctx, block_range))
}

/// `ignore_line_break` 开启时，返回当前段内应免于折叠连续空白的光标位置。
pub(super) fn active_caret_for_ws(
    ctx: &RevealContext<'_>,
    freeze: Option<&RevealSnapshot>,
    span: &Range<usize>,
) -> Option<usize> {
    if !ctx.ignore_line_break {
        return None;
    }
    if let Some(snap) = freeze {
        return snap
            .active_caret
            .filter(|pos| span.start <= *pos && *pos <= span.end);
    }
    (ctx.focused
        && ctx.selection.range().is_empty()
        && span.start <= ctx.reveal_head
        && ctx.reveal_head <= span.end)
        .then_some(ctx.reveal_head)
}

/// 实时模式下 `Shift+←/→` 扩选的视觉步进：
///
/// - 若当前 `head` 已位于隐藏定界符内部（如已展开链接的 URL）或原子元素内部（如已展开的 `:smile:`），
///   返回 `None` 退回逐字素精细步进；
/// - 否则按折叠富文本视角跳过隐藏定界符，并将折叠的 Emoji / 实体 / Ruby / 行内公式 / 行内图片作为
///   单个原子一步跨过；当另一端 `anchor` 已涵盖该行内元素另一侧时自动配平闭/开定界符，避免产生不完整语法或空按停滞。
pub(super) fn step_visual_selection(
    doc: &Document,
    syntax: &Markdown,
    anchor: usize,
    head: usize,
    forward: bool,
    line_min: usize,
    line_end: usize,
) -> Option<VisualStep> {
    if line_min > line_end {
        return None;
    }
    // 源码语义块（代码块、HTML 块、Front Matter）保持逐字素步进。
    if syntax.code_block_at(head).is_some()
        || syntax.html_block_at(head).is_some()
        || syntax.front_matter.as_ref().is_some_and(|r| r.contains(&head))
    {
        return None;
    }

    let line_span = line_min..line_end;
    let mut hidden_marks: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    for mark in syntax.markers_in(line_span.clone()) {
        if !syntax.is_hidden_inline_mark(mark) {
            continue;
        }
        hidden_marks.push((mark.token.clone(), mark.owner.clone()));
    }

    let mut atoms: Vec<Range<usize>> = Vec::new();
    let e_idx = syntax.emojis.partition_point(|e| e.range.end <= line_min);
    for emoji in &syntax.emojis[e_idx..] {
        if emoji.range.start >= line_end {
            break;
        }
        atoms.push(emoji.range.clone());
    }
    let r_idx = syntax
        .replacements
        .partition_point(|r| r.range.end <= line_min);
    for rep in &syntax.replacements[r_idx..] {
        if rep.range.start >= line_end {
            break;
        }
        atoms.push(rep.range.clone());
    }
    let rb_idx = syntax.rubies.partition_point(|r| r.range.end <= line_min);
    for ruby in &syntax.rubies[rb_idx..] {
        if ruby.range.start >= line_end {
            break;
        }
        atoms.push(ruby.range.clone());
    }
    let m_idx = syntax.math.partition_point(|m| m.range.end <= line_min);
    for formula in &syntax.math[m_idx..] {
        if formula.range.start >= line_end {
            break;
        }
        if formula.kind == MathKind::Inline {
            atoms.push(formula.range.clone());
        }
    }
    let p_idx = syntax.pictures.partition_point(|p| p.range.end <= line_min);
    for pic in &syntax.pictures[p_idx..] {
        if pic.range.start >= line_end {
            break;
        }
        if !pic.block {
            atoms.push(pic.range.clone());
        }
    }

    if hidden_marks.is_empty() && atoms.is_empty() {
        return None;
    }

    // 已经处于隐藏定界符或折叠原子严格内部（例如在已展开的链接 URL 或 `:smile:` 短码中扩选），
    // 或现有非空选区已触发该元素的源码保留时，退回逐字素步进。
    let strictly_inside_hidden = hidden_marks
        .iter()
        .any(|(tok, _)| tok.start < head && head < tok.end)
        || atoms.iter().any(|r| r.start < head && head < r.end);
    if strictly_inside_hidden {
        return None;
    }
    if anchor != head {
        let cur_sel = anchor.min(head)..anchor.max(head);
        let revealed_now = syntax.inline_owners_for_selection(cur_sel.clone());
        if hidden_marks.iter().any(|(tok, owner)| {
            revealed_now.contains(owner) && tok.start <= head && head <= tok.end
        }) {
            return None;
        }
        if atoms
            .iter()
            .any(|r| is_atomic_revealed_for_selection(r, &cur_sel) && r.start <= head && head <= r.end)
        {
            return None;
        }
    }

    if forward {
        let mut pos = head;
        // 1. 跳过当前位置起始的隐藏定界符（如进入 `**` 或跨出 `**`）。
        while pos < line_end {
            if let Some((tok, _)) = hidden_marks
                .iter()
                .find(|(tok, _)| tok.start <= pos && pos < tok.end)
            {
                pos = tok.end.min(line_end);
            } else {
                break;
            }
        }
        if pos >= line_end {
            return Some(VisualStep::NextLine);
        }
        // 2. 步进一个视觉原子或一个可见字素。
        if let Some(atom) = atoms
            .iter()
            .find(|r| r.start <= pos && pos < r.end)
        {
            pos = atom.end.min(line_end);
        } else {
            pos = doc.grapheme(pos, true).min(line_end);
        }
        // 3. 配平紧邻其后的闭合定界符（扩选已含开定界符）或跳过收缩后悬空的开定界符。
        while pos < line_end {
            if let Some((tok, _)) = hidden_marks.iter().find(|(tok, owner)| {
                tok.start == pos
                    && ((tok.start > owner.start && anchor <= owner.start)
                        || (tok.end < owner.end && anchor >= tok.end))
            }) {
                pos = tok.end.min(line_end);
            } else {
                break;
            }
        }
        Some(VisualStep::Offset(pos))
    } else {
        let mut pos = head;
        // 1. 跳过紧贴左侧的隐藏定界符。
        while pos > line_min {
            if let Some((tok, _)) = hidden_marks
                .iter()
                .find(|(tok, _)| tok.start < pos && pos <= tok.end)
            {
                pos = tok.start.max(line_min);
            } else {
                break;
            }
        }
        if pos <= line_min {
            return Some(VisualStep::PrevLine);
        }
        // 2. 反向步进一个视觉原子或一个可见字素。
        if let Some(atom) = atoms
            .iter()
            .find(|r| r.start < pos && pos <= r.end)
        {
            pos = atom.start.max(line_min);
        } else {
            pos = doc.grapheme(pos, false).max(line_min);
        }
        // 3. 配平紧邻其前的开定界符（扩选已含闭定界符）或跳过收缩后悬空的开定界符。
        while pos > line_min {
            if let Some((tok, _)) = hidden_marks.iter().find(|(tok, owner)| {
                tok.end == pos
                    && ((tok.end < owner.end && anchor >= owner.end)
                        || (tok.end < owner.end && anchor <= tok.start))
            }) {
                pos = tok.start.max(line_min);
            } else {
                break;
            }
        }
        Some(VisualStep::Offset(pos))
    }
}

/// 判断显式打开的行内公式编辑会话在当前选区下是否仍应保留。
#[inline]
fn is_explicit_edit_retained(range: &Range<usize>, sel: &Range<usize>) -> bool {
    sel.start >= range.start && sel.end <= range.end
}

/// 原子折叠元素（Emoji、实体/转义、Ruby、行内公式、图片）在非空选区下的零不可见选区保护：
/// 仅当选区至少一端严格落在元素内部时保持展开，普通覆盖/跨元素拖选一律保持折叠。
fn is_atomic_revealed_for_selection(range: &Range<usize>, sel: &Range<usize>) -> bool {
    (range.start < sel.start && sel.start < range.end)
        || (range.start < sel.end && sel.end < range.end)
}

/// 隐藏行首简单块级前缀（如 `# `、`[!NOTE]`）在非空选区下的零不可见选区保护。
fn is_prefix_revealed_for_selection(prefix: &Range<usize>, sel: &Range<usize>) -> bool {
    (prefix.start < sel.start && sel.start < prefix.end)
        || (prefix.start < sel.end && sel.end < prefix.end)
        || (prefix.start <= sel.start && sel.end <= prefix.end)
}

/// `LinkDef` / `FootnoteDef` 命中判定：空选区看光标落入，非空选区仅在选区完全位于该单条定义内时命中
///（支持 `Tab`/`Shift+Tab` 字段跳转及定义内编辑，跨块拖选与 `Ctrl+A` 保持收起不闪烁）。
fn def_range_hit(ctx: &RevealContext<'_>, def_range: &Range<usize>) -> bool {
    let sel = ctx.selection.range();
    if ctx.composing || sel.is_empty() {
        def_range.start <= ctx.reveal_head && ctx.reveal_head <= def_range.end
    } else {
        def_range.start <= sel.start && sel.end <= def_range.end
    }
}

fn collect_line_block_reveals(
    ctx: &RevealContext<'_>,
    line: usize,
    start: usize,
    line_start: usize,
    span: &Range<usize>,
    out: &mut Vec<Range<usize>>,
) {
    let sel = ctx.selection.range();
    let line_end = ctx.doc.line_end(line);
    let caret_on_line = ctx.doc.line_at(ctx.reveal_head.min(ctx.doc.len())) == line;
    let sel_within_line = !sel.is_empty() && line_start <= sel.start && sel.end <= line_end;

    // 水平分割线 `---`/`***`/`___`：光标停留该行或选区完全位于该单行内时保持源码可见；
    // 跨段拖过横线时保持横线渲染不闪烁。
    if (sel.is_empty() && caret_on_line) || sel_within_line {
        for style in ctx.syntax.styles_in(span.clone()) {
            if style.style == Style::Rule {
                push_unique(out, style.range.clone());
            }
        }
    }

    // 标题 `# ` 前缀（受 `expand_simple_block` 控制）。
    if ctx.expand_simple_block && start == line_start {
        let raw = ctx.doc.slice(span.clone());
        if let Some(prefix) = ctx.syntax.heading_prefix_range(start, &raw) {
            let show = if sel.is_empty() {
                caret_on_line
            } else {
                is_prefix_revealed_for_selection(&prefix, &sel)
            };
            if show {
                push_unique(out, prefix);
            }
        }
    }

    // Alert `[!KIND]` 标签。
    if let Some(alert) = ctx.syntax.alert_on_line(line_start, line_end) {
        let show = if sel.is_empty() {
            caret_on_line
        } else {
            is_prefix_revealed_for_selection(&alert.tag, &sel)
        };
        if show {
            push_unique(out, alert.tag.clone());
        }
    }

    // `[TOC]` 源码编辑期保留原文可见，非空选区拖过时不展开。
    if sel.is_empty()
        && caret_on_line
        && ctx
            .doc
            .slice(line_start..line_end)
            .trim()
            .eq_ignore_ascii_case("[toc]")
    {
        for mark in ctx.syntax.markers_in(line_start..line_end) {
            if mark.block {
                push_unique(out, mark.owner.clone());
            }
        }
    }
}

fn collect_replacements(
    ctx: &RevealContext<'_>,
    span: Option<&Range<usize>>,
    out: &mut Vec<Range<usize>>,
) {
    let sel = ctx.selection.range();
    if ctx.composing || sel.is_empty() {
        for item in ctx.syntax.replacements_at(ctx.reveal_head, true) {
            if span.is_none_or(|s| item.range.start < s.end && item.range.end > s.start) {
                push_unique(out, item.range.clone());
            }
        }
        return;
    }
    let (lo, hi) = match span {
        Some(s) => (s.start.max(sel.start), s.end.min(sel.end)),
        None => (sel.start, sel.end),
    };
    if lo >= hi {
        return;
    }
    let idx = ctx
        .syntax
        .replacements
        .partition_point(|item| item.range.end <= lo);
    for item in &ctx.syntax.replacements[idx..] {
        if item.range.start >= hi {
            break;
        }
        if is_atomic_revealed_for_selection(&item.range, &sel) {
            push_unique(out, item.range.clone());
        }
    }
}

fn collect_emojis(
    ctx: &RevealContext<'_>,
    span: Option<&Range<usize>>,
    out: &mut Vec<Range<usize>>,
) {
    let sel = ctx.selection.range();
    if ctx.composing || sel.is_empty() {
        if let Some(emoji) = ctx.syntax.emoji_at(ctx.reveal_head)
            && span.is_none_or(|s| emoji.range.start < s.end && emoji.range.end > s.start)
        {
            push_unique(out, emoji.range.clone());
        }
        return;
    }
    let (lo, hi) = match span {
        Some(s) => (s.start.max(sel.start), s.end.min(sel.end)),
        None => (sel.start, sel.end),
    };
    if lo >= hi {
        return;
    }
    let idx = ctx
        .syntax
        .emojis
        .partition_point(|emoji| emoji.range.end <= lo);
    for emoji in &ctx.syntax.emojis[idx..] {
        if emoji.range.start >= hi {
            break;
        }
        if is_atomic_revealed_for_selection(&emoji.range, &sel) {
            push_unique(out, emoji.range.clone());
        }
    }
}

fn collect_rubies(
    ctx: &RevealContext<'_>,
    span: Option<&Range<usize>>,
    out: &mut Vec<Range<usize>>,
) {
    let sel = ctx.selection.range();
    let (lo, hi) = match span {
        Some(s) => (s.start, s.end),
        None => (
            sel.start.min(ctx.reveal_head),
            sel.end.max(ctx.reveal_head).saturating_add(1),
        ),
    };
    let idx = ctx.syntax.rubies.partition_point(|r| r.range.end < lo);
    for ruby in &ctx.syntax.rubies[idx..] {
        if ruby.range.start >= hi {
            break;
        }
        let hit = if ctx.composing || sel.is_empty() {
            ruby.range.start <= ctx.reveal_head && ctx.reveal_head <= ruby.range.end
        } else {
            is_atomic_revealed_for_selection(&ruby.range, &sel)
        };
        if hit {
            push_unique(out, ruby.range.clone());
        }
    }
}

fn has_find_hit(hits: &[Range<usize>], range: &Range<usize>) -> bool {
    !hits.is_empty()
        && !range.is_empty()
        && pumice_core::hits_in_row(hits, range.clone())
            .next()
            .is_some()
}

/// 收集与查找命中相交的原子行内元素（替换/实体/`<br>`、Emoji 短码、`<ruby>` 注音），不依赖 `focused`。
fn collect_find_atoms(ctx: &RevealContext<'_>, span: &Range<usize>, out: &mut Vec<Range<usize>>) {
    if span.is_empty() {
        return;
    }
    let r_idx = ctx
        .syntax
        .replacements
        .partition_point(|item| item.range.end <= span.start);
    for item in &ctx.syntax.replacements[r_idx..] {
        if item.range.start >= span.end {
            break;
        }
        if has_find_hit(ctx.find_hits, &item.range) {
            push_unique(out, item.range.clone());
        }
    }

    let e_idx = ctx
        .syntax
        .emojis
        .partition_point(|emoji| emoji.range.end <= span.start);
    for emoji in &ctx.syntax.emojis[e_idx..] {
        if emoji.range.start >= span.end {
            break;
        }
        if has_find_hit(ctx.find_hits, &emoji.range) {
            push_unique(out, emoji.range.clone());
        }
    }

    let rb_idx = ctx
        .syntax
        .rubies
        .partition_point(|ruby| ruby.range.end <= span.start);
    for ruby in &ctx.syntax.rubies[rb_idx..] {
        if ruby.range.start >= span.end {
            break;
        }
        if has_find_hit(ctx.find_hits, &ruby.range) {
            push_unique(out, ruby.range.clone());
        }
    }
}

/// 查找命中触发的简单块级隐藏语法展开（绕过 `focused` 与 `expand_simple_block` 开关）。
fn collect_find_line_block_reveals(
    ctx: &RevealContext<'_>,
    line: usize,
    start: usize,
    line_start: usize,
    span: &Range<usize>,
    out: &mut Vec<Range<usize>>,
) {
    let line_end = ctx.doc.line_end(line);
    for style in ctx.syntax.styles_in(span.clone()) {
        if style.style == Style::Rule && has_find_hit(ctx.find_hits, &style.range) {
            push_unique(out, style.range.clone());
        }
    }
    if start == line_start {
        let raw = ctx.doc.slice(span.clone());
        if let Some(prefix) = ctx.syntax.heading_prefix_range(start, &raw)
            && has_find_hit(ctx.find_hits, &prefix)
        {
            push_unique(out, prefix);
        }
    }
    if let Some(alert) = ctx.syntax.alert_on_line(line_start, line_end)
        && has_find_hit(ctx.find_hits, &alert.tag)
    {
        push_unique(out, alert.tag.clone());
    }
    let line_range = line_start..line_end;
    if has_find_hit(ctx.find_hits, &line_range)
        && ctx
            .doc
            .slice(line_range.clone())
            .trim()
            .eq_ignore_ascii_case("[toc]")
    {
        for mark in ctx.syntax.markers_in(line_range) {
            if mark.block {
                push_unique(out, mark.owner.clone());
            }
        }
    }
}

fn push_unique(out: &mut Vec<Range<usize>>, range: Range<usize>) {
    if !out.contains(&range) {
        out.push(range);
    }
}

#[cfg(test)]
mod tests {
    use gpui::{point, px};
    use pumice_core::{Document, Markdown, MarkdownOptions, MathKind, Selection};

    use super::{
        PictureEdit, RevealContext, TextDrag, VisualStep, active_caret_for_ws, active_freeze,
        active_picture_start, capture_press_snapshot, is_def_block_focused, is_inline_math_revealed,
        is_picture_revealed, is_toc_editing, prune_stale_inline_edits, resolve_cell_reveals,
        resolve_line_reveals, retain_revealed_picture, step_visual_selection,
    };

    fn make_ctx<'a>(doc: &'a Document, syntax: &'a Markdown, selection: Selection) -> RevealContext<'a> {
        RevealContext {
            doc,
            syntax,
            selection,
            reveal_head: selection.head,
            composing: false,
            focused: true,
            expand_simple_block: true,
            expanded_inline: None,
            math_edit: None,
            selected_picture: None,
            dismissed_picture: None,
            ignore_line_break: false,
            find_hits: &[],
        }
    }

    #[test]
    fn non_empty_selection_collapses_inline_and_atoms_by_default() {
        let text = "前 **粗体** *斜体* [链接](https://example.com) :smile: &copy; <ruby>汉<rt>hàn</rt></ruby> 后";
        let doc = Document::new(text);
        let md = Markdown::parse_with(text, MarkdownOptions::all());
        let span = 0..text.len();

        // 1. 整段拖选与跨元素拖选一律保持折叠。
        for sel in [
            Selection { anchor: 0, head: text.len() },
            Selection {
                anchor: text.find("粗").unwrap(),
                head: text.find("斜").unwrap() + "斜".len(),
            },
            Selection {
                anchor: text.find("链").unwrap(),
                head: text.find(" :smile:").unwrap(),
            },
            Selection {
                anchor: text.find(":smile:").unwrap(),
                head: text.find(":smile:").unwrap() + ":smile:".len(),
            },
            Selection {
                anchor: text.find("&copy;").unwrap(),
                head: text.find("&copy;").unwrap() + "&copy;".len(),
            },
            Selection {
                anchor: text.find("<ruby>").unwrap(),
                head: text.find("</ruby>").unwrap() + "</ruby>".len(),
            },
        ] {
            let ctx = make_ctx(&doc, &md, sel);
            let revealed = resolve_line_reveals(&ctx, None, 0, 0, 0, &span, false);
            assert!(
                revealed.is_empty(),
                "selection {sel:?} should stay collapsed, got {revealed:?}"
            );
        }

        // 2. 折叠光标按 Typora 规则正常展开。
        let bold_start = text.find("**粗体**").unwrap();
        let bold_end = bold_start + "**粗体**".len();
        let ctx_caret = make_ctx(&doc, &md, Selection::caret(bold_end));
        assert_eq!(
            resolve_line_reveals(&ctx_caret, None, 0, 0, 0, &span, false),
            vec![bold_start..bold_end]
        );
    }

    #[test]
    fn zero_invisible_selection_protects_explicit_syntax_edits() {
        let text = "看 [Pumice](https://example.com) :smile: &copy; <ruby>汉<rt>hàn</rt></ruby> 完";
        let doc = Document::new(text);
        let md = Markdown::parse_with(text, MarkdownOptions::all());
        let span = 0..text.len();

        // 选中链接 URL 子串 -> 保持链接展开。
        let url_start = text.find("https://").unwrap();
        let url_end = url_start + "https://example.com".len();
        let link_start = text.find("[Pumice]").unwrap();
        let link_end = url_end + 1;
        let ctx = make_ctx(&doc, &md, Selection { anchor: url_start, head: url_end });
        assert_eq!(
            resolve_line_reveals(&ctx, None, 0, 0, 0, &span, false),
            vec![link_start..link_end]
        );

        // 选中 `:smile:` 短码内部 `smile` -> 保持 Emoji 展开。
        let emoji_start = text.find(":smile:").unwrap();
        let emoji_end = emoji_start + ":smile:".len();
        let ctx = make_ctx(
            &doc,
            &md,
            Selection {
                anchor: emoji_start + 1,
                head: emoji_end - 1,
            },
        );
        assert_eq!(
            resolve_line_reveals(&ctx, None, 0, 0, 0, &span, false),
            vec![emoji_start..emoji_end]
        );

        // 选中 `&copy;` 内部 `copy` -> 保持实体展开。
        let rep_start = text.find("&copy;").unwrap();
        let rep_end = rep_start + "&copy;".len();
        let ctx = make_ctx(
            &doc,
            &md,
            Selection {
                anchor: rep_start + 1,
                head: rep_end - 1,
            },
        );
        assert_eq!(
            resolve_line_reveals(&ctx, None, 0, 0, 0, &span, false),
            vec![rep_start..rep_end]
        );

        // 选中 `<ruby>` 内部注音 `hàn` -> 保持 Ruby 展开。
        let ruby_start = text.find("<ruby>").unwrap();
        let ruby_end = text.find("</ruby>").unwrap() + "</ruby>".len();
        let rt_start = text.find("hàn").unwrap();
        let ctx = make_ctx(
            &doc,
            &md,
            Selection {
                anchor: rt_start,
                head: rt_start + "hàn".len(),
            },
        );
        assert_eq!(
            resolve_line_reveals(&ctx, None, 0, 0, 0, &span, false),
            vec![ruby_start..ruby_end]
        );
    }

    #[test]
    fn press_snapshot_freezes_all_categories_without_bypass() {
        let text = "# **标题** :smile: <ruby>汉<rt>hàn</rt></ruby>\n\n---\n\n[TOC]\n\n[id]: https://example.com\n\n前 $E=mc^2$ 后";
        let doc = Document::new(text);
        let md = Markdown::parse_with(text, MarkdownOptions::all());
        let drag = TextDrag::Selecting;

        // 1. 按下前光标在空正文（无展开），拖动扫过所有特殊元素均完全冻结为空。
        let body_pos = text.find("前 ").unwrap();
        let pre_ctx = make_ctx(&doc, &md, Selection::caret(body_pos));
        let empty_snap = capture_press_snapshot(&pre_ctx);
        assert!(empty_snap.spans.is_empty());
        assert!(empty_snap.inline_maths.is_empty());
        assert!(empty_snap.toc_lines.is_empty());
        assert!(empty_snap.focused_defs.is_empty());

        let frozen = active_freeze(&drag, Some(&empty_snap), false);
        assert!(frozen.is_some());

        // 拖动选区覆盖整篇文档时，Ruby、Emoji、Rule、TOC、LinkDef、行内公式均不得绕过冻结。
        let dragging_ctx = make_ctx(&doc, &md, Selection { anchor: 0, head: text.len() });
        let line0_span = 0..doc.line_end(0);
        assert!(resolve_line_reveals(&dragging_ctx, frozen, 0, 0, 0, &line0_span, false).is_empty());
        let rule_line = doc.line_at(text.find("---").unwrap());
        let rule_span = doc.line_start(rule_line)..doc.line_end(rule_line);
        assert!(
            resolve_line_reveals(&dragging_ctx, frozen, rule_line, rule_span.start, rule_span.start, &rule_span, false)
                .is_empty()
        );
        let toc_line = doc.line_at(text.find("[TOC]").unwrap());
        assert!(!is_toc_editing(&dragging_ctx, frozen, toc_line));
        let def = &md.link_defs[0];
        assert!(!is_def_block_focused(&dragging_ctx, frozen, &def.range));
        let formula = md.math.iter().find(|f| f.kind == MathKind::Inline).unwrap();
        assert!(!is_inline_math_revealed(&dragging_ctx, frozen, formula));

        // 2. 按下前光标已在 `[TOC]` / 行内公式 / 标题前缀上时，按下与拖动期间均保持冻结展开。
        let toc_pos = text.find("[TOC]").unwrap() + 2;
        let toc_snap = capture_press_snapshot(&make_ctx(&doc, &md, Selection::caret(toc_pos)));
        assert!(toc_snap.toc_lines.contains(&toc_line));
        let toc_freeze = active_freeze(&TextDrag::Pressed(point(px(0.), px(0.))), Some(&toc_snap), false);
        assert!(is_toc_editing(&dragging_ctx, toc_freeze, toc_line));

        let math_pos = formula.content.start + 1;
        let math_snap = capture_press_snapshot(&make_ctx(&doc, &md, Selection::caret(math_pos)));
        assert!(math_snap.inline_maths.contains(&formula.range.start));
        let math_freeze = active_freeze(&drag, Some(&math_snap), false);
        assert!(is_inline_math_revealed(&dragging_ctx, math_freeze, formula));

        // 3. 按下前在 `:smile:` 外侧按下（Pressed 状态且选区为空）也不会提前展开 Emoji。
        let emoji_inner = text.find(":smile:").unwrap() + 2;
        let press_on_emoji = make_ctx(&doc, &md, Selection::caret(emoji_inner));
        let pressed_freeze = active_freeze(
            &TextDrag::Pressed(point(px(10.), px(10.))),
            Some(&empty_snap),
            false,
        );
        assert!(
            resolve_line_reveals(&press_on_emoji, pressed_freeze, 0, 0, 0, &line0_span, false)
                .is_empty()
        );
    }

    #[test]
    fn rule_and_defs_stay_revealed_within_block_but_collapse_across_blocks() {
        let text = "前文\n\n---\n\n[id]: https://example.com\n\n后文";
        let doc = Document::new(text);
        let md = Markdown::parse_with(text, MarkdownOptions::all());

        let rule_start = text.find("---").unwrap();
        let rule_end = rule_start + 3;
        let rule_line = doc.line_at(rule_start);
        let rule_span = rule_start..rule_end;

        // 单行内选区保留 `---` 原文。
        let in_rule = make_ctx(&doc, &md, Selection { anchor: rule_start, head: rule_end });
        assert_eq!(
            resolve_line_reveals(&in_rule, None, rule_line, rule_start, rule_start, &rule_span, false),
            vec![rule_start..rule_end + 1]
        );
        // 跨段选区覆盖 `---` 时保持横线渲染。
        let cross = make_ctx(&doc, &md, Selection { anchor: 0, head: text.len() });
        assert!(
            resolve_line_reveals(&cross, None, rule_line, rule_start, rule_start, &rule_span, false)
                .is_empty()
        );

        // `LinkDef` 内选区（如 Tab 切换字段）保持展开与高亮；跨段选区收起。
        let def = &md.link_defs[0];
        let def_line = doc.line_at(def.range.start);
        let def_span = doc.line_start(def_line)..doc.line_end(def_line);
        let in_def = make_ctx(&doc, &md, Selection { anchor: def.dest.start, head: def.dest.end });
        assert!(is_def_block_focused(&in_def, None, &def.range));
        assert!(
            resolve_line_reveals(&in_def, None, def_line, def_span.start, def_span.start, &def_span, false)
                .contains(&def.range)
        );
        assert!(!is_def_block_focused(&cross, None, &def.range));
        assert!(
            resolve_line_reveals(&cross, None, def_line, def_span.start, def_span.start, &def_span, false)
                .is_empty()
        );
    }

    #[test]
    fn inline_math_and_picture_freeze_and_exit_cleanly_on_cross_selection() {
        let text = "前 $x+1$ 中 ![图](a.png) 后";
        let doc = Document::new(text);
        let md = Markdown::parse_with(text, MarkdownOptions::all());
        let formula = md.math.iter().find(|f| f.kind == MathKind::Inline).unwrap();
        let pic = &md.pictures[0];

        // 显式打开公式并在公式内选中内容 -> 保持展开；拖出公式到正文后自动收起。
        let mut ctx_in = make_ctx(
            &doc,
            &md,
            Selection {
                anchor: formula.content.start,
                head: formula.content.end,
            },
        );
        ctx_in.math_edit = Some((MathKind::Inline, formula.range.start));
        assert!(is_inline_math_revealed(&ctx_in, None, formula));

        let mut ctx_out = make_ctx(&doc, &md, Selection { anchor: 0, head: text.len() });
        ctx_out.math_edit = Some((MathKind::Inline, formula.range.start));
        assert!(!is_inline_math_revealed(&ctx_out, None, formula));

        // 选中图片 alt 保持展开；跨段拖过图片保持折叠；冻结快照稳定锁住图片态。
        let mut pic_ctx = make_ctx(
            &doc,
            &md,
            Selection {
                anchor: pic.range.start + 2,
                head: pic.range.start + 5,
            },
        );
        pic_ctx.selected_picture = Some(PictureEdit::Explicit(pic.range.start));
        assert!(is_picture_revealed(&pic_ctx, None, pic));
        let pic_snap = capture_press_snapshot(&pic_ctx);
        assert!(pic_snap.pictures.contains(&pic.range.start));
        assert!(is_picture_revealed(&ctx_out, Some(&pic_snap), pic));
        assert!(!is_picture_revealed(&ctx_out, None, pic));
    }

    #[test]
    fn linked_picture_uses_same_revealed_spans_before_and_during_drag() {
        let text = "前 [![图片](local.png)](https://example.com) 后";
        let doc = Document::new(text);
        let md = Markdown::parse(text);
        let picture = &md.pictures[0];
        let link = &md.links[0];
        let alt = picture.alt_range(&text[picture.range.clone()]).unwrap();
        let mut ctx = make_ctx(&doc, &md, Selection { anchor: alt.start, head: alt.end });
        let span = 0..text.len();
        // 键盘选区、显式选图和保留选图的失焦状态都应冻结相同的图片与链接语法。
        let explicit = Some(PictureEdit::Explicit(picture.range.start));
        for (selected, focused) in [(None, true), (explicit, true), (explicit, false)] {
            ctx.selected_picture = selected;
            ctx.focused = focused;
            let snapshot = capture_press_snapshot(&ctx);
            let initial = resolve_line_reveals(&ctx, None, 0, 0, 0, &span, false);
            assert!(initial.contains(&picture.range));
            assert!(initial.contains(&link.range));
            assert_eq!(initial, resolve_line_reveals(&ctx, Some(&snapshot), 0, 0, 0, &span, false));
            assert!(is_picture_revealed(&ctx, Some(&snapshot), picture));
        }
    }

    #[test]
    fn selection_retains_only_an_already_revealed_picture_after_drag() {
        for (text, block) in [
            ("前 ![图](local.png) 后", false),
            ("前 <img src=\"local.png\" alt=\"图\"> 后", false),
            ("前\n\n![图](local.png)\n\n后", true),
            ("前\n\n<img src=\"local.png\" alt=\"图\">\n\n后", true),
        ] {
            let doc = Document::new(text);
            let syntax = Markdown::parse(text);
            let picture = &syntax.pictures[0];
            let range = &picture.range;
            let line = doc.line_at(range.start);
            let line_start = doc.line_start(line);
            assert_eq!(picture.block, block);
            let opened = make_ctx(&doc, &syntax, Selection::caret(range.start + 1));
            let snapshot = capture_press_snapshot(&opened);
            assert_eq!(snapshot.pictures, [range.start]);

            // 从邻接正文按下，光标先离开图片；动画目标及源码在拖选期间保持不动。
            let outside = make_ctx(&doc, &syntax, Selection::caret(doc.len()));
            assert_eq!(
                active_picture_start(&outside, Some(&snapshot)),
                Some(range.start)
            );
            assert!(is_picture_revealed(&outside, Some(&snapshot), picture));

            for (anchor, head) in [
                (range.start, range.end),
                (range.end, range.start),
                (0, range.end),
                (doc.len(), range.start),
                (0, doc.len()),
                (doc.len(), 0),
            ] {
                let selection = Selection { anchor, head };
                let mut ctx = make_ctx(&doc, &syntax, selection);
                let retained = retain_revealed_picture(
                    &syntax,
                    snapshot.pictures.iter().copied(),
                    selection,
                    None,
                );
                assert_eq!(retained, Some(range.start));
                assert!(!is_picture_revealed(&ctx, None, picture));
                assert_eq!(
                    retain_revealed_picture(&syntax, None, selection, None),
                    None
                );
                ctx.selected_picture = retained.map(PictureEdit::Selection);
                assert_eq!(active_picture_start(&ctx, None), Some(range.start));
                assert!(is_picture_revealed(&ctx, None, picture));
                assert_eq!(capture_press_snapshot(&ctx).pictures, [range.start]);
                assert!(
                    resolve_line_reveals(
                        &ctx, None, line, range.start, line_start, range, false,
                    )
                    .contains(range)
                );
                ctx.dismissed_picture = Some(range.start);
                assert!(!is_picture_revealed(&ctx, Some(&snapshot), picture));
                assert_eq!(
                    retain_revealed_picture(&syntax, retained, selection, ctx.dismissed_picture),
                    None
                );
            }

            // 仅接触源码边界的非空选区没有选中图片内容。
            for (anchor, head) in [(0, range.start), (range.end, doc.len())] {
                let selection = Selection { anchor, head };
                assert_eq!(
                    retain_revealed_picture(&syntax, Some(range.start), selection, None),
                    None
                );
            }
        }
    }

    #[test]
    fn multiline_block_picture_is_revealed_from_either_physical_line() {
        let text = "![图](local.png\n \"title\")\n\n后文";
        let doc = Document::new(text);
        let md = Markdown::parse(text);
        let picture = &md.pictures[0];
        assert!(picture.block);
        for line in 0..2 {
            let ctx = make_ctx(&doc, &md, Selection::caret(doc.line_start(line)));
            assert!(is_picture_revealed(&ctx, None, picture));
            assert_eq!(capture_press_snapshot(&ctx).pictures, [picture.range.start]);
            let span = doc.line_start(1 - line)..doc.line_end(1 - line);
            assert!(resolve_line_reveals(&ctx, None, 1 - line, span.start, span.start, &span, false)
                .contains(&picture.range));
        }
        let outside = make_ctx(&doc, &md, Selection::caret(doc.line_start(3)));
        assert!(!is_picture_revealed(&outside, None, picture));
    }

    #[test]
    fn cell_reveals_and_ws_active_caret_obey_freeze_and_selection_rules() {
        let text = "| **甲** :smile: |\n| --- |\n| 乙 |";
        let doc = Document::new(text);
        let md = Markdown::parse_with(text, MarkdownOptions::all());
        let cell_start = text.find("**甲**").unwrap();
        let cell_end = text.find(" |").unwrap();
        let cell_span = cell_start..cell_end;

        // 空选区光标在粗体内 -> 展开；整格拖选 -> 折叠。
        let caret_ctx = make_ctx(&doc, &md, Selection::caret(cell_start + 3));
        assert_eq!(
            resolve_cell_reveals(&caret_ctx, None, &cell_span),
            vec![cell_start..cell_start + "**甲**".len()]
        );
        let drag_ctx = make_ctx(&doc, &md, Selection { anchor: cell_start, head: cell_end });
        assert!(resolve_cell_reveals(&drag_ctx, None, &cell_span).is_empty());

        // `ignore_line_break` 光标锚点随快照冻结。
        let mut ws_ctx = make_ctx(&doc, &md, Selection::caret(cell_start + 3));
        ws_ctx.ignore_line_break = true;
        let ws_snap = capture_press_snapshot(&ws_ctx);
        assert_eq!(ws_snap.active_caret, Some(cell_start + 3));
        let mut ws_drag = make_ctx(&doc, &md, Selection { anchor: cell_start, head: cell_end });
        ws_drag.ignore_line_break = true;
        assert_eq!(
            active_caret_for_ws(&ws_drag, Some(&ws_snap), &cell_span),
            Some(cell_start + 3)
        );
        assert_eq!(active_caret_for_ws(&ws_drag, None, &cell_span), None);
    }

    #[test]
    fn shift_arrow_visual_stepping_skips_hidden_markers_and_atoms() {
        let text = "前 **ab** :smile: [hi](https://x.io) 后";
        let doc = Document::new(text);
        let md = Markdown::parse_with(text, MarkdownOptions::all());
        let end = text.len();

        // 从 0 连续 Shift+Right：每步前进一个可见字符/原子，且在跨完粗体与链接时自动配平闭合定界符。
        let mut head = 0usize;
        let mut steps = Vec::new();
        while head < end {
            match step_visual_selection(&doc, &md, 0, head, true, 0, end) {
                Some(VisualStep::Offset(next)) => {
                    assert!(next > head, "must advance past {head}");
                    head = next;
                    steps.push(&text[..head]);
                }
                Some(VisualStep::NextLine) => break,
                other => panic!("expected visual step from {head}, got {other:?}"),
            }
        }
        assert_eq!(
            steps,
            vec![
                "前",
                "前 ",
                "前 **a",
                "前 **ab**",
                "前 **ab** ",
                "前 **ab** :smile:",
                "前 **ab** :smile: ",
                "前 **ab** :smile: [h",
                "前 **ab** :smile: [hi](https://x.io)",
                "前 **ab** :smile: [hi](https://x.io) ",
                "前 **ab** :smile: [hi](https://x.io) 后",
            ]
        );

        // 从末尾反向 Shift+Left 收缩回 0：对称且不残留悬空定界符。
        let mut back = Vec::new();
        while head > 0 {
            match step_visual_selection(&doc, &md, 0, head, false, 0, end) {
                Some(VisualStep::Offset(prev)) => {
                    assert!(prev < head, "must retreat from {head}");
                    head = prev;
                    back.push(&text[..head]);
                }
                Some(VisualStep::PrevLine) => break,
                other => panic!("expected backward visual step from {head}, got {other:?}"),
            }
        }
        assert_eq!(
            back,
            vec![
                "前 **ab** :smile: [hi](https://x.io) ",
                "前 **ab** :smile: [hi](https://x.io)",
                "前 **ab** :smile: [h",
                "前 **ab** :smile: ",
                "前 **ab** :smile:",
                "前 **ab** ",
                "前 **ab**",
                "前 **a",
                "前 ",
                "前",
                "",
            ]
        );

        // 光标已在链接 URL 内部时，退回 None 交由逐字素精细步进。
        let url_mid = text.find("x.io").unwrap();
        assert_eq!(
            step_visual_selection(&doc, &md, url_mid, url_mid, true, 0, end),
            None
        );
    }

    #[test]
    fn shift_arrow_crosses_line_boundary_in_multiline_link_marker() {
        let text = "[x](https://example.com\n \"title\")";
        let doc = Document::new(text);
        let md = Markdown::parse_with(text, MarkdownOptions::all());
        let closing_marker_start = text.find(']').unwrap();

        // 跨行标记裁到行界后立即切换行，避免在同一偏移反复匹配。
        assert_eq!(
            step_visual_selection(
                &doc,
                &md,
                closing_marker_start,
                closing_marker_start,
                true,
                0,
                doc.line_end(0),
            ),
            Some(VisualStep::NextLine)
        );
        assert_eq!(
            step_visual_selection(
                &doc,
                &md,
                text.len(),
                text.len(),
                false,
                doc.line_start(1),
                doc.line_end(1),
            ),
            Some(VisualStep::PrevLine)
        );
    }

    #[test]
    fn prune_stale_inline_edits_retains_inside_and_clears_outside() {
        let text = "前 $x+1$ 中 ![图](a.png) 后 :smile: 完";
        let md = Markdown::parse_with(text, MarkdownOptions::all());
        let formula = md.math.iter().find(|f| f.kind == MathKind::Inline).unwrap();
        let emoji = &md.emojis[0];
        let pic = &md.pictures[0];

        // 选区仍在各元素内部时维持编辑态。
        let mut math_edit = Some((MathKind::Inline, formula.range.start));
        let mut emoji_edit = Some(emoji.range.start);
        let mut pic_edit = Some(PictureEdit::Explicit(pic.range.start));
        prune_stale_inline_edits(
            Some(&md),
            &(formula.content.start..formula.content.end),
            &mut math_edit,
            &mut None,
            &mut None,
        );
        assert_eq!(math_edit, Some((MathKind::Inline, formula.range.start)));

        prune_stale_inline_edits(
            Some(&md),
            &(emoji.range.start + 1..emoji.range.end - 1),
            &mut None,
            &mut emoji_edit,
            &mut None,
        );
        assert_eq!(emoji_edit, Some(emoji.range.start));

        prune_stale_inline_edits(
            Some(&md),
            &(pic.range.start..pic.range.end),
            &mut None,
            &mut None,
            &mut pic_edit,
        );
        assert_eq!(pic_edit, Some(PictureEdit::Explicit(pic.range.start)));

        // 跨段选区覆盖整个文档时三者一并清理，避免松手后残留展开。
        prune_stale_inline_edits(
            Some(&md),
            &(0..text.len()),
            &mut math_edit,
            &mut emoji_edit,
            &mut pic_edit,
        );
        assert_eq!(math_edit, None);
        assert_eq!(emoji_edit, None);
        assert_eq!(pic_edit, None);
    }

    #[test]
    fn find_hits_reveal_only_hidden_and_atomic_syntax_while_unfocused() {
        let text = concat!(
            "## 标题\n",
            "前 **粗体** [你好](https://example.com) $x+1$ :smile: &copy; <br> <ruby>汉<rt>hàn</rt></ruby> ![行内图](a.png)\n",
            "![块图](b.png)\n",
            "\n",
            "---\n",
            "> [!NOTE]\n",
            "\n",
            "[TOC]\n",
            "\n",
            "[ref]: https://ref.example\n",
            "[^fn]: 脚注说明\n",
        );
        let doc = Document::new(text);
        let md = Markdown::parse_with(text, MarkdownOptions::all());

        let find = |needle: &str| {
            let start = text.find(needle).unwrap();
            start..start + needle.len()
        };
        let line_span = |line: usize| doc.line_start(line)..doc.line_end(line);
        fn make_find_ctx<'a>(
            doc: &'a Document,
            syntax: &'a Markdown,
            hits: &'a [std::ops::Range<usize>],
        ) -> RevealContext<'a> {
            RevealContext {
                doc,
                syntax,
                selection: Selection::caret(0),
                reveal_head: 0,
                composing: false,
                focused: false,
                expand_simple_block: false,
                expanded_inline: None,
                math_edit: None,
                selected_picture: None,
                dismissed_picture: None,
                ignore_line_break: false,
                find_hits: hits,
            }
        }

        // 1. 纯可见正文命中（标题正文、粗体正文、链接文字）不展开隐藏语法。
        let visible_hits = [find("标题"), find("粗体"), find("你好")];
        let ctx_visible = make_find_ctx(&doc, &md, &visible_hits);
        assert!(resolve_line_reveals(&ctx_visible, None, 0, 0, 0, &line_span(0), false).is_empty());
        let l1 = line_span(1);
        assert!(resolve_line_reveals(&ctx_visible, None, 1, l1.start, l1.start, &l1, false).is_empty());

        // 2. 多处隐藏/原子命中同时展开（失焦 + 关闭 expand_simple_block 仍生效）。
        let mut hidden_hits = vec![
            find("## "),
            find("example"),
            find("x+1"),
            find("smile"),
            find("copy"),
            find("<br>"),
            find("hàn"),
            find("a.png"),
            find("b.png"),
            find("---"),
            find("NOTE"),
            find("TOC"),
            find("ref.example"),
            find("脚注说明"),
        ];
        hidden_hits.sort_by_key(|r| r.start);
        let mut ctx_hidden = make_find_ctx(&doc, &md, &hidden_hits);

        let heading_rev = resolve_line_reveals(&ctx_hidden, None, 0, 0, 0, &line_span(0), false);
        assert!(heading_rev.contains(&find("## ")), "heading prefix should reveal: {heading_rev:?}");

        let inline_rev = resolve_line_reveals(&ctx_hidden, None, 1, l1.start, l1.start, &l1, false);
        assert!(inline_rev.contains(&find("[你好](https://example.com)")));
        assert!(inline_rev.contains(&find(":smile:")));
        assert!(inline_rev.contains(&find("&copy;")));
        assert!(inline_rev.contains(&find("<br>")));
        assert!(inline_rev.contains(&find("<ruby>汉<rt>hàn</rt></ruby>")));
        assert!(inline_rev.contains(&find("![行内图](a.png)")));

        // 表格单元格路径共用 resolve_cell_reveals，失焦同样按需展开。
        let cell_rev = resolve_cell_reveals(&ctx_hidden, None, &l1);
        assert!(cell_rev.contains(&find("[你好](https://example.com)")));
        assert!(cell_rev.contains(&find(":smile:")));

        let formula = md.math.iter().find(|f| f.kind == MathKind::Inline).unwrap();
        assert!(is_inline_math_revealed(&ctx_hidden, None, formula));

        // 即使 dismissed_picture 命中该图，查找命中仍强制展开。
        let block_pic = md.pictures.iter().find(|p| p.block).unwrap();
        ctx_hidden.dismissed_picture = Some(block_pic.range.start);
        assert!(is_picture_revealed(&ctx_hidden, None, block_pic));

        let l4 = line_span(4);
        let rule_rev = resolve_line_reveals(&ctx_hidden, None, 4, l4.start, l4.start, &l4, false);
        assert!(
            rule_rev.contains(&(l4.start..l4.end + 1)),
            "rule should reveal: {rule_rev:?}"
        );

        let l5 = line_span(5);
        let alert_rev = resolve_line_reveals(&ctx_hidden, None, 5, l5.start, l5.start, &l5, false);
        assert!(alert_rev.contains(&find("[!NOTE]")));

        assert!(is_toc_editing(&ctx_hidden, None, 7));
        let l7 = line_span(7);
        let toc_rev = resolve_line_reveals(&ctx_hidden, None, 7, l7.start, l7.start, &l7, false);
        assert!(toc_rev.iter().any(|r| r.start <= l7.start && r.end >= l7.end));

        let link_def = &md.link_defs[0];
        let fn_def = &md.footnote_defs[0];
        assert!(is_def_block_focused(&ctx_hidden, None, &link_def.range));
        assert!(is_def_block_focused(&ctx_hidden, None, &fn_def.range));

        // 按下拖选快照同时冻结查找触发的展开态。
        let snap = capture_press_snapshot(&ctx_hidden);
        assert!(snap.inline_maths.contains(&formula.range.start));
        assert!(snap.pictures.contains(&block_pic.range.start));
        assert!(snap.toc_lines.contains(&7));
        assert!(snap.focused_defs.contains(&link_def.range.start));
        assert!(snap.focused_defs.contains(&fn_def.range.start));

        // 3. 清空 find_hits 后全部立即收起。
        let ctx_cleared = make_find_ctx(&doc, &md, &[]);
        assert!(resolve_line_reveals(&ctx_cleared, None, 0, 0, 0, &line_span(0), false).is_empty());
        assert!(resolve_line_reveals(&ctx_cleared, None, 1, l1.start, l1.start, &l1, false).is_empty());
        assert!(!is_inline_math_revealed(&ctx_cleared, None, formula));
        assert!(!is_picture_revealed(&ctx_cleared, None, block_pic));
        assert!(!is_toc_editing(&ctx_cleared, None, 7));
        assert!(!is_def_block_focused(&ctx_cleared, None, &link_def.range));
        assert!(!is_def_block_focused(&ctx_cleared, None, &fn_def.range));
    }
}
