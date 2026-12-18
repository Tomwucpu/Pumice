//! 实时模式顶层块容器渲染（引用、警告块、折叠细节、目录、FrontMatter、脚注）。

use gpui::{prelude::*, *};
use pumice_core::{TopBlock, TopBlockKind as K};

use super::{
    EditorView, alert_meta,
    code_block,
    source_reveal::{RevealKind, RevealSnapshot},
};
use crate::ui::theme::{Theme, metrics};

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
        let (doc, _) = self.editor.view();
        let mut body = div().flex().flex_col().w(width);
        let mut code_hover: Option<(SharedString, usize)> = None;
        let mut first_content = node.first_line;
        let mut end_content = node.last_line + 1;
        match node.kind {
            K::DetailsFooter => return div().h_0().into_any_element(),
            K::Details | K::DetailsHeader => {
                let (_, summary) = doc.line(node.first_line + 1);
                let label = summary
                    .trim()
                    .trim_start_matches("<summary>")
                    .trim_end_matches("</summary>");
                let start = node.range.start;
                let expanded = self.editor.open_details.contains(&start);
                let owner = entity.clone();
                let toggle = div()
                    .id(("details", start))
                    .cursor_pointer()
                    .text_color(theme.text.primary)
                    .child(format!("{} {label}", if expanded { "▾" } else { "▸" }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        owner.update(cx, |ed, cx| {
                            if !ed.editor.open_details.remove(&start) {
                                ed.editor.open_details.insert(start);
                            }
                            ed.rebuild_block_tree_after_details(start, cx);
                            cx.notify();
                        });
                    });
                body = body.child(toggle);
                if node.kind == K::DetailsHeader || !expanded {
                    return body.pt(px(node.gap_before)).into_any_element();
                }
                first_content += 2;
                end_content -= 1;
            }
            K::Quote | K::Alert(_) | K::QuoteChunk { .. } => {
                let alert = match node.kind {
                    K::Alert(a) => Some(a),
                    K::QuoteChunk { alert, .. } => alert,
                    _ => None,
                };
                let color = match alert {
                    Some(a) => theme.markdown.alerts[alert_meta(a).2],
                    None => theme.borders.strong,
                };
                body = body.border_l(px(4.)).border_color(color).px(px(15.));
            }
            K::FootnoteDef => {
                body = body
                    .text_size(px(self.scale.footnote_size()))
                    .text_color(theme.text.secondary);
            }
            K::Code if self.is_mermaid_top_block(node) => {
                // 抽出独立函数避免增大递归的 `render_block` 栈帧（Windows 调试构建 1 MiB 栈限）。
                return self.render_mermaid_block(
                    node,
                    width,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                );
            }
            K::Code | K::CodeChunk => {
                if let Some(block) = self.editor.view_syntax().and_then(|m| {
                    m.code_block_at(node.range.start)
                        .or_else(|| m.code_block_at(doc.line_end(node.first_line)))
                }) {
                    let hover_key: SharedString = format!("code:{}", block.range.start).into();
                    let member = (1usize << (usize::BITS - 2)) | node.range.start;
                    code_hover = Some((hover_key, member));
                }
            }
            K::Toc => {
                let (_, sel) = self.editor.view();
                let editing_toc = self.editor.focus.is_focused(window)
                    && sel.range().is_empty()
                    && doc.line_at(sel.head) == node.first_line;
                if !editing_toc {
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
                            let item_id: SharedString =
                                format!("toc-{}-{offset}", node.range.start).into();
                            body = body.child(
                                div()
                                    .id(item_id)
                                    .pl(px((h.level.saturating_sub(1) as f32) * 14. * self.scale.text_scale))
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
                    first_content = end_content;
                }
            }
            K::FrontMatter => {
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
            }
            K::Math => {
                // 抽出独立函数避免增大递归的 `render_block` 栈帧（嵌套列表等深递归场景）。
                if let Some(el) = self.render_math_top_block(
                    node,
                    width,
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
                    width,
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
        let quoted = matches!(node.kind, K::Quote | K::Alert(_) | K::QuoteChunk { .. });
        let first_of_quote = matches!(
            node.kind,
            K::Quote | K::Alert(_) | K::QuoteChunk { first: true, .. }
        );
        let inner = if quoted {
            (width - px(34.)).max(px(80.))
        } else if node.kind == K::FrontMatter {
            (width - px(32. * self.scale.text_scale)).max(px(1.))
        } else {
            width
        };
        let (doc, selection) = self.editor.view();
        let quote_separator = |line: usize| {
            let (_, raw) = doc.line(line);
            raw.contains('>') && raw.chars().all(|c| c == '>' || c.is_whitespace())
        };
        let editing_line = doc.line_at(selection.head);
        let visible_rows = rows.row(doc, node.range.start)
            ..rows.row(doc, node.range.end.saturating_sub(1).max(node.range.start)) + 1;

        let mut next = first_content;
        for child in &node.children {
            for line in next..child.first_line {
                if quoted
                    && (!first_of_quote || line > node.first_line)
                    && line != editing_line
                    && quote_separator(line)
                {
                    continue;
                }
                for row in rows.first(line).max(visible_rows.start)
                    ..rows.first(line + 1).min(visible_rows.end)
                {
                    body = body.child(self.editor_row(
                        row,
                        inner,
                        theme,
                        entity,
                        measure_only,
                        window,
                        cx,
                    ));
                }
            }
            body = body.child(self.render_block(
                child,
                inner,
                theme,
                entity,
                measure_only,
                window,
                cx,
            ));
            next = next.max(child.last_line + 1);
        }

        for line in next..end_content {
            if quoted && line < node.last_line && line != editing_line && quote_separator(line) {
                continue;
            }
            if quoted && line > next && quote_separator(line - 1) {
                body = body.child(div().h(px(13.)));
            }
            for row in
                rows.first(line).max(visible_rows.start)..rows.first(line + 1).min(visible_rows.end)
            {
                body = body.child(self.editor_row(
                    row,
                    inner,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                ));
            }
        }

        if node.kind == K::FootnoteDef {
            let (_, line) = doc.line(node.first_line);
            if let Some((label, _)) = line.trim_start().split_once("]:")
                && let Some(syntax) = self.editor.view_syntax()
            {
                let reference = format!("{label}]");
                if let Some(span) = syntax.styles.iter().find(|s| {
                    s.style == pumice_core::Style::Footnote && doc.slice(s.range.clone()) == reference
                }) {
                    let owner = entity.clone();
                    let target = span.range.start;
                    body = body.child(
                        div()
                            .id(("footnote-return", node.range.start))
                            .text_color(theme.accent.primary)
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child("↩")
                            .on_click(move |_, win, cx| {
                                owner.update(cx, |ed, cx| ed.jump(target, win, cx));
                            }),
                    );
                }
            }
        }

        let body_el: AnyElement = if let Some((hover_key, member)) = code_hover {
            let hover_owner = entity.clone();
            let pad = px(metrics::CODE_PAD_OUTER);
            body.id(("code-block-hover", node.range.start))
                .relative()
                .on_hover(move |&is_hovered, _, cx| {
                    hover_owner.update(cx, |this, cx| {
                        this.set_hover_member(hover_key.clone(), member, is_hovered, cx);
                    });
                })
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(-pad)
                        .right(-pad),
                )
                .into_any_element()
        } else {
            body.into_any_element()
        };

        div()
            .flex()
            .pt(px(node.gap_before))
            .justify_center()
            .w_full()
            .child(body_el)
            .into_any_element()
    }

    fn is_mermaid_top_block(&self, node: &TopBlock) -> bool {
        let (doc, _) = self.editor.view();
        self.editor
            .view_syntax()
            .and_then(|m| {
                m.code_block_at(node.range.start)
                    .or_else(|| m.code_block_at(doc.line_end(node.first_line)))
            })
            .is_some_and(Self::is_mermaid_code_block)
    }

    /// 独立渲染 Mermaid 顶层块，避免增大递归 `render_block` 的调试栈帧。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_mermaid_block(
        &self,
        node: &TopBlock,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let (doc, _) = self.editor.view();
        let block = self
            .editor
            .view_syntax()
            .and_then(|m| {
                m.code_block_at(node.range.start)
                    .or_else(|| m.code_block_at(doc.line_end(node.first_line)))
            })
            .unwrap();
        let editing = self.editing_diagram(block, self.editor.focus.is_focused(window));
        let reveal = self.source_reveal_snapshot(RevealKind::Mermaid, block.range.start, editing);
        let scale_factor = window.scale_factor() * self.scale.zoom_scale;
        let Some(snap) = reveal else {
            return div()
                .flex()
                .pt(px(node.gap_before))
                .justify_center()
                .w_full()
                .child(self.render_mermaid_card(
                    block,
                    width,
                    theme,
                    entity,
                    measure_only,
                    scale_factor,
                ))
                .into_any_element();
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
            width,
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
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let block = self
            .html_block_by_start(node.range.start)
            .or_else(|| self.html_block_at(node.range.start))?;
        let focused = self.editor.focus.is_focused(window);
        let editing = self.editing_html(block, focused);
        let reveal = self.source_reveal_snapshot(RevealKind::Html, block.range.start, editing);
        let Some(snap) = reveal else {
            return Some(
                div()
                    .flex()
                    .pt(px(node.gap_before))
                    .justify_center()
                    .w_full()
                    .child(self.render_html_card(
                        block,
                        width,
                        theme,
                        entity,
                        measure_only,
                        focused,
                        cx,
                    ))
                    .into_any_element(),
            );
        };
        let fallback_height = self.estimate_html_source_height(block, f32::from(width));
        let preview = self.render_html_live_preview(
            block,
            width,
            theme,
            entity,
            measure_only,
            focused,
            snap.progress,
            !snap.target_open,
            cx,
        );
        Some(self.render_revealed_block(
            node,
            width,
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

    /// 独立渲染块级公式顶层块，避免增大递归 `render_block` 的调试栈帧。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_math_top_block(
        &self,
        node: &TopBlock,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let rendered = self.render_math_block(
            node.range.start,
            node.gap_before,
            width,
            theme,
            entity,
            measure_only,
            window,
        )?;
        match rendered {
            MathBlockRender::Block(el) => Some(el),
            MathBlockRender::LivePreview { el, wrap } => Some(self.render_revealed_block(
                node,
                width,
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

    /// 组装带展开/收起动画裁切的源码列与下方实时预览区（独立栈帧，不参与 `render_block` 递归）。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_revealed_block(
        &self,
        node: &TopBlock,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
        cx: &App,
        wrap: RevealWrap,
        preview: AnyElement,
    ) -> AnyElement {
        let (doc, _) = self.editor.view();
        let rows = self.editor.view_rows();
        let visible_rows = rows.row(doc, node.range.start)
            ..rows.row(doc, node.range.end.saturating_sub(1).max(node.range.start)) + 1;
        let hover_key: SharedString = format!("code:{}", wrap.start).into();
        let hover_owner = entity.clone();
        let mut source_col = div()
            .id(("reveal-code-hover", wrap.start))
            .relative()
            .flex()
            .flex_col()
            .w(width)
            .flex_shrink_0()
            .on_hover(move |&is_hovered, _, cx| {
                hover_owner.update(cx, |this, cx| {
                    this.set_hover_member(hover_key.clone(), usize::MAX, is_hovered, cx);
                });
            });
        for line in node.first_line..node.last_line + 1 {
            for row in
                rows.first(line).max(visible_rows.start)..rows.first(line + 1).min(visible_rows.end)
            {
                source_col = source_col.child(self.editor_row(
                    row,
                    width,
                    theme,
                    entity,
                    measure_only,
                    window,
                    cx,
                ));
            }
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
            let pad = px(metrics::CODE_PAD_OUTER);
            // 裁切容器水平外延 CODE_PAD_OUTER，避免垂直折叠动画截断左右代码卡片边框与圆角。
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
        body = body.child(preview);
        div()
            .flex()
            .pt(px(node.gap_before))
            .justify_center()
            .w_full()
            .child(body)
            .into_any_element()
    }

    /// 块级公式渲染：折叠态图片/状态/占位，或编辑态源码面板下方的无外壳实时预览。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn render_math_block(
        &self,
        start: usize,
        gap_before: f32,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        measure_only: bool,
        window: &mut Window,
    ) -> Option<MathBlockRender> {
        use super::math_edit::{math_message, preview_image};
        let formula = self.math_by_start(start)?;
        if !measure_only {
            self.math_renderer.set_scale_factor(window.scale_factor());
        }
        let editing = self.editing_math(formula, self.editor.focus.is_focused(window));
        let start = formula.range.start;
        let reveal = self.source_reveal_snapshot(RevealKind::Math, start, editing);
        let key = self.math_key(
            formula,
            px(self.scale.body_size() * metrics::MATH_DISPLAY_SCALE),
            theme.dark,
        );
        let result = self.math_renderer.get(&key, !measure_only, editing);
        let Some(snap) = reveal else {
            let body = div().flex().flex_col().w(width);
            let hovered = self.hover.is_hovered(&format!("math:{start}"));
            let copied = self.code_block.is_copied(start);
            match result {
                Some(Ok(image)) => {
                    let range = formula.range.clone();
                    let selection = self.editor.selection;
                    let draw_selection = self.editor.focus.is_focused(window);
                    let sel_color = theme.states.sel;
                    let focused_hit = self
                        .editor
                        .current_hit()
                        .is_some_and(|hit| hit.start < range.end && range.start < hit.end);
                    let layouts = self.editor.layouts.clone();
                    let draw_image = image.clone();
                    let height = image.ascent + image.descent;
                    let w = image.width.max(width);
                    let x = (w - image.width) / 2.;
                    let content = canvas(
                        |bounds, _, _| bounds,
                        move |bounds, _, window, _| {
                            let bounds = Bounds::new(
                                point(bounds.left() + x, bounds.top()),
                                size(draw_image.width, height),
                            );
                            let shape = super::projection::display_formula_shape(
                                range.clone(),
                                draw_image.clone(),
                            );
                            let geometry = super::geometry::Geometry {
                                bounds,
                                shape,
                                line_height: height,
                                selection: sel_color,
                            };
                            if focused_hit {
                                window.paint_quad(fill(bounds, theme.markdown.mark_bg));
                            }
                            if draw_selection {
                                geometry.paint_selection(selection, window);
                            }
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
                    .h(height);
                    let scroll = div()
                        .id(("math-block", start))
                        .w(width)
                        .overflow_x_scroll()
                        .child(content)
                        .into_any_element();
                    return Some(MathBlockRender::Block(
                        body.pt(px(gap_before))
                            .child(wrap_math_preview_toolbar(
                                start, width, hovered, copied, theme, entity, scroll,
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
                        body.pt(px(gap_before))
                            .child(wrap_math_preview_toolbar(
                                start, width, hovered, copied, theme, entity, status,
                            ))
                            .into_any_element(),
                    ));
                }
                None => {
                    if key.tex.trim().is_empty() {
                        return Some(MathBlockRender::Block(
                            body.pt(px(gap_before))
                                .child(render_math_status_inner(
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
                        .math_renderer
                        .size_hint(&key)
                        .map_or(px(42.0), |(_, h)| px(h));
                    return Some(MathBlockRender::Block(render_math_placeholder(
                        body,
                        gap_before,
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
                self.math_previews.borrow_mut().remove(&start);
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
            let avail = width.max(px(1.));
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
        let fallback_height = self.estimate_math_source_height(formula, f32::from(width));
        let reopen_owner = (!snap.target_open).then(|| entity.clone());
        Some(MathBlockRender::LivePreview {
            el: self.render_math_live_preview(start, width, content, snap.progress, reopen_owner),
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
    gap_before: f32,
    start: usize,
    width: Pixels,
    height: Pixels,
    entity: &Entity<EditorView>,
) -> AnyElement {
    let owner = entity.clone();
    body.pt(px(gap_before))
        .child(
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

/// 为折叠态块级公式包裹悬停感知与右上角统一悬浮工具条（不拦截本体鼠标按下以保留拖选）。
fn wrap_math_preview_toolbar(
    start: usize,
    width: Pixels,
    hovered: bool,
    copied: bool,
    theme: Theme,
    entity: &Entity<EditorView>,
    child: AnyElement,
) -> AnyElement {
    let visible = hovered || copied;
    let hover_key: SharedString = format!("math:{start}").into();
    let hover_owner = entity.clone();
    let copy_owner = entity.clone();
    let label = code_block::render_readonly_lang_label(
        "LaTeX",
        visible,
        code_block::ToolbarSurface::FloatingPreview,
        theme,
    );
    let toolbar = code_block::render_block_toolbar(
        start,
        Some(label),
        copied,
        visible,
        code_block::ToolbarSurface::FloatingPreview,
        move |_, _, cx| {
            copy_owner.update(cx, |this, cx| {
                this.copy_math_source(start, cx);
            });
        },
    );
    div()
        .id(("math-card", start))
        .relative()
        .w(width)
        .on_hover(move |&is_hovered, _, cx| {
            hover_owner.update(cx, |this, cx| {
                this.set_hover(hover_key.clone(), is_hovered, cx);
            });
        })
        .child(child)
        .child(
            div()
                .absolute()
                .top(px(4.))
                .right(px(4.))
                .child(toolbar),
        )
        .into_any_element()
}
