//! 行级附加 UI 片段：行内公式浮动预览、Emoji/围栏自动补全浮层、单行脚注返回按钮与链接/缩写 tooltip。

use std::{ops::Range, rc::Rc};

use gpui::{prelude::*, *};
use pumice_core::Markdown;

use super::InlineMathPreview;
use super::super::{
    EditorView, emoji_suggest,
    geometry::{Geometry, hit},
    math_edit::{math_message, preview_image},
    state::ShapeEntry,
};
use crate::ui::{theme::Theme, tooltip_text};

/// 构建单行脚注定义末尾的 `↩` 返回按钮行。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_single_line_footnote_returns(
    span_start: usize,
    pos: Point<Pixels>,
    refs: Vec<usize>,
    text_scale: f32,
    font_size: Pixels,
    line_height: Pixels,
    theme: Theme,
    entity: &Entity<EditorView>,
) -> Div {
    let mut row_el = div()
        .absolute()
        .left(pos.x)
        .top(pos.y)
        .h(line_height)
        .flex()
        .items_center()
        .gap(px(4. * text_scale));
    for (idx, target) in refs.into_iter().enumerate() {
        let owner = entity.clone();
        row_el = row_el.child(
            div()
                .id(SharedString::from(format!("fn-ret-{span_start}-{idx}")))
                .font_family(theme.mono())
                .text_size(font_size)
                .line_height(line_height)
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
    row_el
}

impl EditorView {
    /// 挂载行内公式浮动预览、Emoji/围栏补全菜单与展开态行内 Emoji 预览浮层。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn attach_inline_popovers(
        &self,
        mut content: Div,
        span: &Range<usize>,
        math_previews: Vec<InlineMathPreview>,
        syntax_live: Option<&Markdown>,
        revealed: &[Range<usize>],
        editor_focused: bool,
        preview_shape: Rc<ShapeEntry>,
        text_width: Pixels,
        height: Pixels,
        line_height: Pixels,
        width: Pixels,
        indent: Pixels,
        pad_top: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
    ) -> Div {
        if self.overlay_blocked {
            return content;
        }
        let has_inline_emoji_preview = syntax_live.is_some_and(|s| {
            !self.suggest.emoji.is_open() && editor_focused && {
                let idx = s.emojis.partition_point(|e| e.range.start < span.start);
                s.emojis[idx..]
                    .iter()
                    .take_while(|e| e.range.start < span.end)
                    .any(|e| e.range.end <= span.end && revealed.contains(&e.range))
            }
        });
        let has_emoji_suggest = self.suggest.emoji.is_open()
            && self
                .suggest
                .emoji
                .active_colon
                .is_some_and(|c| span.start <= c && c <= span.end);
        let has_fence_suggest = self.suggest.fence.is_open()
            && span.start <= self.suggest.fence.anchor_offset
            && self.suggest.fence.anchor_offset <= span.end;

        if math_previews.is_empty()
            && !has_emoji_suggest
            && !has_fence_suggest
            && !has_inline_emoji_preview
        {
            return content;
        }

        let preview_geometry = Geometry {
            bounds: Bounds::new(point(px(0.), px(0.)), size(text_width, height)),
            shape: preview_shape,
            line_height,
            selection: theme.states.sel.into(),
        };
        let content_w = f32::from(width);
        let fit_w = (width - px(18.)).max(px(1.));
        for preview_item in math_previews {
            let InlineMathPreview {
                offset,
                image,
                error,
                hint,
            } = preview_item;
            let mut inner = div().flex().flex_col().items_center().gap(px(4.));
            let mut image_box_w = None;
            if let Some(image) = image {
                let image = super::super::math_edit::clamp_display_formula_image(
                    image,
                    self.scale.zoom_scale,
                );
                let img_w = f32::from(image.width)
                    * (f32::from(fit_w) / f32::from(image.width).max(1.0)).min(1.0);
                image_box_w = Some(img_w + 18.0);
                inner = inner.child(preview_image(image, fit_w, true, self.scale.zoom_scale));
            }
            if let Some(error) = error {
                inner = inner.child(math_message(error, theme, true));
            }
            if let Some(hint) = hint {
                inner = inner.child(math_message(hint, theme, false));
            }
            // 浮层位于对应行内公式正下方：左边缘对齐公式起点，超出内容右边界时向左收拢。
            let formula_x = preview_geometry
                .local_x_for_source(offset)
                .unwrap_or(px(0.));
            let base_left = f32::from(indent) + f32::from(formula_x);
            let left = match image_box_w {
                Some(box_w) => base_left.min((content_w - box_w).max(0.0)).max(0.0),
                None => base_left.min((content_w - 120.0).max(0.0)).max(0.0),
            };
            let max_w = (content_w - left).max(80.0);
            let preview = div()
                .id(("inline-math-preview", offset))
                .occlude()
                .bg(theme.surfaces.panel_bg)
                .border_1()
                .border_color(theme.borders.strong)
                .rounded(px(4.))
                .px(px(8.))
                .py(px(4.))
                .max_w(px(max_w))
                .child(inner);
            content = content.relative().child(
                div()
                    .absolute()
                    .top(height + pad_top)
                    .left(px(left))
                    .child(deferred(crate::ui::elevate_layer(preview)).with_priority(1)),
            );
        }

        if has_emoji_suggest
            && let Some(colon) = self.suggest.emoji.active_colon
        {
            let colon_x = preview_geometry
                .local_x_for_source(colon)
                .unwrap_or(px(0.));
            let popover_w = emoji_suggest::emoji_popover_width(&self.suggest.emoji.items);
            let base_left = f32::from(indent) + f32::from(colon_x);
            let left = base_left.min((content_w - popover_w).max(0.0)).max(0.0);
            content = content.relative().child(self.render_emoji_suggest_popover(
                colon,
                &self.suggest.emoji.items,
                self.suggest.emoji.selected,
                left,
                pad_top,
                height,
                theme,
                entity,
            ));
        } else if has_fence_suggest {
            let anchor = self.suggest.fence.anchor_offset;
            let anchor_x = preview_geometry
                .local_x_for_source(anchor)
                .unwrap_or(px(0.));
            let base_left = f32::from(indent) + f32::from(anchor_x);
            let left = base_left.min((content_w - 200.0).max(0.0)).max(0.0);
            content = content.relative().child(self.render_fence_suggest_popover(
                anchor,
                &self.suggest.fence.items,
                self.suggest.fence.selected,
                left,
                height + pad_top + px(2.0),
                theme,
                entity,
            ));
        } else if editor_focused
            && let Some(syntax) = syntax_live
        {
            let doc_ref = &self.editor.doc;
            for emoji in syntax.emojis.iter().filter(|e| {
                e.range.start >= span.start
                    && e.range.end <= span.end
                    && revealed.contains(&e.range)
            }) {
                let emoji_x = preview_geometry
                    .local_x_for_source(emoji.range.start)
                    .unwrap_or(px(0.));
                let base_left = f32::from(indent) + f32::from(emoji_x);
                let left = base_left.min((content_w - 140.0).max(0.0)).max(0.0);
                let code = doc_ref.slice(emoji.range.clone());
                content = content
                    .relative()
                    .child(Self::render_inline_emoji_preview(
                        emoji.range.start,
                        emoji.glyph,
                        &code,
                        left,
                        height + pad_top + px(2.0),
                        content_w,
                        theme,
                    ));
            }
        }
        content
    }

    pub(super) fn attach_link_tooltip(
        &self,
        content: Div,
        start: usize,
        span: Range<usize>,
        syntax_live: Option<&Markdown>,
        entity: &Entity<Self>,
    ) -> AnyElement {
        let mut row_tips: Vec<(Range<usize>, SharedString)> = syntax_live.map_or_else(Vec::new, |s| {
            s.links
                .iter()
                .filter(|link| link.range.start < span.end && span.start < link.range.end)
                .map(|link| (link.range.clone(), SharedString::from(link.target.clone())))
                .collect()
        });
        if let Some(s) = syntax_live {
            for abbr in &s.abbrs {
                if abbr.range.start < span.end && span.start < abbr.range.end {
                    row_tips.push((abbr.range.clone(), SharedString::from(abbr.title.clone())));
                }
            }
        }
        let mut content = content.id(("row-wrap", start));
        if !row_tips.is_empty() {
            let layouts = self.editor.layouts.clone();
            let owner = entity.clone();
            content = content.on_mouse_move(move |event, _, cx| {
                let offset = hit(&layouts.borrow(), event.position, false);
                let target = offset.and_then(|offset| {
                    row_tips
                        .iter()
                        .find(|(range, _)| range.contains(&offset))
                        .map(|(_, target)| target.clone())
                });
                owner.update(cx, |this, cx| {
                    if this.hover_tip.link_tip != target {
                        this.hover_tip.link_tip = target;
                        cx.notify();
                    }
                });
            });
            if let Some(tip) = self.hover_tip.link_tip.clone() {
                content = content.tooltip(tooltip_text(tip));
            }
        }
        content.into_any_element()
    }
}
