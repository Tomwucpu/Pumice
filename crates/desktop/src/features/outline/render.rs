//! 大纲面板视图渲染与折叠箭头动画。

use std::time::Instant;

use gpui::{
    AnyElement, Context, CursorStyle, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px, radians,
};

use super::{
    OutlineEvent, OutlineView,
    model::{Entry, OutlineState, children, has_children, roots},
};
use crate::ui::{
    EmptyState, ListRow, anim, icons,
    theme::{ActiveTheme, Theme, fade, metrics, mix},
};

const SETTLED_EPSILON: f32 = 1e-4;

pub(super) fn render_outline(
    view: &mut OutlineView,
    window: &mut Window,
    cx: &mut Context<OutlineView>,
) -> AnyElement {
    if view.entries.is_empty() {
        return EmptyState::new("此文档没有标题")
            .padding(10., 14.)
            .into_any_element();
    }

    let now = Instant::now();
    view.state.sync(&view.entries);
    let active = view.state.resolve_active(&view.entries, view.top_offset);
    view.state.update_active(active, now);
    if view.state.advance(now) {
        window.request_animation_frame();
    }

    let theme = *cx.theme();
    let entries = &view.entries;
    let state = &view.state;
    let mut list = div().flex().flex_col().gap(px(1.));
    for index in roots(entries) {
        list = list.child(render_node(entries, state, index, theme, cx));
    }
    list.into_any_element()
}

/// 递归渲染标题节点：标题行 + 高度与透明度同步过渡的子项容器。
fn render_node(
    entries: &[Entry],
    state: &OutlineState,
    index: usize,
    theme: Theme,
    cx: &mut Context<OutlineView>,
) -> AnyElement {
    let row = render_row(index, &entries[index], entries, state, theme, cx);
    let children = children(entries, index);
    if children.is_empty() {
        return row;
    }

    let open = state.open_progress(index);
    if open <= SETTLED_EPSILON {
        return row;
    }

    let mut body = div().flex().flex_col().gap(px(1.));
    for child in children {
        body = body.child(render_node(entries, state, child, theme, cx));
    }
    if open < 1.0 - SETTLED_EPSILON {
        let height = state.animated_subtree_height(entries, index, metrics::TOC_ROW_H + 1.0);
        body = body
            .overflow_hidden()
            .h(px(height))
            .opacity(0.2 + 0.8 * open);
    }

    div()
        .flex()
        .flex_col()
        .gap(px(1.))
        .child(row)
        .child(body)
        .into_any_element()
}

fn render_row(
    index: usize,
    entry: &Entry,
    entries: &[Entry],
    state: &OutlineState,
    theme: Theme,
    cx: &mut Context<OutlineView>,
) -> AnyElement {
    let collapsible = state.collapsible();
    let has_children = has_children(entries, index);
    let indent = if collapsible {
        2. + f32::from(entry.level.saturating_sub(1)) * 16.
    } else {
        6. + f32::from(entry.level.saturating_sub(1)) * 16.
    };
    let (size, base_color, base_weight) = match entry.level {
        1 => (px(13.), theme.text.primary, FontWeight(550.)),
        2 => (px(12.5), theme.text.secondary, FontWeight::NORMAL),
        _ => (px(12.5), theme.text.muted, FontWeight::NORMAL),
    };

    let open = state.open_progress(index);
    let hover = state.hover_progress(index);
    let fold_hover = state.fold_hover_progress(index);
    let active = state.active_progress(index);
    let lit = active.max(hover);
    let text_color = mix(base_color, theme.text.primary, lit);
    let weight = if active > 0.5 || entry.level == 1 {
        FontWeight(550.)
    } else {
        base_weight
    };
    let offset = entry.start;

    let toggle = collapsible.then(|| {
        if has_children {
            render_fold_toggle(index, open, hover, fold_hover, theme, cx)
        } else {
            div().w(px(16.)).h(px(16.)).flex_shrink_0().into_any_element()
        }
    });

    let entity = cx.entity();
    let hover_entity = entity.clone();
    let click_entity = entity;

    let mut row = ListRow::new(("outline", index))
        .height(metrics::TOC_ROW_H)
        .pl(indent)
        .pr(6.)
        .gap(0.)
        .active_progress(active)
        // 悬停底色在激活时让位给下层选中色，避免两层叠色偏暗。
        .hover_progress(hover * (1.0 - active))
        .on_hover(move |hovered, _, cx| {
            hover_entity.update(cx, |this, cx| {
                if this.state.set_row_hover(index, *hovered, Instant::now()) {
                    cx.notify();
                }
            });
        })
        .on_click(move |_, _, cx| {
            click_entity.update(cx, |this, cx| {
                this.state.select(index);
                this.state.expand(&this.entries, index, Instant::now());
                cx.emit(OutlineEvent::JumpTo(offset));
                cx.notify();
            });
        });

    if let Some(toggle) = toggle {
        row = row.child(toggle);
    }

    row.child(
        div()
            .flex_1()
            .min_w(px(0.))
            .px(px(4.))
            .truncate()
            .text_size(size)
            .font_weight(weight)
            .text_color(text_color)
            .child(entry.title.clone()),
    )
    .into_any_element()
}

fn render_fold_toggle(
    index: usize,
    open: f32,
    row_hover: f32,
    fold_hover: f32,
    theme: Theme,
    cx: &mut Context<OutlineView>,
) -> AnyElement {
    let angle = anim::lerp(-90., 0., open);
    let emphasis = (1.0 - open).max(row_hover).max(fold_hover);
    let opacity = anim::lerp(0.55, 1.0, emphasis);
    let base = mix(theme.text.muted, theme.text.secondary, emphasis);
    let color = mix(base, theme.text.primary, fold_hover);

    let mut icon = icons::icon(icons::CHEVRON_DOWN, 9., fade(color, opacity));
    if angle.abs() > 0.01 {
        icon = icon.with_rotation(radians(angle.to_radians()));
    }

    div()
        .id(("fold", index))
        .w(px(16.))
        .h(px(16.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .cursor(CursorStyle::PointingHand)
        .rounded(px(4.))
        .bg(fade(theme.states.hover, fold_hover))
        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
            if this.state.set_fold_hover(index, *hovered, Instant::now()) {
                cx.notify();
            }
        }))
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.state
                .toggle_fold(&this.entries, index, Instant::now());
            cx.notify();
        }))
        .child(icon)
        .into_any_element()
}
