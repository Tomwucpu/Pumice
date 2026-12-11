//! 实时模式按顶层块创建虚拟条目，子容器与正文共享源文行布局。
use crate::{theme::Theme, workspace::Workspace};
use gpui::{prelude::*, *};
use pumice_core::{AlertKind, TopBlock, TopBlockKind as K};
impl Workspace {
    pub(crate) fn render_block(
        &self,
        node: &TopBlock,
        width: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let mut body = div().flex().flex_col().w(width);
        let mut first_content = node.first_line;
        let mut end_content = node.last_line + 1;
        match node.kind {
            K::Details => {
                let (_, summary) = self.editor.view().0.line(node.first_line + 1);
                let label = summary.trim().trim_start_matches("<summary>").trim_end_matches("</summary>");
                let start = node.range.start;
                let expanded = self.editor.open_details.contains(&start);
                let owner = entity.clone();
                let toggle = div().id(("details", start)).cursor_pointer()
                    .child(format!("{} {label}", if expanded { "▾" } else { "▸" }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| owner.update(cx, |w, cx| {
                        if !w.editor.open_details.remove(&start) {
                            w.editor.open_details.insert(start);
                        }
                        cx.notify();
                    }));
                body = body.child(toggle);
                if !expanded {
                    return body.pt(px(node.gap_before)).into_any_element();
                }
                first_content += 2;
                end_content -= 1;
            }
            K::Quote | K::Alert(_) => {
                let color = if let K::Alert(a) = node.kind {
                    let (name, index) = match a {
                        AlertKind::Note => ("Note", 0),
                        AlertKind::Tip => ("Tip", 1),
                        AlertKind::Important => ("Important", 2),
                        AlertKind::Warning => ("Warning", 3),
                        AlertKind::Caution => ("Caution", 4),
                    };
                    let col = theme.alerts[index];
                    body = body.child(
                        div()
                            .text_color(col)
                            .font_weight(FontWeight::BOLD)
                            .child(name),
                    );
                    col
                } else {
                    theme.border_strong
                };
                body = body.border_l(px(4.)).border_color(color).px(px(15.));
            }
            K::FootnoteDef => {
                body = body.text_size(px(13.5)).text_color(theme.text_2);
            }
            K::Code | K::CodeChunk
                if self
                    .editor
                    .view_syntax()
                    .and_then(|m| m.code_block_at(node.range.start))
                    .is_some_and(|c| c.language.as_deref() == Some("mermaid")) =>
            {
                body = body.child(div().text_color(theme.accent).child("Mermaid"));
            }
            K::Toc => {
                body = body
                    .bg(theme.panel_bg)
                    .rounded(px(6.))
                    .px(px(16.))
                    .py(px(10.));
                for h in &self.editor.outline {
                    let owner = entity.clone();
                    let offset = h.start;
                    body = body.child(
                        div()
                            .id(("toc-heading", offset))
                            .pl(px((h.level.saturating_sub(1) as f32) * 14.))
                            .text_color(theme.accent)
                            .cursor_pointer()
                            .child(h.title.clone())
                            .on_click(move |_, win, cx| {
                                owner.update(cx, |w, cx| w.jump_top(offset, win, cx))
                            }),
                    );
                }
            }
            K::FrontMatter => {
                // 内边距和行宽同步调整，使选区、光标与文本共享坐标。
                body = body.bg(theme.metadata_bg).rounded(px(3.)).p(px(16.));
            }
            K::MathPlaceholder => {
                body = body.bg(theme.code_bg).rounded(px(4.)).px(px(12.))
                    .child(div().text_color(theme.text_3).child("Math"));
            }
            _ => {}
        }
        let rows = self.editor.view_rows();
        let inner = if matches!(node.kind, K::Quote | K::Alert(_)) {
            (width - px(34.)).max(px(80.))
        } else if node.kind == K::FrontMatter {
            (width - px(32.)).max(px(1.))
        } else {
            width
        };
        let (doc, selection) = self.editor.view();
        let quote_separator = |line: usize| {
            let (_, raw) = doc.line(line);
            raw.contains('>') && raw.chars().all(|c| c == '>' || c.is_whitespace())
        };
        let quoted = matches!(node.kind, K::Quote | K::Alert(_));
        let editing_line = doc.line_at(selection.head);
        let visible_rows = rows.row(doc, node.range.start)
            ..rows.row(doc, node.range.end.saturating_sub(1).max(node.range.start)) + 1;
        let mut next = first_content;
        for child in &node.children {
            for line in next..child.first_line {
                // 两个引用段之间的标记行由下一段的段前距表示。
                if quoted && line > node.first_line && line != editing_line && quote_separator(line) {
                    continue;
                }
                for row in rows.first(line).max(visible_rows.start)
                    ..rows.first(line + 1).min(visible_rows.end)
                {
                    body = body.child(self.editor_row(row, inner, theme, entity, window, cx));
                }
            }
            body = body.child(self.render_block(child, inner, theme, entity, window, cx));
            next = next.max(child.last_line + 1);
        }
        for line in next..end_content {
            if quoted && line < node.last_line && line != editing_line && quote_separator(line) {
                continue;
            }
            // 最后一个空引用段尚无段落子节点，预留与输入正文后相同的间距。
            if quoted && line > next && quote_separator(line - 1) {
                body = body.child(div().h(px(13.)));
            }
            for row in
                rows.first(line).max(visible_rows.start)..rows.first(line + 1).min(visible_rows.end)
            {
                body = body.child(self.editor_row(row, inner, theme, entity, window, cx));
            }
        }
        // 只在光标所在的普通段落展示短码候选，点击后走常规替换与撤销路径。
        if node.kind == K::Paragraph && selection.anchor == selection.head
            && (node.range.start..=node.range.end).contains(&selection.head)
        {
            let (start, line) = doc.line(editing_line);
            if let Some(prefix) = line.get(..selection.head - start)
                && let Some((before, query)) = prefix.rsplit_once(':')
                && !query.is_empty()
                && query.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                && self.editor.view_syntax().is_some_and(|m| !m.styles_in(selection.head-1..selection.head)
                    .any(|s| matches!(s.style, pumice_core::Style::Code | pumice_core::Style::Link)))
            {
                let mut choices = div().flex().flex_wrap().gap(px(6.));
                let mut found = false;
                for &(name, glyph) in pumice_core::EMOJI_CODES.iter().filter(|(name, _)| name.starts_with(query)) {
                    let owner = entity.clone();
                    let begin = start + before.len();
                    let end = selection.head + usize::from(line[selection.head - start..].starts_with(':'));
                    found = true;
                    choices = choices.child(div().id(name).cursor_pointer().text_color(theme.accent)
                        .child(format!("{glyph} :{name}:"))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, win, cx| owner.update(cx, |w, cx| {
                            w.replace(begin..end, &format!(":{name}:"), cx);
                            w.editor.focus.focus(win);
                        })));
                }
                if found {
                    body = body.child(choices);
                }
            }
        }
        // 脚注返回到同名引用，位置取自当前源文的语义区间。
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
                    body = body.child(div().id(("footnote-return", node.range.start))
                        .text_color(theme.accent).cursor_pointer().child("↩")
                        .on_click(move |_, win, cx| owner.update(cx, |w, cx| w.jump(target, win, cx))));
                }
            }
        }
        div()
            .flex()
            // 段前距位于边框外，竖线仅覆盖引用内容。
            .pt(px(node.gap_before))
            .justify_center()
            .w_full()
            .child(body)
            .into_any_element()
    }
}
