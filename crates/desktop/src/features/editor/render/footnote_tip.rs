//! 链接定义 URL 悬停判定与脚注预览交互浮层（支持富文本拖选、双击选词、复制与缺失定义创建）。

use std::{ops::Range, rc::Rc};

use gpui::{prelude::*, *};

use super::super::{EditorView, projection::Projection};
use crate::ui::{
    actions::{Copy, SelectAll},
    icons,
    inline_code::{self, CodeText, CodeTextStyle},
    theme::{Theme, metrics},
};

impl EditorView {
    pub(super) fn is_hovering_link_def_url(&self, pos: Point<Pixels>) -> bool {
        if self.editor.source || self.overlay_blocked {
            return false;
        }
        let layouts = self.editor.layouts.borrow();
        let Some(row) = layouts.values().find(|g| g.bounds.contains(&pos)) else {
            return false;
        };
        let offset = row.byte_at(pos);
        let Some(syntax) = self.editor.view_syntax() else {
            return false;
        };
        let Some(def) = syntax.link_def_at(offset) else {
            return false;
        };
        if !def.dest.contains(&offset) {
            return false;
        }
        let raw = self.editor.doc.slice(def.dest.clone());
        let trimmed = raw.trim_matches(|c| c == '<' || c == '>');
        !trimmed
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
    }

    pub(super) fn update_footnote_hover(
        &mut self,
        pos: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let hovered = (!self.editor.source && !self.overlay_blocked)
            .then(|| {
                let layouts = self.editor.layouts.borrow();
                let row = layouts.values().find(|g| g.bounds.contains(&pos))?;
                let offset = row.byte_at(pos);
                let syntax = self.editor.view_syntax()?;
                let fref = syntax.footnote_ref_at(offset)?.clone();
                let anchor = row.source_span_bounds(&fref.range)?;
                anchor.contains(&pos).then_some((fref, anchor))
            })
            .flatten();

        if let Some((fref, anchor)) = hovered {
            let sel = self.editor.selection.range();
            let caret_inside = self.is_edit_focused(window)
                && ((sel.is_empty() && fref.range.start <= sel.start && sel.start <= fref.range.end)
                    || (!sel.is_empty() && sel.start < fref.range.end && fref.range.start < sel.end));
            if caret_inside {
                self.clear_footnote_tip(cx);
                return;
            }
            self.hover_tip.footnote_tip_timer.take();
            let raw_label = self.editor.doc.slice(fref.label.clone());
            let unchanged = self.hover_tip.footnote_tip.as_ref().is_some_and(|tip| {
                tip.ref_range == fref.range
                    && tip.raw_label == raw_label
                    && tip.hovered_ref
                    && (f32::from(tip.anchor.origin.x) - f32::from(anchor.origin.x)).abs() < 0.5
                    && (f32::from(tip.anchor.origin.y) - f32::from(anchor.origin.y)).abs() < 0.5
            });
            if !unchanged {
                let prev = self
                    .hover_tip.footnote_tip
                    .as_ref()
                    .filter(|tip| tip.ref_range == fref.range && tip.raw_label == raw_label);
                let (hovered_card, selection, dragging, drag_anchor, focus, text, layout) =
                    if let Some(p) = prev {
                        (
                            p.hovered_card,
                            p.selection.clone(),
                            p.dragging,
                            p.drag_anchor,
                            p.focus.clone(),
                            p.text.clone(),
                            p.layout.clone(),
                        )
                    } else {
                        (
                            false,
                            None,
                            false,
                            0,
                            cx.focus_handle(),
                            Rc::new(std::cell::RefCell::new(SharedString::default())),
                            Rc::new(std::cell::RefCell::new(None)),
                        )
                    };
                self.hover_tip.footnote_tip = Some(super::super::FootnoteTipState {
                    ref_range: fref.range,
                    raw_label,
                    key: fref.key,
                    anchor,
                    hovered_ref: true,
                    hovered_card,
                    text,
                    layout,
                    selection,
                    dragging,
                    drag_anchor,
                    focus,
                });
                cx.notify();
            }
        } else if let Some(tip) = self.hover_tip.footnote_tip.as_mut()
            && tip.hovered_ref
        {
            tip.hovered_ref = false;
            let should_hide = !tip.hovered_card
                && !tip.dragging
                && tip.selection.as_ref().is_none_or(|r| r.is_empty());
            if should_hide {
                self.schedule_footnote_tip_hide(cx);
            }
        }
    }

    pub(super) fn render_footnote_tooltip(
        &self,
        theme: Theme,
        entity: &Entity<Self>,
    ) -> Option<AnyElement> {
        if self.editor.source || self.overlay_blocked {
            return None;
        }
        let tip = self.hover_tip.footnote_tip.as_ref()?;
        let vp = self.editor.list.viewport_bounds();
        if vp.size.width <= px(0.) || vp.size.height <= px(0.) {
            return None;
        }
        let max_w = (f32::from(vp.size.width) - 24.0).clamp(180.0, 380.0);
        let local_left = (f32::from(tip.anchor.left() - vp.left()) - 8.0)
            .clamp(12.0, (f32::from(vp.size.width) - max_w - 12.0).max(12.0));
        let local_top = f32::from(tip.anchor.top() - vp.top());
        let local_bottom = f32::from(tip.anchor.bottom() - vp.top());
        let place_above = local_bottom + 110.0 > f32::from(vp.size.height) && local_top > 90.0;

        let syntax = self.editor.view_syntax();
        let def = syntax.and_then(|s| s.footnote_def_by_key(&tip.key));
        let sel_bg: Hsla = theme.states.sel.into();

        let (display_text, runs, code_spans, links, trailing_action): (
            SharedString,
            Vec<TextRun>,
            Vec<Range<usize>>,
            Vec<(Range<usize>, String)>,
            Option<AnyElement>,
        ) = if let Some(def) = def {
            if def.content.is_empty() {
                let text: SharedString = "（脚注内容为空）".into();
                let run = TextRun {
                    len: text.len(),
                    font: font(theme.font()),
                    color: theme.text.muted.into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                (text, vec![run], Vec::new(), Vec::new(), None)
            } else {
                let raw = self.editor.doc.slice(def.content.clone());
                let mut tip_scale = self.scale;
                tip_scale.text_scale *= 13.0 / metrics::BODY_SIZE;
                let mut proj = Projection::new_with_options(
                    raw.as_str(),
                    def.content.start,
                    syntax,
                    &[],
                    None,
                    super::super::layout::RenderMode::Live,
                    false,
                    &[],
                    None,
                    None,
                    None,
                    &theme,
                    tip_scale,
                    &[],
                    None,
                    super::super::projection::ProjectionOptions {
                        tab_size: self.markdown_settings.effective_code_indent_size(),
                        ..Default::default()
                    },
                );
                proj.apply_cell_styling(theme.text.primary, false, None, &theme);
                let links: Vec<(Range<usize>, String)> = syntax
                    .map(|s| {
                        s.links
                            .iter()
                            .filter(|l| {
                                l.range.start < def.content.end && def.content.start < l.range.end
                            })
                            .filter_map(|l| {
                                let d0 = proj.display_index(l.range.start.max(def.content.start));
                                let d1 = proj.display_index(l.range.end.min(def.content.end));
                                (d0 < d1).then(|| (d0..d1, l.target.clone()))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let code_spans = proj.code_spans().to_vec();
                (proj.display, proj.runs, code_spans, links, None)
            }
        } else if self.readonly {
            let label = tip.raw_label.clone();
            let text: SharedString = format!("未找到脚注 [^{label}] 的定义").into();
            let run = TextRun {
                len: text.len(),
                font: font(theme.font()),
                color: theme.text.secondary.into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            (text, vec![run], Vec::new(), Vec::new(), None)
        } else {
            let label = tip.raw_label.clone();
            let text: SharedString = format!("未找到脚注 [^{label}] 的定义，").into();
            let run = TextRun {
                len: text.len(),
                font: font(theme.font()),
                color: theme.text.secondary.into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let owner = entity.clone();
            let create_btn = div()
                .id("fn-tip-create-def")
                .text_color(theme.accent.primary)
                .cursor_pointer()
                .hover(|s| s.underline())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    let label = label.clone();
                    owner.update(cx, |ed, cx| {
                        ed.insert_missing_footnote_def(&label, window, cx);
                    });
                })
                .child("点击添加定义")
                .into_any_element();
            (text, vec![run], Vec::new(), Vec::new(), Some(create_btn))
        };

        *tip.text.borrow_mut() = display_text.clone();
        let active_sel = tip
            .selection
            .clone()
            .filter(|r| r.start < r.end && r.end <= display_text.len());
        let styled_runs = apply_selection_to_runs(runs, active_sel.clone(), sel_bg, &code_spans);
        let text_layout = Rc::clone(&tip.layout);
        let code_bg: Hsla = theme.markdown.inline_code_bg.into();
        let styled = CodeText {
            text: display_text,
            runs: styled_runs,
            code_spans,
            selection: active_sel,
            style: CodeTextStyle {
                font_size: px(if def.is_some() { 13.0 } else { 12.5 }),
                line_height: px(if def.is_some() { 19.0 } else { 18.0 }),
                padding: inline_code::padding_y(1.),
                align: TextAlign::Left,
                background: code_bg,
                selected_background: code_bg.blend(sel_bg.opacity(0.65)),
            },
            layout_sink: Some(Rc::clone(&text_layout)),
        };

        let down_layout = text_layout.clone();
        let down_owner = entity.clone();
        let down_focus = tip.focus.clone();
        let move_layout = text_layout;
        let move_owner = entity.clone();
        let up_owner = entity.clone();
        let up_links = links;
        let up_out_owner = entity.clone();

        let selectable_text = div()
            .id("footnote-tooltip-text")
            .text_size(px(if def.is_some() { 13.0 } else { 12.5 }))
            .line_height(px(if def.is_some() { 19.0 } else { 18.0 }))
            .text_color(theme.text.primary)
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                cx.stop_propagation();
                down_focus.focus(window);
                let ix = down_layout
                    .borrow()
                    .as_ref()
                    .map_or(0, |layout| layout.index_for_position(event.position));
                down_owner.update(cx, |ed, cx| {
                    if let Some(tip) = ed.hover_tip.footnote_tip.as_mut() {
                        let text = tip.text.borrow();
                        let ix = ix.min(text.len());
                        if event.click_count >= 3 {
                            tip.selection = Some(0..text.len());
                            tip.dragging = false;
                        } else if event.click_count == 2 {
                            tip.selection = Some(word_bounds_at(&text, ix));
                            tip.dragging = false;
                        } else {
                            tip.drag_anchor = ix;
                            tip.selection = Some(ix..ix);
                            tip.dragging = true;
                        }
                        cx.notify();
                    }
                });
            })
            .on_mouse_move(move |event, _, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                let ix = move_layout
                    .borrow()
                    .as_ref()
                    .map_or(0, |layout| layout.index_for_position(event.position));
                move_owner.update(cx, |ed, cx| {
                    if let Some(tip) = ed.hover_tip.footnote_tip.as_mut()
                        && tip.dragging
                    {
                        let text = tip.text.borrow();
                        let ix = ix.min(text.len());
                        let (a, b) = if tip.drag_anchor <= ix {
                            (tip.drag_anchor, ix)
                        } else {
                            (ix, tip.drag_anchor)
                        };
                        if tip.selection != Some(a..b) {
                            tip.selection = Some(a..b);
                            cx.notify();
                        }
                    }
                });
            })
            .on_mouse_up(MouseButton::Left, move |event, window, cx| {
                cx.stop_propagation();
                let links = up_links.clone();
                up_owner.update(cx, |ed, cx| {
                    let clicked_at = ed.hover_tip.footnote_tip.as_mut().and_then(|tip| {
                        let was_dragging = tip.dragging;
                        tip.dragging = false;
                        (was_dragging && event.click_count == 1)
                            .then(|| {
                                tip.selection
                                    .as_ref()
                                    .filter(|r| r.start == r.end)
                                    .map(|r| r.start)
                            })
                            .flatten()
                    });
                    if let Some(ix) = clicked_at
                        && let Some((_, target)) =
                            links.iter().find(|(range, _)| range.contains(&ix))
                    {
                        if let Some(fragment) = target.strip_prefix('#') {
                            if let Some(pos) = ed.editor.parsed.heading_anchor(fragment) {
                                ed.clear_footnote_tip(cx);
                                ed.jump_top(pos, window, cx);
                            }
                        } else {
                            cx.open_url(target);
                        }
                    }
                    cx.notify();
                });
            })
            .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
                up_out_owner.update(cx, |ed, cx| {
                    if let Some(tip) = ed.hover_tip.footnote_tip.as_mut()
                        && tip.dragging
                    {
                        tip.dragging = false;
                        cx.notify();
                    }
                });
            })
            .child(styled);

        let card_body: AnyElement = if let Some(action_el) = trailing_action {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(px(4.))
                .text_size(px(12.5))
                .line_height(px(18.0))
                .child(icons::icon(
                    icons::ALERT_WARNING,
                    14.,
                    theme.markdown.alerts[3],
                ))
                .child(selectable_text)
                .child(action_el)
                .into_any_element()
        } else {
            selectable_text.into_any_element()
        };

        let hover_owner = entity.clone();
        let copy_owner = entity.clone();
        let select_all_owner = entity.clone();
        let mut wrap = div()
            .id("footnote-tooltip-wrap")
            .occlude()
            .absolute()
            .left(px(local_left))
            .max_w(px(max_w));
        if place_above {
            wrap = wrap.bottom(px((f32::from(vp.size.height) - local_top + 6.0).max(8.0)));
        } else {
            wrap = wrap.top(px((local_bottom + 6.0).max(8.0)));
        }
        Some(
            crate::ui::elevate_layer(
                wrap.child(
                    div()
                        .id("footnote-tooltip-card")
                        .key_context("Editor")
                        .track_focus(&tip.focus)
                        .bg(theme.surfaces.panel_bg)
                        .border_1()
                        .border_color(theme.borders.strong)
                        .rounded(px(6.))
                        .px(px(12.))
                        .py(px(8.))
                        .shadow(theme.shadow_popover())
                        .on_action(move |_: &Copy, _, cx| {
                            copy_owner.update(cx, |ed, cx| {
                                if let Some(tip) = ed.hover_tip.footnote_tip.as_ref()
                                    && let Some(sel) = tip.selection.as_ref()
                                    && sel.start < sel.end
                                {
                                    let text = tip.text.borrow();
                                    if let Some(slice) = text.get(sel.clone()) {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            slice.to_string(),
                                        ));
                                    }
                                }
                            });
                        })
                        .on_action(move |_: &SelectAll, _, cx| {
                            select_all_owner.update(cx, |ed, cx| {
                                if let Some(tip) = ed.hover_tip.footnote_tip.as_mut() {
                                    let len = tip.text.borrow().len();
                                    tip.selection = Some(0..len);
                                    cx.notify();
                                }
                            });
                        })
                        .on_hover(move |&hovered, _, cx| {
                            hover_owner.update(cx, |ed, cx| {
                                if let Some(t) = ed.hover_tip.footnote_tip.as_mut() {
                                    t.hovered_card = hovered;
                                    if hovered {
                                        ed.hover_tip.footnote_tip_timer.take();
                                    } else if !t.hovered_ref
                                        && !t.dragging
                                        && t.selection.as_ref().is_none_or(|r| r.is_empty())
                                    {
                                        ed.schedule_footnote_tip_hide(cx);
                                    }
                                }
                            });
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(card_body),
                ),
            )
            .into_any_element(),
        )
    }
}

fn apply_selection_to_runs(
    runs: Vec<TextRun>,
    selection: Option<Range<usize>>,
    sel_bg: Hsla,
    code_spans: &[Range<usize>],
) -> Vec<TextRun> {
    let Some(sel) = selection.filter(|r| r.start < r.end) else {
        return runs;
    };
    let mut out = Vec::with_capacity(runs.len() + 2);
    let mut pos = 0;
    for run in runs {
        let r_start = pos;
        let r_end = pos + run.len;
        pos = r_end;
        if run.len == 0 {
            continue;
        }
        if r_end <= sel.start
            || r_start >= sel.end
            || code_spans
                .iter()
                .any(|code| code.start <= r_start && r_end <= code.end)
        {
            out.push(run);
            continue;
        }
        if r_start < sel.start {
            let mut before = run.clone();
            before.len = sel.start - r_start;
            out.push(before);
        }
        let s0 = r_start.max(sel.start);
        let s1 = r_end.min(sel.end);
        if s0 < s1 {
            let mut mid = run.clone();
            mid.len = s1 - s0;
            mid.background_color = Some(match run.background_color {
                Some(bg) => bg.blend(sel_bg.opacity(0.65)),
                None => sel_bg,
            });
            out.push(mid);
        }
        if sel.end < r_end {
            let mut after = run;
            after.len = r_end - sel.end;
            out.push(after);
        }
    }
    out
}

fn word_bounds_at(text: &str, offset: usize) -> Range<usize> {
    let offset = offset.min(text.len());
    let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let mut start = offset;
    for (idx, ch) in text[..offset].char_indices().rev() {
        if !is_word(ch) {
            break;
        }
        start = idx;
    }
    let mut end = offset;
    for (idx, ch) in text[offset..].char_indices() {
        if !is_word(ch) {
            break;
        }
        end = offset + idx + ch.len_utf8();
    }
    if start == end && offset < text.len() {
        let ch = text[offset..].chars().next().unwrap();
        return offset..offset + ch.len_utf8();
    }
    start..end
}


#[cfg(test)]
mod tests {
    use gpui::{Hsla, TextRun, font, hsla};
    use super::{apply_selection_to_runs, word_bounds_at};

    #[test]
    fn apply_selection_to_runs_splits_and_highlights_selected_slice() {
        let sel: Hsla = hsla(0.6, 0.7, 0.5, 0.35);
        let run = TextRun {
            len: 10,
            font: font("Segoe UI"),
            color: hsla(0., 0., 0.1, 1.),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let split = apply_selection_to_runs(vec![run], Some(2..7), sel, &[]);
        assert_eq!(split.len(), 3);
        assert_eq!(split[0].len, 2);
        assert_eq!(split[0].background_color, None);
        assert_eq!(split[1].len, 5);
        assert_eq!(split[1].background_color, Some(sel));
        assert_eq!(split[2].len, 3);
        assert_eq!(split[2].background_color, None);
    }

    #[test]
    fn word_bounds_at_selects_word_or_single_non_word_char() {
        assert_eq!(word_bounds_at("hello world", 1), 0..5);
        assert_eq!(word_bounds_at("foo_bar baz", 4), 0..7);
        assert_eq!(word_bounds_at("a,  b", 2), 2..3);
    }

}
