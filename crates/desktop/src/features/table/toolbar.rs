//! 表格选中后浮出的对齐、行列增删与源码切换悬浮工具条。

use std::ops::Range;

use gpui::{prelude::*, *};
use pumice_core::{Alignment, Table};

use super::{TableHost, actions, state::GridSelection};
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Divider, IconButton, IconButtonSize, anim, icons,
    theme::ActiveTheme,
};

pub fn render_floating_toolbar<H: TableHost>(
    host: &H,
    range: &Range<usize>,
    table: &Table,
    selected: GridSelection,
    entity: &Entity<H>,
    cx: &App,
) -> Option<AnyElement> {
    if range.end > host.doc_len() {
        return None;
    }
    let theme = *cx.theme();
    let ov = &theme.overlay;
    let column = selected.head.1.min(table.alignment.len().saturating_sub(1));
    let current_align = table.alignment.get(column).copied().unwrap_or(Alignment::None);
    let can_del_row = table.rows.len() > 2;
    let can_del_col = table.alignment.len() > 1;
    let header_active = selected.head.0 == 0;

    let owner = entity.clone();
    let align_btn = |id: &'static str, icon: &'static str, align: Alignment| {
        let is_active = current_align == align;
        let o = owner.clone();
        IconButton::new(id, icon)
            .size(IconButtonSize::Md)
            .icon_size(14.)
            .floating_dark()
            .active(is_active)
            .stop_propagation()
            .on_click(move |_, window, cx| {
                o.update(cx, |this, cx| {
                    actions::grid_change(this, window, cx, |t, sel| {
                        let col = sel.head.1.min(t.alignment.len().saturating_sub(1));
                        let next = if t.alignment[col] == align {
                            Alignment::None
                        } else {
                            align
                        };
                        t.set_alignment(col, next);
                    });
                });
            })
    };

    let text_btn = |id: &'static str,
                    label: &'static str,
                    enabled: bool,
                    action: fn(&mut H, &mut Window, &mut Context<H>)| {
        let o = owner.clone();
        Button::new(id, label)
            .variant(ButtonVariant::FloatingDark)
            .size(ButtonSize::Xs)
            .disabled(!enabled)
            .stop_propagation()
            .on_click(move |_, window, cx| {
                o.update(cx, |this, cx| action(this, window, cx));
            })
    };

    let del_range = range.clone();
    let owner_del = owner.clone();
    let delete_table_btn = IconButton::new("grid-delete-table", icons::TRASH)
        .size(IconButtonSize::Md)
        .icon_size(14.)
        .floating_dark()
        .danger(true)
        .stop_propagation()
        .on_click(move |_, window, cx| {
            let r = del_range.clone();
            owner_del.update(cx, |this, cx| {
                actions::grid_delete_table(this, r, window, cx);
            });
        });

    let bar = div()
        .id("grid-floating-toolbar")
        .flex()
        .items_center()
        .gap(px(2.))
        .p(px(4.))
        .rounded(px(8.))
        .bg(ov.floating_bar_bg)
        .border_1()
        .border_color(ov.floating_bar_border)
        .shadow(theme.shadow_floating_bar())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(align_btn("grid-align-left", icons::ALIGN_LEFT, Alignment::Left))
        .child(align_btn(
            "grid-align-center",
            icons::ALIGN_CENTER,
            Alignment::Center,
        ))
        .child(align_btn("grid-align-right", icons::ALIGN_RIGHT, Alignment::Right))
        .child(Divider::vertical(14.).mx(2.).floating_dark())
        .child(text_btn("grid-add-row", "+行", true, actions::grid_insert_row))
        .child(text_btn("grid-add-col", "+列", true, actions::grid_insert_column))
        .child(Divider::vertical(14.).mx(2.).floating_dark())
        .child(text_btn(
            "grid-del-row",
            "删行",
            can_del_row && !header_active,
            actions::grid_remove_row,
        ))
        .child(text_btn(
            "grid-del-col",
            "删列",
            can_del_col,
            actions::grid_remove_column,
        ))
        .child(Divider::vertical(14.).mx(2.).floating_dark())
        .child(text_btn(
            "grid-source",
            "源码",
            true,
            actions::grid_toggle_source,
        ))
        .child(delete_table_btn);

    let toolbar_gen = host.table_state().toolbar_gen;
    Some(
        bar.with_animation(
            ("grid-toolbar", toolbar_gen),
            anim::eased(anim::TOOLBAR),
            move |el, delta| el.mt(px(4. * (1. - delta))).opacity(delta),
        )
        .into_any_element(),
    )
}
