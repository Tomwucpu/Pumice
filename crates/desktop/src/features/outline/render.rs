//! 大纲面板视图渲染、折叠箭头动画与可见窗口虚拟化。

use std::time::Instant;

use gpui::{
    AnyElement, Context, CursorStyle, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px, radians,
};

use super::{
    OutlineEvent, OutlineView,
    model::{Entry, OutlineState, children, has_children, subtree_end},
};
use crate::ui::{
    EmptyState, ListRow,
    actions::{PageDown, PageUp},
    anim, icons,
    theme::{ActiveTheme, Theme, fade, metrics, mix},
};

const SETTLED_EPSILON: f32 = 1e-4;
const ROW_GAP: f32 = 1.0;
const ROW_PITCH: f32 = metrics::TOC_ROW_H + ROW_GAP;
const VIEWPORT_OVERSCAN_PX: f32 = 240.0;
const FALLBACK_VIEWPORT_H: f32 = 900.0;

enum OutlineSlice {
    /// 静止状态下的单条可见标题行（固定高度 `ROW_PITCH`）。
    Row { index: usize, y: f32 },
    /// 正在执行折叠/展开过渡的子树容器（保留高度裁切与透明度补间）。
    AnimatedNode { index: usize, y: f32, height: f32 },
}

impl OutlineSlice {
    fn y(&self) -> f32 {
        match *self {
            Self::Row { y, .. } | Self::AnimatedNode { y, .. } => y,
        }
    }

    fn height(&self) -> f32 {
        match *self {
            Self::Row { .. } => ROW_PITCH,
            Self::AnimatedNode { height, .. } => height,
        }
    }
}

/// 展平当前可见的大纲条目；静止态按单行平铺，仅对正在折叠动画中的节点保留子树包裹。
fn collect_visible_slices(entries: &[Entry], state: &OutlineState) -> (Vec<OutlineSlice>, f32) {
    let mut slices = Vec::with_capacity(entries.len().min(256));
    let mut y = 0.0f32;
    let mut idx = 0usize;
    while idx < entries.len() {
        let kids = has_children(entries, idx);
        let open = state.open_progress(idx);
        if kids && open > SETTLED_EPSILON && open < 1.0 - SETTLED_EPSILON {
            let sub_h = state.animated_subtree_height(entries, idx, ROW_PITCH);
            let h = ROW_PITCH + sub_h;
            slices.push(OutlineSlice::AnimatedNode {
                index: idx,
                y,
                height: h,
            });
            y += h;
            idx = subtree_end(entries, idx);
            continue;
        }
        slices.push(OutlineSlice::Row { index: idx, y });
        y += ROW_PITCH;
        if kids && open <= SETTLED_EPSILON {
            idx = subtree_end(entries, idx);
        } else {
            idx += 1;
        }
    }
    (slices, y)
}

pub(super) fn render_outline(
    view: &mut OutlineView,
    window: &mut Window,
    cx: &mut Context<OutlineView>,
) -> AnyElement {
    view.scroll.advance(window);

    let inner: AnyElement = if view.entries.is_empty() {
        EmptyState::new("此文档没有标题")
            .padding(10., 14.)
            .into_any_element()
    } else {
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
        let (slices, total_h) = collect_visible_slices(entries, state);

        let handle = view.scroll.handle();
        let scroll_y = (-f32::from(handle.offset().y)).max(0.0);
        let raw_vp_h = f32::from(handle.bounds().size.height);
        let vp_h = if raw_vp_h > 1.0 {
            raw_vp_h
        } else {
            FALLBACK_VIEWPORT_H
        };
        let vis_top = (scroll_y - VIEWPORT_OVERSCAN_PX).max(0.0);
        let vis_bottom = scroll_y + vp_h + VIEWPORT_OVERSCAN_PX;

        let first = slices.partition_point(|s| s.y() + s.height() < vis_top);
        let last = slices.partition_point(|s| s.y() <= vis_bottom);

        let top_spacer = slices.get(first).map_or(total_h, OutlineSlice::y);
        let rendered_end_y = if last > first {
            let tail = &slices[last - 1];
            tail.y() + tail.height()
        } else {
            top_spacer
        };
        let bottom_spacer = (total_h - rendered_end_y).max(0.0);

        let mut list = div().flex().flex_col();
        if top_spacer > 0.5 {
            list = list.child(div().h(px(top_spacer)).flex_shrink_0());
        }
        for slice in &slices[first..last] {
            match *slice {
                OutlineSlice::Row { index, .. } => {
                    list = list.child(
                        div()
                            .pb(px(ROW_GAP))
                            .child(render_row(index, &entries[index], entries, state, theme, cx)),
                    );
                }
                OutlineSlice::AnimatedNode { index, .. } => {
                    list = list.child(
                        div()
                            .pb(px(ROW_GAP))
                            .child(render_node(entries, state, index, theme, cx)),
                    );
                }
            }
        }
        if bottom_spacer > 0.5 {
            list = list.child(div().h(px(bottom_spacer)).flex_shrink_0());
        }
        list.into_any_element()
    };

    let scroll_box = div()
        .id("outline-scroll")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .track_scroll(view.scroll.handle())
        .px(px(8.))
        .pb(px(16.))
        .on_action(cx.listener(|this, _: &PageUp, _, cx| {
            if this.scroll.page_scroll(-1.0) {
                cx.notify();
            }
        }))
        .on_action(cx.listener(|this, _: &PageDown, _, cx| {
            if this.scroll.page_scroll(1.0) {
                cx.notify();
            }
        }))
        .child(inner);

    div()
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .child(scroll_box)
        .child(view.scroll.capture_wheel())
        .into_any_element()
}

/// 递归渲染正在折叠过渡中的标题节点：标题行 + 高度与透明度同步过渡的子项容器。
fn render_node(
    entries: &[Entry],
    state: &OutlineState,
    index: usize,
    theme: Theme,
    cx: &mut Context<OutlineView>,
) -> AnyElement {
    let row = render_row(index, &entries[index], entries, state, theme, cx);
    let kids = children(entries, index);
    if kids.is_empty() {
        return row;
    }

    let open = state.open_progress(index);
    if open <= SETTLED_EPSILON {
        return row;
    }

    let mut body = div().flex().flex_col().gap(px(ROW_GAP));
    for child in kids {
        body = body.child(render_node(entries, state, child, theme, cx));
    }
    if open < 1.0 - SETTLED_EPSILON {
        let height = state.animated_subtree_height(entries, index, ROW_PITCH);
        body = body
            .overflow_hidden()
            .h(px(height))
            .opacity(0.2 + 0.8 * open);
    }

    div()
        .flex()
        .flex_col()
        .gap(px(ROW_GAP))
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
    let has_kids = has_children(entries, index);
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
        if has_kids {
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
