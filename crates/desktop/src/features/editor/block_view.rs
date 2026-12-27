//! 实时模式顶层块容器渲染（引用、警告块、折叠细节、目录、FrontMatter、脚注）。

use gpui::{prelude::*, *};
use pumice_core::{TopBlock, TopBlockKind as K};

use super::{
    EditorView, alert_meta,
    code_block, layout,
    source_reveal::{RevealKind, RevealSnapshot},
    state::{
        CodeLineContext, SourceCardHighlight, SourceCardSpec, SourceLabel,
        code_block_body_lines, code_block_copy_range,
    },
};
use crate::ui::theme::{Theme, fade, metrics};

/// 视觉嵌套引用块的安全最大 Div 嵌套层数，超出部分扁平化发射以根治深嵌套栈溢出。
const MAX_VISUAL_QUOTE_DEPTH: usize = 8;

/// 实时模式顶层块渲染上下文（集中管理可用宽度、引用深度、已由外层槽位消化的列表深度与水平外扩开关）。
#[derive(Clone, Copy, Debug)]
struct BlockRenderCtx {
    width: Pixels,
    quote_depth: usize,
    consumed_list_depth: usize,
    allow_outer_bleed: bool,
}

impl BlockRenderCtx {
    #[inline]
    fn root(width: Pixels) -> Self {
        Self {
            width,
            quote_depth: 0,
            consumed_list_depth: 0,
            allow_outer_bleed: true,
        }
    }

    #[inline]
    fn with_width(self, width: Pixels) -> Self {
        Self { width, ..self }
    }
}

/// 描述各类 `TopBlockKind` 在列表容器内的布局归属（穷举匹配，禁止通配符 `_`）：
/// 后续在 `pumice-core` 中新增任何块类型时，编译器会强制要求在此归类，确保自动接入统一列表内容槽保护。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockListLayout {
    /// 扁平透传容器（自身无边框/卡片外壳，通过显式工作栈 O(1) 栈深展开子节点或逐行委托 `editor_row`）。
    FlatTransparent,
    /// 无视觉占位的尾部锚点或文档首行元信息（不参与列表缩进）。
    ZeroOrDocRoot,
    /// 逐行委托给 `editor_row` 的行级块（缩进、列表标记与复选框由 `editor_row` 按行处理）。
    LineDelegated,
    /// 独立块级卡片/容器（统一经 `wrap_block_in_list_slot` 施加缩进、安全边界隔离与首行标记槽）。
    BlockContainer,
}

#[inline]
fn block_list_layout(kind: K) -> BlockListLayout {
    match kind {
        K::List { .. } | K::ListChunk { .. } | K::ListItem { .. } | K::Paragraph | K::Empty => {
            BlockListLayout::FlatTransparent
        }
        K::DetailsFooter | K::FrontMatter => BlockListLayout::ZeroOrDocRoot,
        K::Heading(_) | K::Rule | K::FootnoteDef | K::LinkDef | K::ImageBlock => {
            BlockListLayout::LineDelegated
        }
        K::Code
        | K::CodeChunk { .. }
        | K::Math
        | K::Html
        | K::Quote
        | K::Alert(_)
        | K::QuoteChunk { .. }
        | K::Details
        | K::DetailsHeader
        | K::Toc
        | K::Table => BlockListLayout::BlockContainer,
    }
}

/// 判断该顶层块是否无视觉容器装饰（可直接通过显式工作栈扁平发射，消除递归与多余 Div 嵌套）。
#[inline]
fn is_flat_transparent(kind: K) -> bool {
    block_list_layout(kind) == BlockListLayout::FlatTransparent
}

/// 计算源码卡片的 `(负向外扩 pad_outer, 右侧补偿内边距 inner_pad_r)`：
/// 顶层源码块保持 `CODE_PAD_OUTER` 微外扩；进入列表或引用容器后严格禁用负向外扩（`0.0`），
/// 保证卡片左边框严格对齐内容列起点 `x = 0`，绝不侵占左侧圆点、数字或任务复选框槽位，
/// 同时在卡片右侧内部补齐等宽留白避免换行代码与工具条贴边。
#[inline]
fn code_card_horizontal_padding(allow_outer_bleed: bool) -> (f32, f32) {
    if allow_outer_bleed {
        (metrics::CODE_PAD_OUTER, 0.0)
    } else {
        (0.0, metrics::CODE_PAD_OUTER)
    }
}

/// 从引用块的语法起点计算祖先列表层级，排除引用首行的子列表。
fn quote_list_depth(syntax: &pumice_core::Markdown, node: &TopBlock, quote_depth: usize) -> usize {
    let quotes = || {
        syntax
            .blocks_at_line(node.first_line)
            .filter(|b| b.kind == pumice_core::BlockKind::Quote && b.last_line >= node.last_line)
    };
    if let Some(block) = quotes().find(|b| b.range.start == node.range.start) {
        return syntax.item_depth(block.range.start);
    }
    // 后续虚拟分片的起点是物理行首，按已渲染的引用层级定位原引用。
    let quotes: Vec<_> = quotes().collect();
    quotes
        .iter()
        .rev()
        .nth(quote_depth)
        .map_or(0, |b| syntax.item_depth(b.range.start))
}

enum FlatWork<'a> {
    Node {
        node: &'a TopBlock,
        include_own_gap: bool,
    },
    Lines {
        start_line: usize,
        end_line: usize,
        visible_rows: std::ops::Range<usize>,
    },
}

impl EditorView {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_block(
        &self,
        node: &TopBlock,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        self.render_block_inner(
            node,
            BlockRenderCtx::root(width),
            0.0,
            theme,
            entity,
            measure_only,
            window,
            cx,
        )
    }

    /// 迭代扁平化发射无容器装饰节点（`List`/`ListChunk`/`ListItem`/`Paragraph`/`Empty`），
    /// 任意深度的嵌套列表均在 O(1) Rust 栈深与 O(1) GPUI Div 嵌套深度内完成渲染。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn collect_flat_block_elements(
        &self,
        root: &TopBlock,
        include_root_gap: bool,
        ctx: BlockRenderCtx,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
        out: &mut Vec<AnyElement>,
    ) {
        let rows = self.editor.view_rows();
        let (doc, _) = self.editor.view();
        let mut work = vec![FlatWork::Node {
            node: root,
            include_own_gap: include_root_gap,
        }];
        let mut pending_gap = 0.0f32;
        let mut tmp: Vec<FlatWork<'_>> = Vec::new();

        while let Some(task) = work.pop() {
            match task {
                FlatWork::Lines {
                    start_line,
                    end_line,
                    visible_rows,
                } => {
                    let total_lines = doc.line_count();
                    let list_gap = self.scale.block_metrics().list_item;
                    for line in start_line..end_line {
                        if self.is_view_hidden_line(doc, line) {
                            continue;
                        }
                        let ls = doc.line_start(line);
                        let le = doc.line_end(line);
                        let line_text = doc.slice(ls..le);
                        let blank_gap =
                            if pumice_core::blocks::is_indented_list_blank_line(&line_text) {
                                let needs_gap = if ctx.quote_depth > 0 {
                                    pumice_core::blocks::active_blank_needs_paragraph_gap(
                                        |l| {
                                            let s = doc.slice(doc.line_start(l)..doc.line_end(l));
                                            pumice_core::list::is_pure_quote_blank_line(&s)
                                                && pumice_core::list::quote_depth_of(&s)
                                                    == ctx.quote_depth
                                        },
                                        line,
                                        total_lines,
                                    )
                                } else {
                                    pumice_core::blocks::active_blank_needs_paragraph_gap(
                                        |l| doc.is_blank_line(l),
                                        line,
                                        total_lines,
                                    )
                                };
                                if needs_gap { list_gap } else { 0.0 }
                            } else {
                                0.0
                            };
                        for row in rows.first(line).max(visible_rows.start)
                            ..rows.first(line + 1).min(visible_rows.end)
                        {
                            let el = self.editor_row(
                                row,
                                ctx.width,
                                ctx.consumed_list_depth,
                                theme,
                                entity,
                                measure_only,
                                window,
                                cx,
                            );
                            let gap = std::mem::take(&mut pending_gap).max(blank_gap);
                            if gap > 0.0 {
                                out.push(div().w_full().pt(px(gap)).child(el).into_any_element());
                            } else {
                                out.push(el);
                            }
                        }
                    }
                }
                FlatWork::Node {
                    node,
                    include_own_gap,
                } => {
                    if !is_flat_transparent(node.kind) {
                        let extra_gap = std::mem::take(&mut pending_gap);
                        let el = self.render_block_inner(
                            node,
                            ctx,
                            extra_gap,
                            theme,
                            entity,
                            measure_only,
                            window,
                            cx,
                        );
                        out.push(el);
                        continue;
                    }
                    if include_own_gap {
                        pending_gap += node.gap_before;
                    }
                    // 开启「忽略连续空格与单个换行」时，实时模式将普通多行正文段落合并为单一流式排版块。
                    let can_merge_paragraph = !self.editor.source
                        && self.markdown_settings.ignore_line_break
                        && node.kind == K::Paragraph
                        && node.children.is_empty()
                        && node.first_line < node.last_line
                        && node.range.len() <= pumice_core::ROW_CHUNK_BYTES * 4
                        && self.editor.view_syntax().is_some_and(|md| {
                            let ctx = self.reveal_context(md, self.is_edit_focused(window));
                            let freeze = self.active_reveal_freeze();
                            !md.pictures_in(node.range.clone())
                                .any(|pic| super::reveal::is_picture_revealed(&ctx, freeze, pic))
                                && (node.first_line..=node.last_line).all(|line| {
                                    let ls = doc.line_start(line);
                                    let le = doc.line_end(line);
                                    !md.is_block_picture_line(ls, le)
                                        && md.alert_on_line(ls, le).is_none()
                                        && md.link_def_on_line(ls, le).is_none()
                                        && md.footnote_def_at(ls).is_none()
                                })
                        });
                    if can_merge_paragraph {
                        let el = self.editor_merged_paragraph(
                            node.first_line,
                            node.last_line,
                            ctx.width,
                            theme,
                            entity,
                            measure_only,
                            window,
                            cx,
                        );
                        if pending_gap > 0.0 {
                            let gap = std::mem::take(&mut pending_gap);
                            out.push(div().w_full().pt(px(gap)).child(el).into_any_element());
                        } else {
                            out.push(el);
                        }
                        continue;
                    }
                    let visible_rows = rows.row(doc, node.range.start)
                        ..rows.row(doc, node.range.end.saturating_sub(1).max(node.range.start)) + 1;
                    let end_content = node.last_line + 1;
                    let mut next = node.first_line;
                    tmp.clear();
                    for child in &node.children {
                        if next < child.first_line {
                            tmp.push(FlatWork::Lines {
                                start_line: next,
                                end_line: child.first_line,
                                visible_rows: visible_rows.clone(),
                            });
                        }
                        tmp.push(FlatWork::Node {
                            node: child,
                            include_own_gap: true,
                        });
                        next = next.max(child.last_line + 1);
                    }
                    if next < end_content {
                        tmp.push(FlatWork::Lines {
                            start_line: next,
                            end_line: end_content,
                            visible_rows,
                        });
                    }
                    work.extend(tmp.drain(..).rev());
                }
            }
        }
    }

    /// 结合当前渲染视图（含 IME 预编辑视图）与活跃软换行判定该行在实时模式下是否隐藏。
    fn is_view_hidden_line(&self, doc: &pumice_core::Document, line: usize) -> bool {
        if self.editor.source {
            return false;
        }
        if self.editor.soft_break_line == Some(line) && Self::line_is_soft_break_blank(doc, line) {
            return false;
        }
        layout::is_live_hidden_line(self.editor.view_syntax(), doc, line)
    }

    /// 探测任意顶层块所属的列表嵌套层级（对跨分片代码块/公式/HTML 回退到所属块首行，确保跨分片缩进完全一致）。
    fn block_list_depth(&self, node: &TopBlock, quote_depth: usize) -> usize {
        let Some(syntax) = self.editor.view_syntax() else {
            return 0;
        };
        if syntax.items.is_empty() {
            return 0;
        }
        if matches!(node.kind, K::Quote | K::Alert(_) | K::QuoteChunk { .. }) {
            return quote_list_depth(syntax, node, quote_depth);
        }
        let (doc, _) = self.editor.view();
        let ls = doc.line_start(node.first_line);
        let le = doc.line_end(node.first_line);
        let lt = doc.slice(ls..le);
        let depth = syntax.item_depth_on_line(ls, &lt);
        if depth > 0 {
            return depth;
        }
        let owner_start = match node.kind {
            K::Code | K::CodeChunk { .. } => syntax
                .code_block_at(node.range.start)
                .or_else(|| syntax.code_block_at(le))
                .map(|b| b.range.start),
            K::Math => syntax
                .math_overlapping(ls, le)
                .map(|f| f.range.start),
            K::Html => syntax.html_block_at(node.range.start).map(|h| h.range.start),
            _ => None,
        };
        if let Some(start) = owner_start {
            let line = doc.line_at(start);
            let ols = doc.line_start(line);
            let ole = doc.line_end(line);
            let olt = doc.slice(ols..ole);
            syntax.item_depth_on_line(ols, &olt)
        } else {
            0
        }
    }

    /// 计算块容器首行列表标记（圆点/数字/复选框）的 `(顶部对齐偏移, 参照行高)`，
    /// 使不同卡片外壳（源码卡片、折叠 details、目录卡片、普通容器）的首行标记均与视觉首行齐平。
    fn block_marker_alignment(&self, node: &TopBlock, window: &Window) -> (Pixels, Pixels) {
        let body_line = px(self.scale.body_line());
        let code_align = (px(metrics::CODE_PAD_TOP), px(self.scale.code_line_height()));
        let (doc, _) = self.editor.view();
        let focused = self.is_edit_focused(window);
        match node.kind {
            K::Code | K::CodeChunk { .. } => {
                if let Some(block) = self.editor.view_syntax().and_then(|m| {
                    m.code_block_at(node.range.start)
                        .or_else(|| m.code_block_at(doc.line_end(node.first_line)))
                }) {
                    if self.is_mermaid_code_block_enabled(block) {
                        let editing = self.editing_diagram(block, focused);
                        let revealed = self
                            .source_reveal_snapshot(RevealKind::Mermaid, block.range.start, editing)
                            .is_some();
                        return if revealed { code_align } else { (px(0.), body_line) };
                    }
                    if block.is_math_fence_with(self.markdown_options.code_block_math) {
                        let editing = self
                            .math_by_start(block.range.start)
                            .is_some_and(|f| self.editing_math(&f, focused));
                        let revealed = self
                            .source_reveal_snapshot(RevealKind::Math, block.range.start, editing)
                            .is_some();
                        return if revealed { code_align } else { (px(0.), body_line) };
                    }
                    return code_align;
                }
                (px(0.), body_line)
            }
            K::Math => {
                let revealed = self
                    .math_by_start(self.display_math_block_start(node))
                    .is_some_and(|formula| {
                        let editing = self.editing_math(&formula, focused);
                        self.source_reveal_snapshot(RevealKind::Math, formula.range.start, editing)
                            .is_some()
                    });
                if revealed { code_align } else { (px(0.), body_line) }
            }
            K::Html => {
                let revealed = self
                    .html_block_by_start(node.range.start)
                    .or_else(|| self.html_block_at(node.range.start))
                    .is_some_and(|b| {
                        let editing = self.editing_html(b, focused);
                        self.source_reveal_snapshot(RevealKind::Html, b.range.start, editing)
                            .is_some()
                    });
                if revealed { code_align } else { (px(0.), body_line) }
            }
            K::Details | K::DetailsHeader => (px(8.), body_line),
            K::Toc => {
                let editing_toc = self.editor.view_syntax().is_some_and(|syntax| {
                    let ctx = self.reveal_context(syntax, focused);
                    super::reveal::is_toc_editing(&ctx, self.active_reveal_freeze(), node.first_line)
                });
                if editing_toc {
                    (px(0.), body_line)
                } else {
                    (px(10.), body_line)
                }
            }
            _ => (px(0.), body_line),
        }
    }

    /// 列表分片可以将虚拟块左边界扩到列表标记，公式仍用定界符位置作为渲染键。
    fn display_math_block_start(&self, node: &TopBlock) -> usize {
        let (doc, _) = self.editor.view();
        let start = doc.line_start(node.first_line);
        let end = doc.line_end(node.first_line);
        self.editor
            .view_syntax()
            .and_then(|syntax| {
                if node.kind == K::Math {
                    syntax
                        .math_overlapping(start, end)
                        .filter(|formula| formula.kind == pumice_core::MathKind::Display)
                        .map(|formula| formula.range.start)
                } else {
                    syntax.code_block_at(end).map(|block| block.range.start)
                }
            })
            .unwrap_or(node.range.start)
    }

    /// 统一列表内容槽包装器：为任意 `BlockContainer` 自动施加列表缩进、内容安全列宽、
    /// 禁负向外扩标志与首行列表标记槽（无序圆点/有序数字/任务复选框），并更新 `consumed_list_depth`
    /// 防止子容器或子行重复缩进或重复绘制标记。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn wrap_block_in_list_slot(
        &self,
        node: &TopBlock,
        ctx: BlockRenderCtx,
        theme: Theme,
        entity: &Entity<Self>,
        window: &mut Window,
        render_inner: impl FnOnce(BlockRenderCtx, &mut Window) -> AnyElement,
    ) -> AnyElement {
        let block_depth = self.block_list_depth(node, ctx.quote_depth);
        let delta_depth = block_depth.saturating_sub(ctx.consumed_list_depth);
        let (indent_px, content_w_px) =
            layout::list_slot_widths(f32::from(ctx.width), delta_depth, self.scale);
        let indent = px(indent_px);
        let content_width = px(content_w_px);
        let next_ctx = BlockRenderCtx {
            width: content_width,
            quote_depth: ctx.quote_depth,
            consumed_list_depth: ctx.consumed_list_depth.max(block_depth),
            allow_outer_bleed: ctx.allow_outer_bleed && block_depth == 0 && ctx.quote_depth == 0,
        };
        let is_continuation_chunk = matches!(
            node.kind,
            K::CodeChunk { first: false, .. } | K::QuoteChunk { first: false, .. }
        );
        let marker_el: Option<AnyElement> = if delta_depth > 0 && !is_continuation_chunk {
            let (doc, _) = self.editor.view();
            let ls = doc.line_start(node.first_line);
            let le = doc.line_end(node.first_line);
            let lt = doc.slice(ls..le);
            let (top_offset, marker_line_h) = self.block_marker_alignment(node, window);
            self.editor.view_syntax().and_then(|syntax| {
                let task_idx = syntax.tasks.partition_point(|t| t.range.end <= ls);
                if let Some(task) = syntax.tasks.get(task_idx).filter(|t| {
                    t.range.start < le && syntax.item_depth(t.range.start) == block_depth
                }) {
                    return self.render_task_checkbox(
                        task.range.clone(),
                        task.checked,
                        px(0.),
                        top_offset,
                        marker_line_h,
                        theme,
                        entity,
                    );
                }
                let mark = syntax
                    .item_mark_on_line(ls, &lt)
                    .filter(|m| {
                        m.item.start >= ls
                            && m.item.start < le
                            && syntax.item_depth(m.item.start) == block_depth
                    })?;
                Some(
                    super::render::render_list_bullet(
                        Some(mark),
                        block_depth,
                        self.scale,
                        marker_line_h,
                        px(self.scale.body_size()),
                        top_offset,
                        theme,
                    )
                    .into_any_element(),
                )
            })
        } else {
            None
        };

        let content_el = render_inner(next_ctx, window);
        if indent > px(0.) || marker_el.is_some() {
            div()
                .flex()
                .w(ctx.width)
                .child(div().w(indent).flex_shrink_0())
                .child(
                    div()
                        .relative()
                        .w(content_width)
                        .when_some(marker_el, |el, m| el.child(m))
                        .child(content_el),
                )
                .into_any_element()
        } else {
            content_el
        }
    }

    /// 迭代展开超过最大可视化嵌套深度的引用块子树，防止病理级 `> > > ...` 触发栈溢出。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_flat_deep_quote(
        &self,
        root: &TopBlock,
        ctx: BlockRenderCtx,
        border_color: Hsla,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let rows = self.editor.view_rows();
        let (doc, _) = self.editor.view();
        let inner = (ctx.width - px(14.)).max(px(80.));
        let inner_ctx = BlockRenderCtx {
            width: inner,
            quote_depth: MAX_VISUAL_QUOTE_DEPTH,
            consumed_list_depth: ctx.consumed_list_depth,
            allow_outer_bleed: false,
        };
        let mut out: Vec<AnyElement> = Vec::new();
        let mut stack: Vec<(&TopBlock, bool)> = vec![(root, false)];
        let mut pending_gap = 0.0f32;
        while let Some((cur, include_gap)) = stack.pop() {
            if include_gap {
                pending_gap += cur.gap_before;
            }
            if is_flat_transparent(cur.kind) {
                let before_len = out.len();
                self.collect_flat_block_elements(
                    cur,
                    false,
                    inner_ctx,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                    &mut out,
                );
                if pending_gap > 0.0 && out.len() > before_len {
                    let gap = std::mem::take(&mut pending_gap);
                    let first_el = out.remove(before_len);
                    out.insert(
                        before_len,
                        div().w_full().pt(px(gap)).child(first_el).into_any_element(),
                    );
                }
                continue;
            }
            if matches!(cur.kind, K::Quote | K::Alert(_) | K::QuoteChunk { .. }) {
                if !cur.children.is_empty() {
                    for child in cur.children.iter().rev() {
                        stack.push((child, true));
                    }
                    continue;
                }
                let visible_rows = rows.row(doc, cur.range.start)
                    ..rows.row(doc, cur.range.end.saturating_sub(1).max(cur.range.start)) + 1;
                for line in cur.first_line..=cur.last_line {
                    if self.is_view_hidden_line(doc, line) {
                        continue;
                    }
                    for row in rows.first(line).max(visible_rows.start)
                        ..rows.first(line + 1).min(visible_rows.end)
                    {
                        let el = self.editor_row(
                            row,
                            inner,
                            inner_ctx.consumed_list_depth,
                            theme,
                            entity,
                            measure_only,
                            window,
                            cx,
                        );
                        if pending_gap > 0.0 {
                            let gap = std::mem::take(&mut pending_gap);
                            out.push(div().w_full().pt(px(gap)).child(el).into_any_element());
                        } else {
                            out.push(el);
                        }
                    }
                }
                continue;
            }
            let extra_gap = std::mem::take(&mut pending_gap);
            out.push(self.render_block_inner(
                cur,
                inner_ctx,
                extra_gap,
                theme,
                entity,
                measure_only,
                window,
                cx,
            ));
        }
        div()
            .flex()
            .flex_col()
            .w(ctx.width)
            .border_l(px(2.))
            .border_color(border_color)
            .pl(px(10.))
            .children(out)
            .into_any_element()
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_block_inner(
        &self,
        node: &TopBlock,
        ctx: BlockRenderCtx,
        extra_gap: f32,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let effective_gap = node.gap_before + extra_gap;
        match block_list_layout(node.kind) {
            BlockListLayout::FlatTransparent => {
                let mut elements = Vec::new();
                self.collect_flat_block_elements(
                    node,
                    false,
                    ctx,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                    &mut elements,
                );
                let body = div().flex().flex_col().w(ctx.width).children(elements);
                div()
                    .flex()
                    .pt(px(effective_gap))
                    .justify_center()
                    .w_full()
                    .child(body)
                    .into_any_element()
            }
            BlockListLayout::ZeroOrDocRoot => {
                if node.kind == K::DetailsFooter {
                    return div().h_0().into_any_element();
                }
                let body = self.render_block_content(
                    node,
                    ctx,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                );
                div()
                    .flex()
                    .pt(px(effective_gap))
                    .justify_center()
                    .w_full()
                    .child(body)
                    .into_any_element()
            }
            BlockListLayout::LineDelegated => {
                let body = self.render_block_content(
                    node,
                    ctx,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                );
                div()
                    .flex()
                    .pt(px(effective_gap))
                    .justify_center()
                    .w_full()
                    .child(body)
                    .into_any_element()
            }
            BlockListLayout::BlockContainer => {
                let slotted = self.wrap_block_in_list_slot(
                    node,
                    ctx,
                    theme,
                    entity,
                    window,
                    |inner_ctx, window| {
                        self.render_block_content(
                            node,
                            inner_ctx,
                            theme,
                            entity,
                            measure_only,
                            window,
                            cx,
                        )
                    },
                );
                div()
                    .flex()
                    .pt(px(effective_gap))
                    .justify_center()
                    .w_full()
                    .child(slotted)
                    .into_any_element()
            }
        }
    }

    /// 渲染单个非扁平块本体（返回严格占据 `[0, ctx.width]` 且顶部从 `y = 0` 开始的元素，
    /// 块前段距与列表槽缩进/标记均已由外层 `render_block_inner` 统一处理）。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_block_content(
        &self,
        node: &TopBlock,
        ctx: BlockRenderCtx,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let width = ctx.width;
        // 引用块与警告块：迭代剥离连续纯嵌套引用链，并限制可视化 Div 深度以防深嵌套栈溢出。
        if matches!(node.kind, K::Quote | K::Alert(_) | K::QuoteChunk { .. }) {
            let mut chain: Vec<(&TopBlock, Hsla, f32)> = Vec::new();
            let mut cur = node;
            let mut cur_gap = 0.0_f32;
            loop {
                let alert = match cur.kind {
                    K::Alert(a) => Some(a),
                    K::QuoteChunk { alert, .. } => alert,
                    _ => None,
                };
                let color = match alert {
                    Some(a) => theme.markdown.alerts[alert_meta(a).2],
                    None => theme.borders.strong,
                };
                chain.push((cur, color.into(), cur_gap));
                if cur.children.len() == 1
                    && matches!(
                        cur.children[0].kind,
                        K::Quote | K::Alert(_) | K::QuoteChunk { .. }
                    )
                    && cur.first_line == cur.children[0].first_line
                    && cur.last_line == cur.children[0].last_line
                {
                    let child = &cur.children[0];
                    cur_gap = child.gap_before;
                    cur = child;
                } else {
                    break;
                }
            }
            if ctx.quote_depth >= MAX_VISUAL_QUOTE_DEPTH {
                let (_, border_color, _) = chain[0];
                return self.render_flat_deep_quote(
                    cur,
                    ctx,
                    border_color,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                );
            }
            let max_add = MAX_VISUAL_QUOTE_DEPTH.saturating_sub(ctx.quote_depth);
            let visual_layers = chain.len().min(max_add);
            let inner_width = (width - px(34. * visual_layers as f32)).max(px(80.));
            let next_quote_depth = (ctx.quote_depth + visual_layers).min(MAX_VISUAL_QUOTE_DEPTH);
            let inner_ctx = BlockRenderCtx {
                width: inner_width,
                quote_depth: next_quote_depth,
                consumed_list_depth: ctx.consumed_list_depth,
                allow_outer_bleed: false,
            };
            let inner_node = cur;
            let mut inner_elements = Vec::new();
            let rows = self.editor.view_rows();
            let (doc, _) = self.editor.view();
            let visible_rows = rows.row(doc, inner_node.range.start)
                ..rows.row(
                    doc,
                    inner_node
                        .range
                        .end
                        .saturating_sub(1)
                        .max(inner_node.range.start),
                ) + 1;
            let mut next = inner_node.first_line;
            let end_content = inner_node.last_line + 1;
            for child in &inner_node.children {
                for line in next..child.first_line {
                    if self.is_view_hidden_line(doc, line) {
                        continue;
                    }
                    for row in rows.first(line).max(visible_rows.start)
                        ..rows.first(line + 1).min(visible_rows.end)
                    {
                        inner_elements.push(self.editor_row(
                            row,
                            inner_width,
                            inner_ctx.consumed_list_depth,
                            theme,
                            entity,
                            measure_only,
                            window,
                            cx,
                        ));
                    }
                }
                if is_flat_transparent(child.kind) {
                    self.collect_flat_block_elements(
                        child,
                        true,
                        inner_ctx,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                        &mut inner_elements,
                    );
                } else {
                    inner_elements.push(self.render_block_inner(
                        child,
                        inner_ctx,
                        0.0,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                    ));
                }
                next = next.max(child.last_line + 1);
            }
            for line in next..end_content {
                if self.is_view_hidden_line(doc, line) {
                    continue;
                }
                if line > next && self.is_view_hidden_line(doc, line - 1) {
                    inner_elements.push(div().h(px(13.)).into_any_element());
                }
                for row in rows.first(line).max(visible_rows.start)
                    ..rows.first(line + 1).min(visible_rows.end)
                {
                    inner_elements.push(self.editor_row(
                        row,
                        inner_width,
                        inner_ctx.consumed_list_depth,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                    ));
                }
            }
            // 由内向外迭代包裹可视化引用左边框。
            let mut wrapped = div()
                .flex()
                .flex_col()
                .w(inner_width)
                .children(inner_elements);
            for (idx, (_, color, layer_gap)) in chain[..visual_layers].iter().enumerate().rev() {
                let layer_w = (width - px(34. * idx as f32)).max(px(80.));
                let bordered = div()
                    .flex()
                    .flex_col()
                    .w(layer_w)
                    .border_l(px(4.))
                    .border_color(*color)
                    .px(px(15.))
                    .child(wrapped);
                wrapped = if idx == 0 {
                    bordered
                } else {
                    div()
                        .flex()
                        .pt(px(*layer_gap))
                        .w_full()
                        .child(bordered)
                };
            }
            return wrapped.into_any_element();
        }

        let mut body = div().flex().flex_col().w(width);
        let mut first_content = node.first_line;
        let mut end_content = node.last_line + 1;
        match node.kind {
            K::DetailsFooter => return div().h_0().into_any_element(),
            K::Details | K::DetailsHeader => {
                let (next_body, expanded) = self.apply_details_container(body, node, theme, entity);
                body = next_body;
                if node.kind == K::DetailsHeader || !expanded {
                    return body.into_any_element();
                }
                first_content += 2;
                end_content -= 1;
            }
            K::FootnoteDef | K::LinkDef => {
                // 对齐 Typora `.footnotes`：`font-size: 0.9rem; opacity: 0.8;`。
                // 聚焦编辑时取消透明度压暗以保证符号与源码清晰可读，拖选冻结期间与行渲染完全同步。
                let editor_focused = self.is_edit_focused(window);
                let focused = self.editor.view_syntax().is_some_and(|syntax| {
                    let ctx = self.reveal_context(syntax, editor_focused);
                    super::reveal::is_def_block_focused(
                        &ctx,
                        self.active_reveal_freeze(),
                        &node.range,
                    )
                });
                body = body.text_size(px(self.scale.footnote_size())).text_color(
                    if focused {
                        theme.text.primary
                    } else {
                        theme.text.secondary
                    },
                );
                if !focused {
                    body = body.opacity(0.8);
                }
            }
            K::Code if self.is_mermaid_top_block(node) => {
                // 抽出独立函数避免增大递归的 `render_block` 栈帧（Windows 调试构建 1 MiB 栈限）。
                return self.render_mermaid_block(
                    node,
                    ctx,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                );
            }
            K::Code if self.is_math_top_block(node) => {
                if let Some(el) = self.render_math_top_block(
                    node,
                    ctx,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                ) {
                    return el;
                }
            }
            K::Code | K::CodeChunk { .. } => {
                if let Some(el) = self.render_code_top_block(
                    node,
                    ctx,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                ) {
                    return el;
                }
            }
            K::Toc => {
                if let Some(toc_body) = self.render_toc_card(body, node, theme, entity, window) {
                    body = toc_body;
                    first_content = end_content;
                } else {
                    body = div().flex().flex_col().w(width);
                }
            }
            K::FrontMatter => {
                body = self.apply_front_matter_container(body, theme);
            }
            K::Math => {
                // 抽出独立函数避免增大递归的 `render_block` 栈帧（嵌套列表等深递归场景）。
                if let Some(el) = self.render_math_top_block(
                    node,
                    ctx,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                ) {
                    return el;
                }
            }
            K::Html => {
                if let Some(el) = self.render_html_top_block(
                    node,
                    ctx,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                ) {
                    return el;
                }
            }
            K::ImageBlock => {
                if let Some(el) = self.render_image_top_block(
                    node,
                    ctx,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                ) {
                    return el;
                }
            }
            _ => {}
        }

        let rows = self.editor.view_rows();
        let is_footnote_def = node.kind == K::FootnoteDef;
        let inner = if node.kind == K::FrontMatter {
            (width - px(32. * self.scale.text_scale)).max(px(1.))
        } else if node.kind == K::Details {
            (width - px(26.)).max(px(80.))
        } else {
            width
        };
        let child_ctx = BlockRenderCtx {
            width: inner,
            quote_depth: ctx.quote_depth,
            consumed_list_depth: ctx.consumed_list_depth,
            allow_outer_bleed: ctx.allow_outer_bleed && node.kind != K::Details && !is_footnote_def,
        };
        let (doc, selection) = self.editor.view();
        let editing_line = doc.line_at(selection.head);
        let visible_rows = rows.row(doc, node.range.start)
            ..rows.row(doc, node.range.end.saturating_sub(1).max(node.range.start)) + 1;

        let mut next = first_content;
        for child in &node.children {
            for line in next..child.first_line {
                if is_footnote_def
                    && line > node.first_line
                    && doc.line(line).1.trim().is_empty()
                    && line != editing_line
                {
                    continue;
                }
                for row in rows.first(line).max(visible_rows.start)
                    ..rows.first(line + 1).min(visible_rows.end)
                {
                    body = body.child(self.editor_row(
                        row,
                        inner,
                        child_ctx.consumed_list_depth,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                    ));
                }
            }
            if is_footnote_def && child.kind != K::Paragraph {
                let indent = px(16. * self.scale.text_scale);
                let child_el = self.render_block_inner(
                    child,
                    child_ctx.with_width((inner - indent).max(px(80.))),
                    0.0,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                );
                body = body.child(div().w_full().pl(indent).child(child_el));
            } else {
                body = body.child(self.render_block_inner(
                    child,
                    child_ctx,
                    0.0,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                ));
            }
            next = next.max(child.last_line + 1);
        }

        for line in next..end_content {
            if is_footnote_def
                && doc.line(line).1.trim().is_empty()
                && line < node.last_line
                && line != editing_line
            {
                continue;
            }
            for row in
                rows.first(line).max(visible_rows.start)..rows.first(line + 1).min(visible_rows.end)
            {
                body = body.child(self.editor_row(
                    row,
                    inner,
                    child_ctx.consumed_list_depth,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                ));
            }
        }

        if is_footnote_def
            && !node.children.is_empty()
            && let Some(ret_row) = self.render_footnote_returns_footer(node.range.start, theme, entity)
        {
            body = body.child(ret_row);
        }

        body.into_any_element()
    }

    #[inline(never)]
    fn apply_details_container(
        &self,
        mut body: Div,
        node: &TopBlock,
        theme: Theme,
        entity: &Entity<Self>,
    ) -> (Div, bool) {
        let (doc, _) = self.editor.view();
        let (_, open_line) = doc.line(node.first_line);
        let (_, summary) = doc.line(node.first_line + 1);
        let summary_trimmed = summary.trim();
        let label_raw = summary_trimmed
            .strip_prefix("<summary>")
            .or_else(|| summary_trimmed.strip_prefix("<SUMMARY>"))
            .unwrap_or(summary_trimmed);
        let label_raw = label_raw
            .strip_suffix("</summary>")
            .or_else(|| label_raw.strip_suffix("</SUMMARY>"))
            .unwrap_or(label_raw);
        let label = super::html_parse::decode_html_entities(label_raw);
        let start = node.range.start;
        let expanded =
            pumice_core::is_details_expanded(&open_line, start, &self.editor.open_details);
        let owner = entity.clone();
        let toggle = div()
            .id(("details", start))
            .flex()
            .items_center()
            .gap(px(6.))
            .cursor_pointer()
            .font_weight(FontWeight::BOLD)
            .text_color(theme.text.primary)
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(theme.text.secondary)
                    .child(if expanded { "▾" } else { "▸" }),
            )
            .child(label)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| {
                owner.update(cx, |ed, cx| {
                    ed.toggle_details(start, cx);
                });
            });
        body = body
            .border_1()
            .border_color(theme.borders.subtle)
            .rounded(px(4.))
            .px(px(12.))
            .py(px(8.))
            .gap(px(4.))
            .child(toggle);
        (body, expanded)
    }

    #[inline(never)]
    fn render_toc_card(
        &self,
        mut body: Div,
        node: &TopBlock,
        theme: Theme,
        entity: &Entity<Self>,
        window: &Window,
    ) -> Option<Div> {
        let editor_focused = self.is_edit_focused(window);
        let editing_toc = self.editor.view_syntax().is_some_and(|syntax| {
            let ctx = self.reveal_context(syntax, editor_focused);
            super::reveal::is_toc_editing(&ctx, self.active_reveal_freeze(), node.first_line)
        });
        if editing_toc {
            return None;
        }
        let card_owner = entity.clone();
        let toc_start = node.range.start;
        let toc_line = node.first_line;
        body = body
            .bg(theme.surfaces.panel_bg)
            .rounded(px(6.))
            .px(px(16.))
            .py(px(10.))
            .on_mouse_down(MouseButton::Left, move |_, win, cx| {
                cx.stop_propagation();
                card_owner.update(cx, |ed, cx| {
                    ed.focus_toc_source(toc_start, win, cx);
                });
            });
        if self.editor.outline.is_empty() {
            body = body.child(
                div()
                    .text_size(px(self.scale.body_size()))
                    .line_height(px(self.scale.body_line()))
                    .text_color(theme.text.muted)
                    .child("暂无标题"),
            );
        } else {
            for h in &self.editor.outline {
                let owner = entity.clone();
                let offset = h.start;
                let item_id: SharedString = format!("toc-{}-{offset}", node.range.start).into();
                body = body.child(
                    div()
                        .id(item_id)
                        .pl(px(
                            (h.level.saturating_sub(1) as f32) * 14. * self.scale.text_scale,
                        ))
                        .text_size(px(self.scale.body_size()))
                        .line_height(px(self.scale.body_line()))
                        .text_color(theme.accent.primary)
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(h.title.clone())
                        .on_click(move |_, win, cx| {
                            owner.update(cx, |ed, cx| {
                                ed.jump_from_toc(toc_line, offset, win, cx);
                            });
                        }),
                );
            }
        }
        Some(body)
    }

    #[inline(never)]
    fn apply_front_matter_container(&self, mut body: Div, theme: Theme) -> Div {
        let (doc, _) = self.editor.view();
        let pad = px(16. * self.scale.text_scale);
        let fm_empty = self
            .editor
            .view_syntax()
            .and_then(|s| s.front_matter_body())
            .is_some_and(|b| doc.slice(b).trim_matches(['\r', '\n']).is_empty());
        body = body
            .relative()
            .bg(theme.surfaces.metadata_bg)
            .rounded(px(3.))
            .p(pad);
        if fm_empty {
            body = body.child(
                div()
                    .absolute()
                    .top(pad)
                    .left(pad)
                    .text_size(px(13.6 * self.scale.text_scale))
                    .line_height(px(13.6 * 1.45 * self.scale.text_scale))
                    .font_family(theme.mono())
                    .text_color(theme.text.muted)
                    .child("输入 YAML Front Matter"),
            );
        }
        body
    }

    /// 独立渲染多段落脚注末尾的回到角标行，避免增大递归 `render_block` 的调试栈帧。
    #[inline(never)]
    fn render_footnote_returns_footer(
        &self,
        block_start: usize,
        theme: Theme,
        entity: &Entity<Self>,
    ) -> Option<AnyElement> {
        let syntax = self.editor.view_syntax()?;
        let def = syntax.footnote_def_at(block_start)?;
        let refs: Vec<usize> = syntax
            .footnote_refs_for(&def.key)
            .map(|r| r.range.start)
            .collect();
        if refs.is_empty() {
            return None;
        }
        let fn_size = px(self.scale.footnote_size());
        let fn_line_h = px(self.scale.body_line() * 0.9);
        let mut ret_row = div()
            .pl(px(16. * self.scale.text_scale))
            .pt(px(6. * self.scale.text_scale))
            .flex()
            .items_center()
            .gap(px(4. * self.scale.text_scale));
        for (idx, target) in refs.into_iter().enumerate() {
            let owner = entity.clone();
            ret_row = ret_row.child(
                div()
                    .id(SharedString::from(format!("fn-ret-end-{block_start}-{idx}")))
                    .font_family(theme.mono())
                    .text_size(fn_size)
                    .line_height(fn_line_h)
                    .text_color(theme.accent.primary)
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, win, cx| {
                        owner.update(cx, |ed, cx| ed.jump(target, win, cx));
                    })
                    .child("↩"),
            );
        }
        Some(ret_row.into_any_element())
    }
    /// 独立渲染普通代码块与超长代码块分片，走统一块级卡片容器。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_code_top_block(
        &self,
        node: &TopBlock,
        ctx: BlockRenderCtx,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let (doc, _) = self.editor.view();
        let block = self
            .editor
            .view_syntax()
            .and_then(|m| {
                m.code_block_at(node.range.start)
                    .or_else(|| m.code_block_at(doc.line_end(node.first_line)))
            })
            .filter(|b| !b.fenced || !b.content.is_empty() || b.close_line.is_some())?;
        let (show_top, show_bottom) = match node.kind {
            K::CodeChunk { first, last } => (first, last),
            _ => (true, true),
        };
        let spec = self.build_code_card_spec(
            block,
            node.range.start,
            node.first_line,
            node.last_line,
            show_top,
            show_bottom,
        );
        Some(self.render_source_card(
            spec,
            ctx.width,
            ctx.allow_outer_bleed,
            theme,
            entity,
            measure_only,
            window,
            cx,
        ))
    }

    /// 由 `CodeBlock` 构建统一源码卡片描述（覆盖普通代码、分片代码、Mermaid 与 ` ```math `）。
    fn build_code_card_spec(
        &self,
        block: &pumice_core::CodeBlock,
        chunk_key: usize,
        node_first_line: usize,
        node_last_line: usize,
        show_top: bool,
        show_bottom: bool,
    ) -> SourceCardSpec {
        let (doc, _) = self.editor.view();
        let (block_first_body, block_last_body) = code_block_body_lines(doc, block);
        let empty_placeholder = block.fenced && block.content.is_empty() && block.close_line.is_some();
        let first_body_line = if empty_placeholder {
            block_first_body
        } else {
            node_first_line.max(block_first_body)
        };
        let last_body_line = if empty_placeholder {
            block_last_body
        } else {
            node_last_line.min(block_last_body).max(first_body_line)
        };
        let total_lines = block_last_body.saturating_sub(block_first_body) + 1;
        let label = if !block.fenced {
            None
        } else if self.is_mermaid_code_block_enabled(block) {
            Some(SourceLabel::ReadOnly("mermaid"))
        } else if block.is_math_fence_with(self.markdown_options.code_block_math) {
            Some(SourceLabel::ReadOnly("LaTeX"))
        } else {
            Some(SourceLabel::Editable {
                language: block.language.clone(),
                info_span: block.info_span.clone(),
            })
        };
        SourceCardSpec {
            block_start: block.range.start,
            chunk_key,
            first_body_line,
            last_body_line,
            block_first_body_line: block_first_body,
            total_lines,
            empty_placeholder,
            show_top,
            show_bottom,
            fenced: block.fenced,
            label,
            copy_range: code_block_copy_range(doc, block),
            show_line_numbers: self.markdown_settings.show_code_line_numbers,
            wrap_lines: self.markdown_settings.code_line_wrapping,
            highlight: SourceCardHighlight::CodeBlock(block.range.start),
        }
    }

    /// 根据展开类型构造 Mermaid / 块级公式 / HTML 源码卡片描述。
    fn build_reveal_card_spec(&self, node: &TopBlock, wrap: &RevealWrap) -> Option<SourceCardSpec> {
        let (doc, _) = self.editor.view();
        let syntax = self.editor.view_syntax()?;
        match wrap.kind {
            RevealKind::Mermaid => {
                let block = syntax
                    .code_block_at(wrap.start)
                    .or_else(|| syntax.code_block_at(doc.line_end(node.first_line)))?;
                Some(self.build_code_card_spec(
                    block,
                    block.range.start,
                    node.first_line,
                    node.last_line,
                    true,
                    true,
                ))
            }
            RevealKind::Math => {
                if let Some(block) = syntax
                    .code_block_at(wrap.start)
                    .filter(|b| b.is_math_fence_with(self.markdown_options.code_block_math))
                {
                    return Some(self.build_code_card_spec(
                        block,
                        block.range.start,
                        node.first_line,
                        node.last_line,
                        true,
                        true,
                    ));
                }
                let formula = self.math_by_start(wrap.start)?;
                let open_line = doc.line_at(formula.open.start);
                let close_line = doc.line_at(formula.close.start);
                let (first_body_line, last_body_line, empty_placeholder, copy_range) =
                    if open_line == close_line {
                        (
                            open_line,
                            open_line,
                            false,
                            super::math_edit::math_copy_range(doc, &formula),
                        )
                    } else if formula.content.is_empty() {
                        (
                            close_line,
                            close_line,
                            true,
                            formula.content.start..formula.content.start,
                        )
                    } else {
                        let first = doc.line_at(formula.content.start);
                        let last = close_line.saturating_sub(1).max(first);
                        (
                            first,
                            last,
                            false,
                            super::math_edit::math_copy_range(doc, &formula),
                        )
                    };
                let total_lines = last_body_line.saturating_sub(first_body_line) + 1;
                Some(SourceCardSpec {
                    block_start: formula.range.start,
                    chunk_key: formula.range.start,
                    first_body_line,
                    last_body_line,
                    block_first_body_line: first_body_line,
                    total_lines,
                    empty_placeholder,
                    show_top: true,
                    show_bottom: true,
                    fenced: true,
                    label: Some(SourceLabel::ReadOnly("LaTeX")),
                    copy_range,
                    show_line_numbers: true,
                    wrap_lines: self.markdown_settings.code_line_wrapping,
                    highlight: SourceCardHighlight::Plain,
                })
            }
            RevealKind::Html => {
                let html = self
                    .html_block_by_start(wrap.start)
                    .or_else(|| self.html_block_at(wrap.start))?;
                let first_line = doc.line_at(html.range.start);
                let last_line =
                    doc.line_at(html.range.end.saturating_sub(1).max(html.range.start));
                let total_lines = last_line.saturating_sub(first_line) + 1;
                Some(SourceCardSpec {
                    block_start: html.range.start,
                    chunk_key: html.range.start,
                    first_body_line: first_line,
                    last_body_line: last_line,
                    block_first_body_line: first_line,
                    total_lines,
                    empty_placeholder: false,
                    show_top: true,
                    show_bottom: true,
                    fenced: true,
                    label: Some(SourceLabel::ReadOnly("HTML")),
                    copy_range: html.range.clone(),
                    show_line_numbers: true,
                    wrap_lines: self.markdown_settings.code_line_wrapping,
                    highlight: SourceCardHighlight::HtmlBlock(html.range.start),
                })
            }
            RevealKind::Picture => None,
        }
    }

    /// 统一源码卡片容器：独占外边框、圆角、上下留白、单一 hover、右上角工具条、行号列与块级横向滚动。
    /// 列表缩进、安全列宽与首行列表标记已由外层 `wrap_block_in_list_slot` 统一承担；
    /// 当 `allow_outer_bleed == false`（位于列表或引用容器内）时禁止负向水平外扩，保证卡片严格约束在 `[0, width]`。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_source_card(
        &self,
        spec: SourceCardSpec,
        width: Pixels,
        allow_outer_bleed: bool,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let rows = self.editor.view_rows();
        let card_width = width.max(px(80.));
        let (pad_outer_px, inner_pad_r_px) = code_card_horizontal_padding(allow_outer_bleed);
        let pad_outer = px(pad_outer_px);
        let inner_pad_r = px(inner_pad_r_px);

        let gutter_w = if spec.show_line_numbers {
            px(layout::code_gutter_width(spec.total_lines))
        } else {
            px(0.)
        };
        let show_divider = gutter_w > px(0.);
        let code_pad_l = if show_divider { px(0.) } else { px(14.) };
        let text_width = (card_width - gutter_w - code_pad_l - inner_pad_r).max(px(1.));
        let no_wrap = !spec.wrap_lines;
        let pad_top = if spec.show_top {
            px(metrics::CODE_PAD_TOP)
        } else {
            px(0.)
        };
        let pad_bottom = if spec.show_bottom {
            px(if spec.fenced {
                metrics::CODE_PAD_BOTTOM
            } else {
                10.
            })
        } else {
            px(0.)
        };

        let mut built_lines = Vec::new();
        let mut max_natural_w = 0.0_f32;
        let mut active_caret_x: Option<f32> = None;

        if spec.empty_placeholder {
            let line = spec.first_body_line;
            let row = rows.first(line);
            let ctx = CodeLineContext {
                line_number: spec.show_line_numbers.then_some(1),
                no_wrap,
                empty_placeholder: true,
                highlight: spec.highlight,
            };
            let built =
                self.build_code_line_row(row, line, ctx, text_width, theme, measure_only, window);
            max_natural_w = max_natural_w.max(built.natural_w);
            if let Some(cx_pos) = built.active_caret_x {
                active_caret_x = Some(cx_pos);
            }
            built_lines.push(built);
        } else {
            for line in spec.first_body_line..=spec.last_body_line {
                let first_row = rows.first(line);
                let end_row = rows.first(line + 1);
                for row in first_row..end_row {
                    let line_number = (spec.show_line_numbers && row == first_row)
                        .then(|| line.saturating_sub(spec.block_first_body_line) + 1);
                    let ctx = CodeLineContext {
                        line_number,
                        no_wrap,
                        empty_placeholder: false,
                        highlight: spec.highlight,
                    };
                    let built = self.build_code_line_row(
                        row,
                        line,
                        ctx,
                        text_width,
                        theme,
                        measure_only,
                        window,
                    );
                    max_natural_w = max_natural_w.max(built.natural_w);
                    if let Some(cx_pos) = built.active_caret_x {
                        active_caret_x = Some(cx_pos);
                    }
                    built_lines.push(built);
                }
            }
        }

        let vp_w = f32::from(text_width).max(1.0);
        let (scroll_x, content_w, max_scroll) = if no_wrap {
            let block_start = spec.block_start;
            let content_w = {
                let mut map = self.code_scroll.content_w.borrow_mut();
                if spec.show_top && spec.show_bottom {
                    let w = max_natural_w.max(vp_w);
                    map.insert(block_start, w);
                    w
                } else {
                    let cur = map.entry(block_start).or_insert(vp_w);
                    if max_natural_w > *cur {
                        *cur = max_natural_w;
                    }
                    (*cur).max(vp_w)
                }
            };
            self.code_scroll.viewport_w.borrow_mut().insert(block_start, vp_w);
            let max_scroll = (content_w - vp_w).max(0.0);
            let mut sx = self
                .code_scroll
                .scroll_x
                .borrow()
                .get(&block_start)
                .copied()
                .unwrap_or(0.0)
                .clamp(0.0, max_scroll);
            if let Some(cx_pos) = active_caret_x {
                if cx_pos < sx + 12.0 {
                    sx = (cx_pos - 24.0).clamp(0.0, max_scroll);
                } else if cx_pos > sx + vp_w - 24.0 {
                    sx = (cx_pos - vp_w + 36.0).clamp(0.0, max_scroll);
                }
                self.code_scroll.scroll_x.borrow_mut().insert(block_start, sx);
            }
            (sx, content_w, max_scroll)
        } else {
            (0.0, vp_w, 0.0)
        };

        let mut gutter_cells = Vec::with_capacity(if show_divider { built_lines.len() } else { 0 });
        let mut text_rows = Vec::with_capacity(built_lines.len());
        for built in built_lines {
            if show_divider {
                gutter_cells.push(
                    div()
                        .w(gutter_w)
                        .h(built.row_height)
                        .flex()
                        .items_start()
                        .justify_end()
                        .pr(px(16.))
                        .child(
                            div()
                                .h(built.line_height)
                                .flex()
                                .items_center()
                                .text_size(px(11.5))
                                .font_family(theme.mono())
                                .text_color(fade(theme.text.muted, 0.7))
                                .when_some(built.line_number, |el, num| el.child(num.to_string())),
                        ),
                );
            }
            text_rows.push(built.text_el);
        }

        let left_col: AnyElement = if show_divider {
            div()
                .w(gutter_w)
                .flex_shrink_0()
                .flex()
                .flex_col()
                .children(gutter_cells)
                .into_any_element()
        } else {
            div().w(code_pad_l).flex_shrink_0().into_any_element()
        };

        let right_col: AnyElement = if no_wrap {
            let wheel_owner = entity.clone();
            let block_start = spec.block_start;
            div()
                .id(("code-vp", spec.chunk_key))
                .w(text_width)
                .overflow_hidden()
                .on_scroll_wheel(move |event: &ScrollWheelEvent, _, cx| {
                    let delta_px = event.delta.pixel_delta(px(24.));
                    let dx = f32::from(delta_px.x);
                    let dy = f32::from(delta_px.y);
                    let horiz = if dx.abs() > 0.01 {
                        -dx
                    } else if event.modifiers.shift && dy.abs() > 0.01 {
                        -dy
                    } else {
                        0.0
                    };
                    if horiz.abs() > 0.01 {
                        cx.stop_propagation();
                        wheel_owner.update(cx, |this, cx| {
                            let cw = this
                                .code_scroll
                                .content_w
                                .borrow()
                                .get(&block_start)
                                .copied()
                                .unwrap_or(0.0);
                            let vw = this
                                .code_scroll
                                .viewport_w
                                .borrow()
                                .get(&block_start)
                                .copied()
                                .unwrap_or(0.0);
                            let limit = (cw - vw).max(0.0);
                            if limit > 0.5 {
                                let mut map = this.code_scroll.scroll_x.borrow_mut();
                                let cur = map.get(&block_start).copied().unwrap_or(0.0);
                                let next = (cur + horiz).clamp(0.0, limit);
                                if (next - cur).abs() > 0.1 {
                                    map.insert(block_start, next);
                                    cx.notify();
                                }
                            }
                        });
                    }
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w(px(content_w))
                        .ml(px(-scroll_x))
                        .children(text_rows),
                )
                .into_any_element()
        } else {
            div()
                .w(text_width)
                .flex()
                .flex_col()
                .children(text_rows)
                .into_any_element()
        };

        let hover_key: SharedString = format!("code:{}", spec.block_start).into();
        let hovered = self.hover.is_hovered(&hover_key);
        let is_copied = self.code_block.is_copied(spec.block_start);
        let toolbar_visible =
            hovered || is_copied || self.code_block.is_editing_block(spec.block_start);
        let show_top = spec.show_top;
        let show_bottom = spec.show_bottom;
        let show_h_thumb = no_wrap && show_bottom && max_scroll > 0.5;
        let thumb_left_off = f32::from(gutter_w + code_pad_l);

        let card_bg = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let mut radii = Corners::<Pixels>::default();
                if show_top {
                    radii.top_left = px(8.);
                    radii.top_right = px(8.);
                }
                if show_bottom {
                    radii.bottom_left = px(8.);
                    radii.bottom_right = px(8.);
                }
                let card = Bounds::new(
                    point(bounds.left() - pad_outer, bounds.top()),
                    size(bounds.size.width + pad_outer * 2., bounds.size.height),
                );
                window.paint_quad(quad(
                    card,
                    radii,
                    theme.surfaces.code_bg,
                    Edges {
                        top: if show_top { px(1.) } else { px(0.) },
                        right: px(1.),
                        bottom: if show_bottom { px(1.) } else { px(0.) },
                        left: px(1.),
                    },
                    theme.borders.subtle,
                    BorderStyle::default(),
                ));
                if show_divider {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left() + gutter_w - px(8.), bounds.top()),
                            size(px(1.), bounds.size.height),
                        ),
                        theme.borders.subtle,
                    ));
                }
                if show_h_thumb && content_w > vp_w {
                    let ratio = (vp_w / content_w).clamp(0.08, 1.0);
                    let thumb_w = (vp_w * ratio).max(24.0).min(vp_w);
                    let track = (vp_w - thumb_w).max(0.0);
                    let thumb_x = if max_scroll > 0.0 {
                        (scroll_x / max_scroll).clamp(0.0, 1.0) * track
                    } else {
                        0.0
                    };
                    window.paint_quad(quad(
                        Bounds::new(
                            point(
                                bounds.left() + px(thumb_left_off + thumb_x),
                                bounds.bottom() - px(4.),
                            ),
                            size(px(thumb_w), px(3.)),
                        ),
                        Corners::all(px(1.5)),
                        fade(theme.text.muted, 0.35),
                        Edges::default(),
                        transparent_black(),
                        BorderStyle::default(),
                    ));
                }
            },
        )
        .absolute()
        .inset_0();

        let hover_owner = entity.clone();
        let hover_key_evt = hover_key;
        let hover_member = spec.chunk_key;
        let hover_hit = div()
            .id(("code-hit", spec.chunk_key))
            .absolute()
            .top_0()
            .bottom_0()
            .left(-pad_outer)
            .right(-pad_outer)
            .on_hover(move |&is_hovered, _, cx| {
                hover_owner.update(cx, |this, cx| {
                    this.set_hover_member(hover_key_evt.clone(), hover_member, is_hovered, cx);
                });
            });

        let mut card = div()
            .id(("code-card", spec.chunk_key))
            .relative()
            .w(card_width)
            .pt(pad_top)
            .pb(pad_bottom)
            .child(card_bg)
            .child(hover_hit)
            .child(
                div()
                    .flex()
                    .items_start()
                    .w_full()
                    .child(left_col)
                    .child(right_col),
            );

        if show_top {
            let label = match &spec.label {
                Some(SourceLabel::Editable {
                    language,
                    info_span,
                }) => Some(code_block::render_lang_control(
                    self,
                    spec.block_start,
                    info_span.clone(),
                    language.as_deref(),
                    toolbar_visible,
                    entity,
                    cx,
                )),
                Some(SourceLabel::ReadOnly(name)) => Some(
                    code_block::render_readonly_lang_label(
                        name,
                        toolbar_visible,
                        code_block::ToolbarSurface::InlineCard,
                        theme,
                    ),
                ),
                None => None,
            };
            let owner = entity.clone();
            let copy_range = spec.copy_range.clone();
            let block_start = spec.block_start;
            let toolbar = code_block::render_block_toolbar(
                block_start,
                code_block::ToolbarScope::Card,
                label,
                is_copied,
                toolbar_visible,
                code_block::ToolbarSurface::InlineCard,
                None,
                move |_, _, cx| {
                    let text = copy_range.clone();
                    owner.update(cx, |this, cx| {
                        if this
                            .math_by_start(block_start)
                            .is_some_and(|formula| formula.kind == pumice_core::MathKind::Display)
                        {
                            this.copy_math_source(block_start, cx);
                        } else {
                            code_block::copy_code_block(this, block_start, text, cx);
                        }
                    });
                },
            );
            card = card.child(
                div()
                    .absolute()
                    .right(inner_pad_r)
                    .top(px(5.))
                    .child(toolbar),
            );
        }

        card.into_any_element()
    }
}

impl EditorView {

    fn is_mermaid_top_block(&self, node: &TopBlock) -> bool {
        let (doc, _) = self.editor.view();
        self.editor
            .view_syntax()
            .and_then(|m| {
                m.code_block_at(node.range.start)
                    .or_else(|| m.code_block_at(doc.line_end(node.first_line)))
            })
            .is_some_and(|block| self.is_mermaid_code_block_enabled(block))
    }

    fn is_math_top_block(&self, node: &TopBlock) -> bool {
        let (doc, _) = self.editor.view();
        self.editor
            .view_syntax()
            .and_then(|m| {
                m.code_block_at(node.range.start)
                    .or_else(|| m.code_block_at(doc.line_end(node.first_line)))
            })
            .is_some_and(|block| block.is_math_fence_with(self.markdown_options.code_block_math))
    }

    /// 独立渲染 Mermaid 顶层块，避免增大递归 `render_block` 的调试栈帧。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_mermaid_block(
        &self,
        node: &TopBlock,
        ctx: BlockRenderCtx,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let width = ctx.width;
        let (doc, _) = self.editor.view();
        let block = self
            .editor
            .view_syntax()
            .and_then(|m| {
                m.code_block_at(node.range.start)
                    .or_else(|| m.code_block_at(doc.line_end(node.first_line)))
            })
            .unwrap();
        let editing = self.editing_diagram(block, self.is_edit_focused(window));
        let reveal = self.source_reveal_snapshot(RevealKind::Mermaid, block.range.start, editing);
        let scale_factor = window.scale_factor() * self.scale.zoom_scale;
        let Some(snap) = reveal else {
            return self.render_mermaid_card(
                block,
                width,
                theme,
                entity,
                measure_only,
                scale_factor,
            );
        };
        let fallback_height = self.estimate_mermaid_source_height(block, f32::from(width));
        let preview = self.render_mermaid_live_preview(
            block,
            width,
            theme,
            entity,
            measure_only,
            scale_factor,
            snap.progress,
            !snap.target_open,
        );
        self.render_revealed_block(
            node,
            ctx,
            theme,
            entity,
            measure_only,
            window,
            cx,
            RevealWrap {
                kind: RevealKind::Mermaid,
                start: block.range.start,
                snap,
                fallback_height,
            },
            preview,
        )
    }

    /// 独立渲染原始 HTML / 多媒体块：非编辑态直接渲染卡片，编辑态上方展开 HTML 源码、下方实时渲染。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_html_top_block(
        &self,
        node: &TopBlock,
        ctx: BlockRenderCtx,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let width = ctx.width;
        let block = self
            .html_block_by_start(node.range.start)
            .or_else(|| self.html_block_at(node.range.start))?;
        let focused = self.is_edit_focused(window);
        let editing = self.editing_html(block, focused);
        let sel_color = self.selection_paint_color(&theme, window);
        let reveal = self.source_reveal_snapshot(RevealKind::Html, block.range.start, editing);
        let Some(snap) = reveal else {
            return Some(self.render_html_card(
                block,
                width,
                theme,
                entity,
                measure_only,
                sel_color,
                cx,
            ));
        };
        let fallback_height = self.estimate_html_source_height(block, f32::from(width));
        let preview = self.render_html_live_preview(
            block,
            width,
            theme,
            entity,
            measure_only,
            sel_color,
            snap.progress,
            !snap.target_open,
            cx,
        );
        Some(self.render_revealed_block(
            node,
            ctx,
            theme,
            entity,
            measure_only,
            window,
            cx,
            RevealWrap {
                kind: RevealKind::Html,
                start: block.range.start,
                snap,
                fallback_height,
            },
            preview,
        ))
    }

    /// 独立渲染块级图片顶层块：折叠态跳过源码排版并直接渲染居中预览，展开/收起态复用 `SourceRevealAnimator`
    /// 的 220ms 高度+透明度缓动裁切，同时把图片预览固定在下方单一位置不跨分片搬迁。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_image_top_block(
        &self,
        node: &TopBlock,
        ctx: BlockRenderCtx,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let syntax = self.editor.view_syntax()?;
        let (doc, _) = self.editor.view();
        let rows = self.editor.view_rows();
        let line = node.first_line;
        let line_start = doc.line_start(line);
        let line_end = doc.line_end(line);
        let picture = syntax.pictures_in(line_start..line_end).find(|p| p.block)?;
        let line_text = doc.slice(line_start..line_end);
        let item_depth = syntax.item_depth_on_line(line_start, &line_text);
        let effective_depth = item_depth.saturating_sub(ctx.consumed_list_depth);
        let (indent_px, preview_w_px) =
            layout::list_slot_widths(f32::from(ctx.width), effective_depth, self.scale);
        let indent = px(indent_px);
        let preview_w = px(preview_w_px);
        let start = picture.range.start;

        let focused = self.is_edit_focused(window);
        let editing_focus = !self.readonly && (focused || self.picture.lightbox.is_some());
        let reveal_ctx = self.reveal_context(syntax, editing_focus);
        let revealed =
            super::reveal::is_picture_revealed(&reveal_ctx, self.active_reveal_freeze(), picture);
        let snap = self.source_reveal_snapshot(RevealKind::Picture, start, revealed);

        let preview = super::picture::render_block_picture_preview(
            self,
            picture,
            preview_w,
            theme,
            entity,
            measure_only,
            cx,
        );
        let Some(snap) = snap else {
            return Some(
                div()
                    .flex()
                    .flex_col()
                    .w(ctx.width)
                    .pl(indent)
                    .child(preview)
                    .into_any_element(),
            );
        };

        let visible_rows = rows.row(doc, node.range.start)
            ..rows.row(doc, node.range.end.saturating_sub(1).max(node.range.start)) + 1;
        let mut source_col = div()
            .relative()
            .flex()
            .flex_col()
            .w(ctx.width)
            .flex_shrink_0();
        for row in rows.first(line).max(visible_rows.start)
            ..rows.first(line + 1).min(visible_rows.end)
        {
            source_col = source_col.child(self.editor_row_for_block_image_source(
                row,
                ctx.width,
                ctx.consumed_list_depth,
                start,
                theme,
                entity,
                measure_only,
                window,
                cx,
            ));
        }
        if !measure_only {
            let reveals = self.source_reveals.clone();
            source_col = source_col.child(
                canvas(
                    move |bounds, _, _| {
                        reveals.borrow_mut().record_height(
                            RevealKind::Picture,
                            start,
                            f32::from(bounds.size.height),
                        );
                    },
                    |_, (), _, _| (),
                )
                .absolute()
                .inset_0(),
            );
        }

        let fallback_h = self.estimate_picture_source_height(picture, preview_w_px);
        let mut body = div().flex().flex_col().w(ctx.width);
        if snap.running {
            let full_h = snap.measured_height.unwrap_or(fallback_h);
            let visible_h = (full_h * snap.progress).max(0.0);
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .w(ctx.width)
                    .h(px(visible_h))
                    .overflow_hidden()
                    .opacity(snap.progress)
                    .child(source_col),
            );
        } else {
            body = body.child(source_col);
        }
        Some(
            body.child(
                div()
                    .w_full()
                    .pl(indent)
                    .pt(px(4.0 * snap.progress))
                    .child(preview),
            )
            .into_any_element(),
        )
    }

    /// 独立渲染块级公式顶层块，避免增大递归 `render_block` 的调试栈帧。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_math_top_block(
        &self,
        node: &TopBlock,
        ctx: BlockRenderCtx,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let rendered = self.render_math_block(
            self.display_math_block_start(node),
            ctx.width,
            theme,
            entity,
            measure_only,
            window,
        )?;
        match rendered {
            MathBlockRender::Block(el) => Some(el),
            MathBlockRender::LivePreview { el, wrap } => Some(self.render_revealed_block(
                node,
                ctx,
                theme,
                entity,
                measure_only,
                window,
                cx,
                wrap,
                el,
            )),
        }
    }

    /// 组装带展开/收起动画裁切的统一源码卡片与下方实时预览区（独立栈帧，不参与 `render_block` 递归）。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_revealed_block(
        &self,
        node: &TopBlock,
        ctx: BlockRenderCtx,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
        wrap: RevealWrap,
        preview: AnyElement,
    ) -> AnyElement {
        let width = ctx.width;
        let mut source_col = div()
            .relative()
            .flex()
            .flex_col()
            .w(width)
            .flex_shrink_0();
        if let Some(spec) = self.build_reveal_card_spec(node, &wrap) {
            source_col = source_col.child(self.render_source_card(
                spec,
                width,
                ctx.allow_outer_bleed,
                theme,
                entity,
                measure_only,
                window,
                cx,
            ));
        }
        if !measure_only {
            let reveals = self.source_reveals.clone();
            let kind = wrap.kind;
            let start = wrap.start;
            source_col = source_col.child(
                canvas(
                    move |bounds, _, _| {
                        reveals
                            .borrow_mut()
                            .record_height(kind, start, f32::from(bounds.size.height));
                    },
                    |_, (), _, _| (),
                )
                .absolute()
                .inset_0(),
            );
        }
        let mut body = div().flex().flex_col().w(width);
        if wrap.snap.running {
            let full_h = wrap.snap.measured_height.unwrap_or(wrap.fallback_height);
            let visible_h = (full_h * wrap.snap.progress).max(0.0);
            let (pad_outer_px, _) = code_card_horizontal_padding(ctx.allow_outer_bleed);
            let pad = px(pad_outer_px);
            // 仅在允许水平外扩的顶层块中向外延伸裁切框；列表与引用容器内保持 0 偏移，杜绝越界侵占左侧标记槽。
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .w(width + pad * 2.)
                    .ml(-pad)
                    .px(pad)
                    .h(px(visible_h))
                    .overflow_hidden()
                    .opacity(wrap.snap.progress)
                    .child(source_col),
            );
        } else {
            body = body.child(source_col);
        }
        body.child(preview).into_any_element()
    }

    /// 块级公式渲染：折叠态图片/状态/占位，或编辑态源码面板下方的无外壳实时预览。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_math_block(
        &self,
        start: usize,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
    ) -> Option<MathBlockRender> {
        use super::math_edit::{
            MATH_TAG_GAP, MATH_TAG_RIGHT_PAD, formula_display_height, math_message, preview_image,
            preview_tag_image,
        };
        let formula = self.math_by_start(start)?;
        if !measure_only {
            self.math.renderer.set_scale_factor(window.scale_factor());
        }
        let editing = self.editing_math(&formula, self.is_edit_focused(window));
        let start = formula.range.start;
        let reveal = self.source_reveal_snapshot(RevealKind::Math, start, editing);
        let key = self.math_key(
            &formula,
            px(self.scale.body_size() * metrics::MATH_DISPLAY_SCALE),
            theme.dark,
        );
        let result = self.math.renderer.get(&key, !measure_only, editing);
        let Some(snap) = reveal else {
            let body = div().flex().flex_col().w(width);
            match result {
                Some(Ok(image)) if image.empty_macro => {
                    let status = render_math_status_inner(
                        start,
                        width,
                        math_message("宏定义", theme, false).into_any_element(),
                        entity,
                    );
                    return Some(MathBlockRender::Block(
                        body.child(self.wrap_math_preview_toolbar(
                            start, width, false, theme, entity, status,
                        ))
                        .into_any_element(),
                    ));
                }
                Some(Ok(image)) => {
                    let range = formula.range.clone();
                    let selection = self.editor.selection;
                    let focus = self.editor.focus.clone();
                    let preserve_sel = self.preserve_active_selection;
                    let focused_hit = self
                        .editor
                        .current_hit()
                        .is_some_and(|hit| hit.start < range.end && range.start < hit.end);
                    let layouts = self.editor.layouts.clone();
                    let row_h = formula_display_height(&image);
                    let body_h = image.ascent + image.descent;
                    let el = if let Some(tag) = image.tag_image.clone() {
                        let max_ascent = image.ascent.max(tag.ascent);
                        let body_y = max_ascent - image.ascent;
                        let tag_y = max_ascent - tag.ascent;
                        let tag_h = tag.ascent + tag.descent;
                        let tag_slot = tag.width + px(MATH_TAG_GAP + MATH_TAG_RIGHT_PAD);
                        if image.width + tag_slot * 2. <= width {
                            // 宽裕宽度：公式按整行全宽居中，编号贴右对齐（对齐 Typora）。
                            let draw_image = image.clone();
                            let body_x = (width - draw_image.width) / 2.;
                            let tag_x = width - tag.width - px(MATH_TAG_RIGHT_PAD);
                            canvas(
                                |bounds, _, _| bounds,
                                move |bounds, _, window, _| {
                                    let body_bounds = Bounds::new(
                                        point(bounds.left() + body_x, bounds.top() + body_y),
                                        size(draw_image.width, body_h),
                                    );
                                    let shape = super::projection::display_formula_shape(
                                        range.clone(),
                                        draw_image.clone(),
                                    );
                                    let sel_color = super::resolve_selection_color(
                                        focus.is_focused(window),
                                        preserve_sel,
                                        &theme,
                                    );
                                    let geometry = super::geometry::Geometry {
                                        bounds: body_bounds,
                                        shape,
                                        line_height: body_h,
                                        selection: sel_color,
                                    };
                                    if focused_hit {
                                        window.paint_quad(fill(body_bounds, theme.markdown.mark_bg));
                                    }
                                    geometry.paint_selection(selection, window);
                                    let _ = window.paint_image(
                                        body_bounds,
                                        Corners::default(),
                                        draw_image.image.clone(),
                                        0,
                                        false,
                                    );
                                    let tag_bounds = Bounds::new(
                                        point(bounds.left() + tag_x, bounds.top() + tag_y),
                                        size(tag.width, tag_h),
                                    );
                                    let _ = window.paint_image(
                                        tag_bounds,
                                        Corners::default(),
                                        tag.image.clone(),
                                        0,
                                        false,
                                    );
                                    layouts.borrow_mut().insert(start, geometry);
                                },
                            )
                            .w(width)
                            .h(row_h)
                            .into_any_element()
                        } else {
                            // 窄窗口：左侧公式可横向滚动，右侧编号固定不重叠。
                            let avail_body = (width - tag_slot).max(px(40.));
                            let draw_image = image.clone();
                            let w = draw_image.width.max(avail_body);
                            let x = (w - draw_image.width) / 2.;
                            let body_canvas = canvas(
                                |bounds, _, _| bounds,
                                move |bounds, _, window, _| {
                                    let body_bounds = Bounds::new(
                                        point(bounds.left() + x, bounds.top() + body_y),
                                        size(draw_image.width, body_h),
                                    );
                                    let shape = super::projection::display_formula_shape(
                                        range.clone(),
                                        draw_image.clone(),
                                    );
                                    let sel_color = super::resolve_selection_color(
                                        focus.is_focused(window),
                                        preserve_sel,
                                        &theme,
                                    );
                                    let geometry = super::geometry::Geometry {
                                        bounds: body_bounds,
                                        shape,
                                        line_height: body_h,
                                        selection: sel_color,
                                    };
                                    if focused_hit {
                                        window.paint_quad(fill(body_bounds, theme.markdown.mark_bg));
                                    }
                                    geometry.paint_selection(selection, window);
                                    let _ = window.paint_image(
                                        body_bounds,
                                        Corners::default(),
                                        draw_image.image.clone(),
                                        0,
                                        false,
                                    );
                                    layouts.borrow_mut().insert(start, geometry);
                                },
                            )
                            .w(w)
                            .h(row_h);
                            div()
                                .w(width)
                                .h(row_h)
                                .flex()
                                .items_start()
                                .child(
                                    div()
                                        .id(("math-block", start))
                                        .flex_1()
                                        .min_w(px(0.))
                                        .overflow_x_scroll()
                                        .child(body_canvas),
                                )
                                .child(
                                    div()
                                        .ml(px(MATH_TAG_GAP))
                                        .pr(px(MATH_TAG_RIGHT_PAD))
                                        .flex_shrink_0()
                                        .child(preview_tag_image(tag, row_h, tag_y)),
                                )
                                .into_any_element()
                        }
                    } else {
                        let draw_image = image.clone();
                        let w = image.width.max(width);
                        let x = (w - image.width) / 2.;
                        let content = canvas(
                            |bounds, _, _| bounds,
                            move |bounds, _, window, _| {
                                let bounds = Bounds::new(
                                    point(bounds.left() + x, bounds.top()),
                                    size(draw_image.width, body_h),
                                );
                                let shape = super::projection::display_formula_shape(
                                    range.clone(),
                                    draw_image.clone(),
                                );
                                let sel_color = super::resolve_selection_color(
                                    focus.is_focused(window),
                                    preserve_sel,
                                    &theme,
                                );
                                let geometry = super::geometry::Geometry {
                                    bounds,
                                    shape,
                                    line_height: body_h,
                                    selection: sel_color,
                                };
                                if focused_hit {
                                    window.paint_quad(fill(bounds, theme.markdown.mark_bg));
                                }
                                geometry.paint_selection(selection, window);
                                let _ = window.paint_image(
                                    bounds,
                                    Corners::default(),
                                    draw_image.image.clone(),
                                    0,
                                    false,
                                );
                                layouts.borrow_mut().insert(start, geometry);
                            },
                        )
                        .w(w)
                        .h(body_h);
                        div()
                            .id(("math-block", start))
                            .w(width)
                            .overflow_x_scroll()
                            .child(content)
                            .into_any_element()
                    };
                    return Some(MathBlockRender::Block(
                        body.child(self.wrap_math_preview_toolbar(
                            start, width, true, theme, entity, el,
                        ))
                        .into_any_element(),
                    ));
                }
                Some(Err(message)) => {
                    let status = render_math_status_inner(
                        start,
                        width,
                        math_message(message, theme, true).into_any_element(),
                        entity,
                    );
                    return Some(MathBlockRender::Block(
                        body.child(self.wrap_math_preview_toolbar(
                            start, width, false, theme, entity, status,
                        ))
                        .into_any_element(),
                    ));
                }
                None => {
                    if key.tex.trim().is_empty() {
                        return Some(MathBlockRender::Block(
                            body.child(render_math_status_inner(
                                start,
                                width,
                                math_message("空公式块", theme, false).into_any_element(),
                                entity,
                            ))
                            .into_any_element(),
                        ));
                    }
                    // 首次渲染进行中：不显示等待文案，保留估算高度的空白占位避免下方内容跳动。
                    let hint_h = self
                        .math
                        .renderer
                        .size_hint(&key)
                        .map_or(px(42.0), |(_, h)| px(h));
                    return Some(MathBlockRender::Block(render_math_placeholder(
                        body,
                        start,
                        width,
                        hint_h,
                        entity,
                    )));
                }
            }
        };
        // 编辑态：源码面板下方为无外壳实时预览（保底 last_good、错误 350ms 宽限、空白占位）。
        let empty_source = key.tex.trim().is_empty();
        let (mut last_good, mut error) = if empty_source {
            if !measure_only {
                self.math.previews.borrow_mut().remove(&start);
            }
            (None, None)
        } else {
            self.math_preview_state(start, &key, result.as_ref(), measure_only)
        };
        if let Some(Ok(image)) = &result {
            last_good = Some(image.clone());
            error = None;
        }
        let mut children: Vec<AnyElement> = Vec::new();
        if let Some(image) = last_good {
            if image.empty_macro {
                children.push(math_message("宏定义", theme, false).into_any_element());
            } else {
                let avail = width.max(px(1.));
                if let Some(tag) = image.tag_image.clone() {
                    let row_h = formula_display_height(&image);
                    let max_ascent = image.ascent.max(tag.ascent);
                    let body_y = max_ascent - image.ascent;
                    let tag_y = max_ascent - tag.ascent;
                    let tag_slot = tag.width + px(MATH_TAG_GAP + MATH_TAG_RIGHT_PAD);
                    if image.width + tag_slot * 2. <= avail {
                        let body_el = preview_image(image, avail, false);
                        let tag_el = preview_tag_image(tag, row_h, tag_y);
                        children.push(
                            div()
                                .relative()
                                .w(avail)
                                .h(row_h)
                                .flex()
                                .justify_center()
                                .child(div().pt(body_y).child(body_el))
                                .child(
                                    div()
                                        .absolute()
                                        .top(px(0.))
                                        .right(px(MATH_TAG_RIGHT_PAD))
                                        .child(tag_el),
                                )
                                .into_any_element(),
                        );
                    } else {
                        let avail_body = (avail - tag_slot).max(px(40.));
                        let image_width = image.width;
                        let body_el = preview_image(image, avail_body, false);
                        let tag_el = preview_tag_image(tag, row_h, tag_y);
                        children.push(
                            div()
                                .w(avail)
                                .h(row_h)
                                .flex()
                                .items_start()
                                .child(
                                    div()
                                        .id(("math-preview-content", start))
                                        .flex_1()
                                        .min_w(px(0.))
                                        .overflow_x_scroll()
                                        .child(
                                            div()
                                                .w(image_width.max(avail_body))
                                                .pt(body_y)
                                                .flex()
                                                .justify_center()
                                                .child(body_el),
                                        ),
                                )
                                .child(
                                    div()
                                        .ml(px(MATH_TAG_GAP))
                                        .pr(px(MATH_TAG_RIGHT_PAD))
                                        .flex_shrink_0()
                                        .child(tag_el),
                                )
                                .into_any_element(),
                        );
                    }
                } else {
                    let image_width = image.width;
                    children.push(
                        div()
                            .id(("math-preview-content", start))
                            .w_full()
                            .overflow_x_scroll()
                            .child(
                                div()
                                    .w(image_width.max(avail))
                                    .flex()
                                    .justify_center()
                                    .child(preview_image(image, avail, false)),
                            )
                            .into_any_element(),
                    );
                }
            }
        }
        if let Some(error) = error {
            children.push(math_message(error, theme, true).into_any_element());
        }
        if children.is_empty() {
            if empty_source {
                children.push(math_message("空公式块", theme, false).into_any_element());
            } else {
                let h = self.math_placeholder_height(&key);
                children.push(div().w_full().h(h).into_any_element());
            }
        }
        let content = if children.len() == 1 {
            children.pop().unwrap()
        } else {
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .children(children)
                .into_any_element()
        };
        let previewable = matches!(&result, Some(Ok(img)) if !img.empty_macro);
        let fallback_height = self.estimate_math_source_height(&formula, f32::from(width));
        let reopen_owner = (!snap.target_open).then(|| entity.clone());
        Some(MathBlockRender::LivePreview {
            el: self.render_math_live_preview(
                start,
                width,
                content,
                snap.progress,
                reopen_owner,
                !empty_source,
                previewable,
                theme,
                entity,
            ),
            wrap: RevealWrap {
                kind: RevealKind::Math,
                start,
                snap,
                fallback_height,
            },
        })
    }
}

/// 块级公式/Mermaid 源码展开/收起动画包裹参数。
struct RevealWrap {
    kind: RevealKind,
    start: usize,
    snap: RevealSnapshot,
    fallback_height: f32,
}

/// 块级公式的渲染输出：折叠态整块元素或编辑/动画态附加在源码面板下方的实时预览。
enum MathBlockRender {
    Block(AnyElement),
    LivePreview { el: AnyElement, wrap: RevealWrap },
}

/// 非编辑态公式首次渲染中的无文字空白占位，保持估算高度且可点击进入编辑。
fn render_math_placeholder(
    body: Div,
    start: usize,
    width: Pixels,
    height: Pixels,
    entity: &Entity<EditorView>,
) -> AnyElement {
    let owner = entity.clone();
    body.child(
        div()
            .id(("math-state", start))
            .w(width)
            .h(height)
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                owner.update(cx, |this, cx| this.open_math(start, window, cx));
            }),
    )
    .into_any_element()
}

/// 非编辑态公式未就绪/出错/为空时显示可点击的状态提示，禁止落入普通源码行渲染。
fn render_math_status_inner(
    start: usize,
    width: Pixels,
    message: AnyElement,
    entity: &Entity<EditorView>,
) -> AnyElement {
    let owner = entity.clone();
    div()
        .id(("math-state", start))
        .w(width)
        .py(px(6.))
        .flex()
        .justify_center()
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            owner.update(cx, |this, cx| this.open_math(start, window, cx));
        })
        .child(message)
        .into_any_element()
}

impl EditorView {
    /// 为预览容器附加悬停感知与右上角悬浮工具条槽位，统一折叠卡片与实时预览的交互接线。
    pub(super) fn attach_preview_hover_toolbar(
        &self,
        container: Stateful<Div>,
        hover_key: SharedString,
        entity: &Entity<Self>,
        toolbar: AnyElement,
    ) -> Stateful<Div> {
        let hover_owner = entity.clone();
        container
            .relative()
            .on_hover(move |&is_hovered, _, cx| {
                hover_owner.update(cx, |this, cx| {
                    this.set_hover(hover_key.clone(), is_hovered, cx);
                });
            })
            .child(code_block::floating_preview_toolbar_slot(toolbar))
    }

    /// 为折叠态块级公式包裹悬停感知与右上角统一悬浮工具条（不拦截本体鼠标按下以保留拖选）。
    fn wrap_math_preview_toolbar(
        &self,
        start: usize,
        width: Pixels,
        previewable: bool,
        theme: Theme,
        entity: &Entity<Self>,
        child: AnyElement,
    ) -> AnyElement {
        let toolbar = self.math_preview_toolbar(
            start,
            previewable,
            theme,
            entity,
            code_block::ToolbarScope::Card,
        );
        let right_owner = entity.clone();
        let container = div()
            .id(("math-card", start))
            .w(width)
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
            .child(child);
        self.attach_preview_hover_toolbar(
            container,
            format!("math:{start}").into(),
            entity,
            toolbar,
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use pumice_core::{AlertKind, TopBlockKind as K};

    use super::{BlockListLayout, block_list_layout, code_card_horizontal_padding, quote_list_depth};
    use crate::ui::theme::metrics;

    #[test]
    fn quote_uses_ancestor_list_depth_instead_of_first_line_child_depth() {
        let top = "> - item\n>\n> paragraph";
        let nested = "- outer\n  > - item\n  >\n  > paragraph";
        for (text, expected) in [(top, 0), (nested, 1)] {
            let md = pumice_core::Markdown::parse(text);
            let tree = pumice_core::blocks::BlockTree::build(text, &md);
            let mut nodes: Vec<_> = tree.items.iter().collect();
            let quote = loop {
                let node = nodes.pop().expect("块树应包含引用");
                if node.kind == K::Quote {
                    break node;
                }
                nodes.extend(node.children.iter());
            };
            assert_eq!(quote_list_depth(&md, quote, 0), expected);
        }
    }

    #[test]
    fn code_card_outer_bleed_disabled_in_list_and_quote_containers() {
        // 顶层源码卡片保留视觉微外扩。
        assert_eq!(
            code_card_horizontal_padding(true),
            (metrics::CODE_PAD_OUTER, 0.0)
        );
        // 列表或引用容器内禁止向左负向外扩（pad_outer == 0），并在右侧内部补偿等宽留白。
        let (pad_outer, inner_pad_r) = code_card_horizontal_padding(false);
        assert_eq!(pad_outer, 0.0);
        assert_eq!(inner_pad_r, metrics::CODE_PAD_OUTER);
    }

    #[test]
    fn block_list_layout_classifies_every_top_block_kind() {
        for kind in [
            K::List { ordered: false },
            K::List { ordered: true },
            K::ListChunk { ordered: false },
            K::ListItem { ordered: false },
            K::Paragraph,
            K::Empty,
        ] {
            assert_eq!(block_list_layout(kind), BlockListLayout::FlatTransparent);
        }
        for kind in [K::DetailsFooter, K::FrontMatter] {
            assert_eq!(block_list_layout(kind), BlockListLayout::ZeroOrDocRoot);
        }
        for kind in [
            K::Heading(1),
            K::Rule,
            K::FootnoteDef,
            K::LinkDef,
            K::ImageBlock,
        ] {
            assert_eq!(block_list_layout(kind), BlockListLayout::LineDelegated);
        }
        for kind in [
            K::Code,
            K::CodeChunk {
                first: true,
                last: false,
            },
            K::Math,
            K::Html,
            K::Quote,
            K::Alert(AlertKind::Note),
            K::QuoteChunk {
                alert: None,
                first: true,
            },
            K::Details,
            K::DetailsHeader,
            K::Toc,
            K::Table,
        ] {
            assert_eq!(block_list_layout(kind), BlockListLayout::BlockContainer);
        }
    }
}
