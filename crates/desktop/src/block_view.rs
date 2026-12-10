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
        let mut body = div().flex().flex_col().w(width).pt(px(node.gap_before));
        match node.kind {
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
                body = body.border_l(px(4.)).border_color(color).pl(px(12.));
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
                                owner.update(cx, |w, cx| w.jump(offset, win, cx))
                            }),
                    );
                }
            }
            K::FrontMatter | K::MathPlaceholder => {
                body = body.bg(theme.code_bg).rounded(px(4.)).px(px(12.)).child(
                    div()
                        .text_color(theme.text_3)
                        .child(if node.kind == K::FrontMatter {
                            "YAML"
                        } else {
                            "Math"
                        }),
                );
            }
            K::Heading(n)
                if n >= 3
                    && self.editor.selection.range().is_empty()
                    && node.range.contains(&self.editor.selection.head) =>
            {
                body = body.relative().child(
                    div()
                        .absolute()
                        .left(px(-26.))
                        .text_size(px(9.))
                        .border_1()
                        .border_color(theme.border)
                        .text_color(theme.text_3)
                        .child(format!("h{n}")),
                );
            }
            _ => {}
        }
        let rows = self.editor.view_rows();
        let inner = if matches!(node.kind, K::Quote | K::Alert(_)) {
            (width - px(16.)).max(px(80.))
        } else {
            width
        };
        let (doc, _) = self.editor.view();
        let visible_rows = rows.row(doc, node.range.start)
            ..rows.row(doc, node.range.end.saturating_sub(1).max(node.range.start)) + 1;
        let mut next = node.first_line;
        for child in &node.children {
            for line in next..child.first_line {
                for row in rows.first(line).max(visible_rows.start)
                    ..rows.first(line + 1).min(visible_rows.end)
                {
                    body = body.child(self.editor_row(row, inner, theme, entity, window, cx));
                }
            }
            body = body.child(self.render_block(child, inner, theme, entity, window, cx));
            next = next.max(child.last_line + 1);
        }
        for line in next..=node.last_line {
            for row in
                rows.first(line).max(visible_rows.start)..rows.first(line + 1).min(visible_rows.end)
            {
                body = body.child(self.editor_row(row, inner, theme, entity, window, cx));
            }
        }
        div()
            .flex()
            .justify_center()
            .w_full()
            .child(body)
            .into_any_element()
    }
}
