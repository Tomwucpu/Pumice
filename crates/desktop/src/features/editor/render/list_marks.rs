//! 列表项目符号、任务列表勾选动画复选框与软换行/嵌套列表视觉对齐算法。

use std::{cell::Cell, ops::Range, rc::Rc};

use gpui::{prelude::*, *};
use pumice_core::Markdown;

use super::super::{EditorView, layout};
use crate::features::table;
use crate::ui::{
    anim, icons,
    theme::{Theme, fade, mix},
};

impl EditorView {
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn render_task_checkbox(
        &self,
        task_range: Range<usize>,
        checked: bool,
        pad_top: Pixels,
        top_offset: Pixels,
        line_height: Pixels,
        theme: Theme,
        entity: &Entity<Self>,
    ) -> Option<AnyElement> {
        let hover_key: SharedString = format!("task:{}", task_range.start).into();
        let hovered = self.hover.is_hovered(&hover_key);
        let anim_seq = self
            .editor
            .task_anim
            .and_then(|(start, _, seq)| (start == task_range.start).then_some(seq));
        let anim_t = Rc::new(Cell::new(if anim_seq.is_some() { 0.0_f32 } else { 1.0_f32 }));
        let anim_t_paint = anim_t.clone();
        let ts = self.scale.text_scale;
        let gutter = layout::ListGutterMetrics::for_scale(self.scale);
        let hit_size = gutter.checkbox_hit;
        let box_base = gutter.checkbox_box;
        let left_offset = gutter.checkbox_left_offset;

        let box_canvas = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let t = anim_t_paint.get();
                let (fill_t, check_opacity, check_scale, box_scale) = if checked {
                    (t, t, 0.6 + 0.4 * t, 0.92 + 0.08 * t)
                } else if anim_seq.is_some() {
                    (1.0 - t, 1.0 - t, 1.0 - 0.35 * t, 0.96 + 0.04 * t)
                } else {
                    (0.0, 0.0, 0.6, 1.0)
                };
                let center = bounds.center();
                let box_size = px(box_base) * box_scale;
                let square = Bounds::new(
                    point(center.x - box_size * 0.5, center.y - box_size * 0.5),
                    size(box_size, box_size),
                );
                let rest_border = if hovered {
                    theme.accent.primary
                } else {
                    theme.borders.strong
                };
                if fill_t < 0.999 {
                    let border_color = mix(rest_border, theme.accent.primary, fill_t);
                    window.paint_quad(quad(
                        square,
                        Corners::all(px(4.0 * ts)),
                        transparent_black(),
                        px(1.4 * ts),
                        border_color,
                        BorderStyle::default(),
                    ));
                }
                if fill_t > 0.001 {
                    window.paint_quad(
                        fill(square, fade(theme.accent.primary, fill_t))
                            .corner_radii(Corners::all(px(4.0 * ts))),
                    );
                }
                if check_opacity > 0.01 {
                    let icon = px(9.0 * ts) * check_scale;
                    _ = window.paint_svg(
                        Bounds::new(
                            point(center.x - icon * 0.5, center.y - icon * 0.5),
                            size(icon, icon),
                        ),
                        icons::CHECK.into(),
                        TransformationMatrix::default(),
                        fade(theme.text.on_accent, check_opacity),
                        cx,
                    );
                }
            },
        )
        .size_full();

        let owner = entity.clone();
        let hover_owner = entity.clone();
        let click_range = task_range.clone();
        let readonly = self.readonly;
        let box_el = div()
            .id(("task-box", task_range.start))
            .absolute()
            .left(px(left_offset))
            .top(pad_top + top_offset + (line_height - px(hit_size)) * 0.5)
            .w(px(hit_size))
            .h(px(hit_size))
            .when(!readonly, |el| {
                el.cursor_pointer()
                    .on_hover(move |&is_hovered, _, cx| {
                        hover_owner.update(cx, |this, cx| {
                            this.set_hover(hover_key.clone(), is_hovered, cx);
                        });
                    })
                    .active(|el| el.opacity(0.82))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        owner.update(cx, |this, cx| {
                            if this.readonly {
                                return;
                            }
                            let was_focused = this.is_edit_focused(window);
                            table::grid_leave(this, window, cx);
                            if !was_focused && click_range.end <= this.editor.doc.len() {
                                // 未聚焦态（如刚打开文档滚动后直接勾选）避免把焦点落回视口外旧光标
                                // 导致打字机居中跳屏或展开上方折叠块，将光标温和落到当前任务行末。
                                let line = this.editor.doc.line_at(click_range.start);
                                let line_end = this.editor.doc.line_end(line);
                                this.editor.selection = pumice_core::Selection::caret(line_end);
                                this.typewriter.last_caret = Some(line_end);
                                this.math.edit = None;
                                this.diagram.edit = None;
                                this.html.edit = None;
                                this.picture.selected = None;
                            }
                            this.editor.caret_on = true;
                            this.toggle_task(click_range.clone(), cx);
                            this.editor.focus.focus(window);
                        });
                    })
            })
            .child(box_canvas);

        if let Some(seq) = anim_seq {
            let anim_writer = anim_t;
            Some(
                box_el
                    .with_animation(
                        ("task-check", seq),
                        anim::eased(anim::CHECK),
                        move |element, delta| {
                            anim_writer.set(delta);
                            element
                        },
                    )
                    .into_any_element(),
            )
        } else {
            Some(box_el.into_any_element())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnorderedBulletKind {
    Disc,
    Circle,
    Square,
}

/// 无序列表项目符号层级映射：第 1 层实心圆，第 2 层空心圆，第 3 层及以上统一采用实心方块。
fn unordered_bullet_kind(item_depth: usize) -> UnorderedBulletKind {
    match item_depth {
        0 | 1 => UnorderedBulletKind::Disc,
        2 => UnorderedBulletKind::Circle,
        _ => UnorderedBulletKind::Square,
    }
}

/// 计算实时模式下当前行的列表嵌套深度与需隐藏的前导缩进区间。
/// 当该行是活跃的 `Shift+Enter` 临时软换行续行时，即使外层祖先列表项包裹导致
/// `item_depth_on_line` 返回小于真实层级的正数（如第 3 层后接第 2/3 层兄弟项时返回 1 或 2），
/// 仍优先按所属列表项对齐，避免光标向左跳偏。
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_live_list_alignment(
    doc: &pumice_core::Document,
    syntax: &Markdown,
    line: usize,
    line_text: &str,
    line_start: usize,
    line_end: usize,
    is_soft_break_line: bool,
    marked: Option<&Range<usize>>,
) -> (usize, Option<Range<usize>>) {
    let parsed_depth = syntax.item_depth_on_line(line_start, line_text);
    let try_soft_align =
        is_soft_break_line || pumice_core::blocks::is_indented_list_blank_line(line_text);
    if try_soft_align
        && let Some((inherited_depth, hide)) =
            soft_break_list_alignment(doc, syntax, line, line_text, line_start, line_end, marked)
    {
        return (inherited_depth, Some(hide));
    }
    let hide = syntax.list_indent_hide_range(line_start, line_text);
    (parsed_depth, hide)
}

/// 当光标位于 `Shift+Enter` 刚创建的临时空白列表续行（含 IME 预编辑态）上时，
/// 按引用层级与 CommonMark 缩进列宽从上方所属列表项继承缩进层级与需隐藏的前导续行空白。
pub(in super::super) fn soft_break_list_alignment(
    doc: &pumice_core::Document,
    syntax: &Markdown,
    line: usize,
    line_text: &str,
    line_start: usize,
    line_end: usize,
    marked: Option<&Range<usize>>,
) -> Option<(usize, Range<usize>)> {
    if line == 0 || line_text.is_empty() {
        return None;
    }
    if syntax.code_block_at(line_start).is_some() || syntax.html_block_at(line_start).is_some() {
        return None;
    }
    let (prefix_text, hide_end) = if let Some(m) = marked
        && m.start >= line_start
        && m.end <= line_end
    {
        if m.end != line_end {
            return None;
        }
        (&line_text[..m.start - line_start], m.start)
    } else {
        (line_text, line_end)
    };
    if prefix_text.is_empty() {
        return None;
    }
    let (cur_quote_depth, cur_indent, hide) =
        if prefix_text.bytes().all(|b| b == b' ' || b == b'\t') {
            (0usize, prefix_text, line_start..hide_end)
        } else if let Some(pre) = pumice_core::parse_prefix(prefix_text)
            && pre.marker.is_empty()
            && !pre.quote.is_empty()
            && !pre.indent.is_empty()
            && !pre.has_content
        {
            let qd = pumice_core::list::quote_depth_of(&pre.quote);
            (
                qd,
                &prefix_text[pre.quote.len()..],
                (line_start + pre.quote.len())..hide_end,
            )
        } else {
            return None;
        };
    let cur_indent_cols = pumice_core::list::indent_columns_cm(cur_indent);
    if cur_indent_cols == 0 {
        return None;
    }

    let mut scan = line;
    let mut bare_blanks = 0usize;
    while scan > 0 {
        scan -= 1;
        let ps = doc.line_start(scan);
        let pe = doc.line_end(scan);
        let ptext = doc.slice(ps..pe);
        let p_pre = pumice_core::parse_prefix(&ptext);
        let p_quote_depth = p_pre
            .as_ref()
            .map_or(0, |pre| pumice_core::list::quote_depth_of(&pre.quote));
        if cur_quote_depth == 0 {
            if ptext.trim().is_empty() {
                if ptext.is_empty() {
                    // 允许跨至多 1 行顶层裸分隔空行（如 `- p\n\n  |`），与 `find_owning_list_item` 保持同构。
                    bare_blanks += 1;
                    if bare_blanks >= 2 {
                        break;
                    }
                }
                continue;
            }
            bare_blanks = 0;
            if p_quote_depth != 0 {
                break;
            }
        } else {
            if p_quote_depth != cur_quote_depth {
                break;
            }
            if let Some(pre) = p_pre.as_ref()
                && pre.marker.is_empty()
                && !pre.has_content
            {
                if pre.indent.is_empty() {
                    bare_blanks += 1;
                    if bare_blanks >= 2 {
                        break;
                    }
                }
                continue;
            }
            bare_blanks = 0;
        }
        let depth = syntax.item_depth_on_line(ps, &ptext);
        if depth == 0 {
            break;
        }
        if let Some(pre) = p_pre.as_ref()
            && !pre.marker.is_empty()
        {
            if pumice_core::list::indent_columns_cm(&pre.indent) < cur_indent_cols {
                return Some((depth, hide));
            }
            continue;
        }
        let p_after_quote = if cur_quote_depth == 0 {
            ptext.as_str()
        } else if let Some(pre) = p_pre.as_ref() {
            &ptext[pre.quote.len()..]
        } else {
            break;
        };
        let p_ws_len = p_after_quote
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();
        let p_indent_cols = pumice_core::list::indent_columns_cm(&p_after_quote[..p_ws_len]);
        if p_indent_cols <= cur_indent_cols {
            return Some((depth, hide));
        }
    }
    None
}

pub(in super::super) fn render_list_bullet(
    item_mark: Option<&pumice_core::ItemMark>,
    item_depth: usize,
    scale: crate::ui::theme::EditorScale,
    line_height: Pixels,
    font_size: Pixels,
    top_offset: Pixels,
    theme: Theme,
) -> Div {
    let ordered = item_mark.is_some_and(|mark| mark.ordered);
    let gutter = layout::ListGutterMetrics::for_scale(scale);
    let slot = gutter.slot_w;
    let container = div()
        .absolute()
        .left(px(-slot))
        .top(top_offset)
        .w(px(slot))
        .h(line_height)
        .flex()
        .items_center()
        .justify_end()
        .pr(if ordered {
            px(gutter.ordered_gap(f32::from(font_size)))
        } else {
            px(gutter.bullet_gap)
        });
    if ordered {
        let mark = item_mark.unwrap();
        let label = format!("{}{}", mark.number.unwrap_or(1), mark.delimiter);
        container
            .font(theme.tabular_font())
            .text_size(font_size)
            .line_height(line_height)
            .whitespace_nowrap()
            .text_color(theme.text.secondary)
            .child(label)
    } else {
        let disc_size = (font_size * 0.42).round().max(px(5.));
        let square_size = (font_size * 0.39).round().max(px(4.5));
        let bullet = match unordered_bullet_kind(item_depth) {
            UnorderedBulletKind::Disc => div()
                .size(disc_size)
                .rounded_full()
                .bg(theme.text.secondary),
            UnorderedBulletKind::Circle => div()
                .size(disc_size)
                .rounded_full()
                .border(px(1.25))
                .border_color(theme.text.secondary),
            UnorderedBulletKind::Square => div()
                .size(square_size)
                .rounded(px(1.))
                .bg(theme.text.secondary),
        };
        container.child(bullet)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn unordered_bullet_kind_uses_solid_square_from_third_level_onward() {
        use super::{UnorderedBulletKind as K, unordered_bullet_kind};
        assert_eq!(unordered_bullet_kind(1), K::Disc);
        assert_eq!(unordered_bullet_kind(2), K::Circle);
        for depth in 3..=12 {
            assert_eq!(
                unordered_bullet_kind(depth),
                K::Square,
                "无序列表第 {depth} 层应使用实心方块"
            );
        }
    }

    #[test]
    fn soft_break_list_alignment_inherits_depth_only_for_indented_list_continuations() {
        use super::soft_break_list_alignment;

        // 1. 深层嵌套列表（4 层）Shift+Enter 后的空白续行继承深度 4 并隐藏全部续行缩进。
        let deep = "- a\n  - b\n    - c\n      - d\n        ";
        let doc = pumice_core::Document::new(deep);
        let md = pumice_core::Markdown::parse(deep);
        let ls = doc.line_start(4);
        let le = doc.line_end(4);
        assert_eq!(
            soft_break_list_alignment(&doc, &md, 4, &doc.slice(ls..le), ls, le, None),
            Some((4, ls..le))
        );

        // 2. 有序列表 Shift+Enter 后的空白续行继承深度 1。
        let ol = "1. 第一项\n   \n2. 第二项";
        let doc_ol = pumice_core::Document::new(ol);
        let md_ol = pumice_core::Markdown::parse(ol);
        let ls = doc_ol.line_start(1);
        let le = doc_ol.line_end(1);
        assert_eq!(
            soft_break_list_alignment(&doc_ol, &md_ol, 1, &doc_ol.slice(ls..le), ls, le, None),
            Some((1, ls..le))
        );

        // 3. 引用内列表 Shift+Enter 后的 `>   ` 续行继承深度 1 且仅隐藏 `> ` 之后的缩进空白。
        let ql = "> - item\n>   ";
        let doc_ql = pumice_core::Document::new(ql);
        let md_ql = pumice_core::Markdown::parse(ql);
        let ls = doc_ql.line_start(1);
        let le = doc_ql.line_end(1);
        assert_eq!(
            soft_break_list_alignment(&doc_ql, &md_ql, 1, &doc_ql.slice(ls..le), ls, le, None),
            Some((1, (ls + 2)..le))
        );

        // 4. Ctrl+Enter 插入的独立空段落（`"- a\n\n"`）无缩进空白，不继承列表层级。
        let ctrl_enter = "- a\n\n";
        let doc_ce = pumice_core::Document::new(ctrl_enter);
        let md_ce = pumice_core::Markdown::parse(ctrl_enter);
        let ls = doc_ce.line_start(2);
        let le = doc_ce.line_end(2);
        assert_eq!(
            soft_break_list_alignment(&doc_ce, &md_ce, 2, &doc_ce.slice(ls..le), ls, le, None),
            None
        );

        // 5. 松散列表项内可见空子段（跨至多 1 行裸空行或引用 `>` 分隔行）准确继承所属父项深度。
        let loose_empty = "- p\n\n  ";
        let doc_le = pumice_core::Document::new(loose_empty);
        let md_le = pumice_core::Markdown::parse(loose_empty);
        let ls = doc_le.line_start(2);
        let le = doc_le.line_end(2);
        assert_eq!(
            soft_break_list_alignment(&doc_le, &md_le, 2, &doc_le.slice(ls..le), ls, le, None),
            Some((1, ls..le))
        );

        let quoted_loose_empty = "> - p\n>\n>   ";
        let doc_qle = pumice_core::Document::new(quoted_loose_empty);
        let md_qle = pumice_core::Markdown::parse(quoted_loose_empty);
        let ls = doc_qle.line_start(2);
        let le = doc_qle.line_end(2);
        assert_eq!(
            soft_break_list_alignment(&doc_qle, &md_qle, 2, &doc_qle.slice(ls..le), ls, le, None),
            Some((1, (ls + 2)..le))
        );

        // 嵌套子项退包回外层父项空子段（`- a\n  - b\n\n  `）：跳过 `  - b` 继承父项深度 1。
        let parent_empty = "- a\n  - b\n\n  ";
        let doc_pe = pumice_core::Document::new(parent_empty);
        let md_pe = pumice_core::Markdown::parse(parent_empty);
        let ls = doc_pe.line_start(3);
        let le = doc_pe.line_end(3);
        assert_eq!(
            soft_break_list_alignment(&doc_pe, &md_pe, 3, &doc_pe.slice(ls..le), ls, le, None),
            Some((1, ls..le))
        );

        // 被可见顶层空段（3 行裸空行）隔断后不误继承列表深度。
        let detached = "- a\n\n\n\n  ";
        let doc_det = pumice_core::Document::new(detached);
        let md_det = pumice_core::Markdown::parse(detached);
        let ls = doc_det.line_start(4);
        let le = doc_det.line_end(4);
        assert_eq!(
            soft_break_list_alignment(&doc_det, &md_det, 4, &doc_det.slice(ls..le), ls, le, None),
            None
        );
    }

    #[test]
    fn resolve_live_list_alignment_fixes_nested_soft_break_with_following_siblings_and_ime() {
        use super::resolve_live_list_alignment;

        // 1. 第 3 层无序列表后接同级第 3 层兄弟项：解析深度因外层包裹为 2，软换行必须仍对齐到 3。
        let l3_same_sib = "- a\n  - b\n    - c\n      \n    - d";
        let doc = pumice_core::Document::new(l3_same_sib);
        let md = pumice_core::Markdown::parse(l3_same_sib);
        let ls = doc.line_start(3);
        let le = doc.line_end(3);
        let line_text = doc.slice(ls..le);
        assert_eq!(md.item_depth_on_line(ls, &line_text), 2);
        assert_eq!(
            resolve_live_list_alignment(&doc, &md, 3, &line_text, ls, le, true, None),
            (3, Some(ls..le))
        );
        // 可见的纯缩进列表空续行（含多次 Shift+Enter 产生的上方可见空段）同样对齐到真实嵌套深度 3。
        assert_eq!(
            resolve_live_list_alignment(&doc, &md, 3, &line_text, ls, le, false, None),
            (3, Some(ls..le))
        );

        // 2. 第 3 层与第 4 层无序列表后接第 2 层外层兄弟项：解析深度为 1，软换行必须分别对齐到 3 与 4。
        let l3_outer_sib = "- a\n  - b\n    - c\n      \n  - b2";
        let doc3 = pumice_core::Document::new(l3_outer_sib);
        let md3 = pumice_core::Markdown::parse(l3_outer_sib);
        let ls3 = doc3.line_start(3);
        let le3 = doc3.line_end(3);
        let text3 = doc3.slice(ls3..le3);
        assert_eq!(md3.item_depth_on_line(ls3, &text3), 1);
        assert_eq!(
            resolve_live_list_alignment(&doc3, &md3, 3, &text3, ls3, le3, true, None),
            (3, Some(ls3..le3))
        );

        let l4_outer_sib = "- a\n  - b\n    - c\n      - d\n        \n  - b2";
        let doc4 = pumice_core::Document::new(l4_outer_sib);
        let md4 = pumice_core::Markdown::parse(l4_outer_sib);
        let ls4 = doc4.line_start(4);
        let le4 = doc4.line_end(4);
        let text4 = doc4.slice(ls4..le4);
        assert_eq!(md4.item_depth_on_line(ls4, &text4), 1);
        assert_eq!(
            resolve_live_list_alignment(&doc4, &md4, 4, &text4, ls4, le4, true, None),
            (4, Some(ls4..le4))
        );

        // 3. 第 2 层后接第 2 层兄弟项、连续两次 Shift+Enter、Tab 缩进与含 `>` 字符正文。
        let l2_sib = "- a\n  - b\n    \n  - b2";
        let doc2 = pumice_core::Document::new(l2_sib);
        let md2 = pumice_core::Markdown::parse(l2_sib);
        let ls2 = doc2.line_start(2);
        let le2 = doc2.line_end(2);
        assert_eq!(
            resolve_live_list_alignment(&doc2, &md2, 2, &doc2.slice(ls2..le2), ls2, le2, true, None),
            (2, Some(ls2..le2))
        );

        let dbl_sb = "- a\n  - b\n    - c > d\n      \n      \n  - b2";
        let doc_dbl = pumice_core::Document::new(dbl_sb);
        let md_dbl = pumice_core::Markdown::parse(dbl_sb);
        let ls_dbl = doc_dbl.line_start(4);
        let le_dbl = doc_dbl.line_end(4);
        assert_eq!(
            resolve_live_list_alignment(
                &doc_dbl,
                &md_dbl,
                4,
                &doc_dbl.slice(ls_dbl..le_dbl),
                ls_dbl,
                le_dbl,
                true,
                None
            ),
            (3, Some(ls_dbl..le_dbl))
        );

        let tab_l3 = "- a\n\t- b\n\t\t- c\n\t\t\t\n\t- b2";
        let doc_tab = pumice_core::Document::new(tab_l3);
        let md_tab = pumice_core::Markdown::parse(tab_l3);
        let ls_tab = doc_tab.line_start(3);
        let le_tab = doc_tab.line_end(3);
        assert_eq!(
            resolve_live_list_alignment(
                &doc_tab,
                &md_tab,
                3,
                &doc_tab.slice(ls_tab..le_tab),
                ls_tab,
                le_tab,
                true,
                None
            ),
            (3, Some(ls_tab..le_tab))
        );

        // 4. 有序列表、任务列表与引用内第 3 层列表。
        let ol_l3 = "1. a\n   1. b\n      1. c\n         \n   2. b2";
        let doc_ol = pumice_core::Document::new(ol_l3);
        let md_ol = pumice_core::Markdown::parse(ol_l3);
        let ls_ol = doc_ol.line_start(3);
        let le_ol = doc_ol.line_end(3);
        assert_eq!(
            resolve_live_list_alignment(
                &doc_ol,
                &md_ol,
                3,
                &doc_ol.slice(ls_ol..le_ol),
                ls_ol,
                le_ol,
                true,
                None
            ),
            (3, Some(ls_ol..le_ol))
        );

        let task_l3 = "- [ ] a\n  - [ ] b\n    - [ ] c\n      \n  - [ ] b2";
        let doc_task = pumice_core::Document::new(task_l3);
        let md_task = pumice_core::Markdown::parse(task_l3);
        let ls_task = doc_task.line_start(3);
        let le_task = doc_task.line_end(3);
        assert_eq!(
            resolve_live_list_alignment(
                &doc_task,
                &md_task,
                3,
                &doc_task.slice(ls_task..le_task),
                ls_task,
                le_task,
                true,
                None
            ),
            (3, Some(ls_task..le_task))
        );

        let quote_l3 = "> - a\n>   - b\n>     - c > d\n>       \n>   - b2";
        let doc_ql = pumice_core::Document::new(quote_l3);
        let md_ql = pumice_core::Markdown::parse(quote_l3);
        let ls_ql = doc_ql.line_start(3);
        let le_ql = doc_ql.line_end(3);
        assert_eq!(
            resolve_live_list_alignment(
                &doc_ql,
                &md_ql,
                3,
                &doc_ql.slice(ls_ql..le_ql),
                ls_ql,
                le_ql,
                true,
                None
            ),
            (3, Some((ls_ql + 2)..le_ql))
        );

        // 5. IME 预编辑态：syntax 尚未重解析，但仍保持深度 3 并仅隐藏前导 6 空格。
        let ime_base = "- a\n  - b\n    - c\n      \n  - b2";
        let mut md_ime = pumice_core::Markdown::parse(ime_base);
        let insert_at = pumice_core::Document::new(ime_base).line_end(3);
        md_ime.shift_for_composition(insert_at, 0, 2);
        let doc_ime = pumice_core::Document::new(ime_base).overlay(insert_at..insert_at, "ni");
        let ls_ime = doc_ime.line_start(3);
        let le_ime = doc_ime.line_end(3);
        let marked = insert_at..(insert_at + 2);
        assert_eq!(
            resolve_live_list_alignment(
                &doc_ime,
                &md_ime,
                3,
                &doc_ime.slice(ls_ime..le_ime),
                ls_ime,
                le_ime,
                true,
                Some(&marked)
            ),
            (3, Some(ls_ime..insert_at))
        );

        // 6. 外层续段（第 3 层之后隔空行回到第 1 层续段）按 Shift+Enter 保持深度 1，不误吸第 3 层；
        // 无空行时的 lazy continuation 本身归属第 3 层，则与上一行保持一致。
        let outer_cont = "- a\n  - b\n    - c\n\n  outer\n  \n- a2";
        let doc_oc = pumice_core::Document::new(outer_cont);
        let md_oc = pumice_core::Markdown::parse(outer_cont);
        assert_eq!(
            md_oc.item_depth_on_line(doc_oc.line_start(4), &doc_oc.slice(doc_oc.line_start(4)..doc_oc.line_end(4))),
            1
        );
        let ls_oc = doc_oc.line_start(5);
        let le_oc = doc_oc.line_end(5);
        assert_eq!(
            resolve_live_list_alignment(
                &doc_oc,
                &md_oc,
                5,
                &doc_oc.slice(ls_oc..le_oc),
                ls_oc,
                le_oc,
                true,
                None
            ),
            (1, Some(ls_oc..le_oc))
        );

        // 7. 3x/4x Shift+Enter 时，上方非光标行的可见纯缩进空段（is_soft_break_line = false）同样对齐至真实嵌套深度。
        let multi_sb = "- a\n  - b\n    - c\n      \n      \n      \n  - b2";
        let doc_ms = pumice_core::Document::new(multi_sb);
        let md_ms = pumice_core::Markdown::parse(multi_sb);
        let ls_ms = doc_ms.line_start(4);
        let le_ms = doc_ms.line_end(4);
        assert_eq!(
            resolve_live_list_alignment(
                &doc_ms,
                &md_ms,
                4,
                &doc_ms.slice(ls_ms..le_ms),
                ls_ms,
                le_ms,
                false,
                None
            ),
            (3, Some(ls_ms..le_ms))
        );
    }
}
