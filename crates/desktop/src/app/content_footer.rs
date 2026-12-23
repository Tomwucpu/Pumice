//! 内容区独立底部栏（参考 Typora 1.14.9）：响应式底栏、源码模式切换、瞬态保存/冲突提示与字数统计浮层。

use std::{cell::Cell, f32::consts::PI, rc::Rc};

use gpui::{
    AnimationExt, AnyElement, App, Bounds, Context, CursorStyle, Entity, FontWeight,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, Radians,
    StatefulInteractiveElement, Styled, canvas, div, prelude::FluentBuilder as _, px,
};
use pumice_storage::ShortcutCommandId;

use super::Workspace;
use crate::features::editor::{DocStats, SelectionStats};
use crate::ui::{
    AppShortcuts, Divider, IconButton, IconButtonSize, MenuSurface, anim, attach_anchored_tooltip,
    icons,
    theme::{ActiveTheme, fade, metrics},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WordCountMetric {
    #[default]
    Words,
    Chars,
    Lines,
    ReadTime,
}

#[derive(Default)]
pub struct ContentFooterState {
    pub hovered: bool,
    pub word_count_open: bool,
    pub word_count_gen: usize,
    pub metric: WordCountMetric,
    pub trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl ContentFooterState {
    pub fn set_hovered(&mut self, hovered: bool, cx: &mut Context<Workspace>) {
        if self.hovered != hovered {
            self.hovered = hovered;
            cx.notify();
        }
    }

    pub fn toggle_word_count(&mut self, cx: &mut Context<Workspace>) {
        if self.word_count_open {
            self.word_count_open = false;
        } else {
            self.word_count_gen += 1;
            self.word_count_open = true;
        }
        cx.notify();
    }

    pub fn close_word_count(&mut self, cx: &mut Context<Workspace>) -> bool {
        if !self.word_count_open {
            return false;
        }
        self.word_count_open = false;
        cx.notify();
        true
    }

    pub fn select_metric(&mut self, metric: WordCountMetric, cx: &mut Context<Workspace>) {
        self.metric = metric;
        self.word_count_open = false;
        cx.notify();
    }
}

pub struct ContentFooterProps {
    pub stats: DocStats,
    pub lines: usize,
    pub selection: Option<SelectionStats>,
    pub source_mode: bool,
    pub preview_mode: bool,
    pub dirty: bool,
    pub saving: bool,
    pub conflict: bool,
    pub wide: bool,
    pub words_per_minute: u16,
}

pub fn format_read_time(words: usize, words_per_minute: u16) -> String {
    let wpm = words_per_minute.max(1) as f32;
    let minutes = (words as f32 / wpm).round() as usize;
    if minutes == 0 {
        "≤ 1 分钟".to_string()
    } else {
        format!("{minutes} 分钟")
    }
}

pub fn format_footer_metric(
    metric: WordCountMetric,
    stats: DocStats,
    lines: usize,
    selection: Option<SelectionStats>,
    words_per_minute: u16,
) -> String {
    match metric {
        WordCountMetric::Words => match selection {
            Some(sel) if sel.words > 0 => format!("{} / {} 词", sel.words, stats.words),
            _ => format!("{} 词", stats.words),
        },
        WordCountMetric::Chars => match selection {
            Some(sel) if sel.chars > 0 => format!("{} / {} 字符", sel.chars, stats.chars),
            _ => format!("{} 字符", stats.chars),
        },
        WordCountMetric::Lines => format!("{lines} 行"),
        WordCountMetric::ReadTime => format_read_time(stats.words, words_per_minute),
    }
}

pub fn render_content_footer(
    props: &ContentFooterProps,
    state: &ContentFooterState,
    entity: &Entity<Workspace>,
    cx: &mut App,
) -> AnyElement {
    let theme = *cx.theme();
    let owner_hover = entity.clone();
    let owner_source = entity.clone();
    let owner_preview = entity.clone();
    let owner_word_count = entity.clone();

    let source_toggle: AnyElement = if props.source_mode {
        let btn = div()
            .id("cf-source-toggle")
            .h(px(22.))
            .px(px(8.))
            .rounded(px(5.))
            .bg(theme.states.hover)
            .cursor(CursorStyle::PointingHand)
            .flex()
            .items_center()
            .gap(px(5.))
            .text_size(px(11.5))
            .text_color(theme.accent.primary)
            .hover(move |s| s.bg(theme.states.active))
            .on_click(move |_, window, cx| {
                owner_source.update(cx, |this, cx| this.toggle_source_mode(window, cx));
            })
            .child(icons::icon(icons::MODE, 12.5, theme.accent.primary))
            .child("退出源码模式");

        attach_anchored_tooltip(
            btn,
            "cf-source-toggle".into(),
            cx.tooltip_with_shortcut("退出源码模式", ShortcutCommandId::ViewToggleSource),
            cx,
        )
        .into_any_element()
    } else {
        IconButton::new("cf-source-toggle", icons::MODE)
            .size(IconButtonSize::Sm)
            .tooltip(cx.tooltip_with_shortcut("切换到源码模式", ShortcutCommandId::ViewToggleSource))
            .on_click(move |_, window, cx| {
                owner_source.update(cx, |this, cx| this.toggle_source_mode(window, cx));
            })
            .into_any_element()
    };

    let preview_toggle: AnyElement = if props.preview_mode {
        let btn = div()
            .id("cf-preview-toggle")
            .h(px(22.))
            .px(px(8.))
            .rounded(px(5.))
            .bg(theme.states.hover)
            .cursor(CursorStyle::PointingHand)
            .flex()
            .items_center()
            .gap(px(5.))
            .text_size(px(11.5))
            .text_color(theme.accent.primary)
            .hover(move |s| s.bg(theme.states.active))
            .on_click(move |_, window, cx| {
                owner_preview.update(cx, |this, cx| this.toggle_preview_mode(window, cx));
            })
            .child(icons::icon(icons::EYE, 12.5, theme.accent.primary))
            .child("退出预览模式");

        attach_anchored_tooltip(
            btn,
            "cf-preview-toggle".into(),
            cx.tooltip_with_shortcut("退出预览模式", ShortcutCommandId::ViewTogglePreviewMode),
            cx,
        )
        .into_any_element()
    } else {
        IconButton::new("cf-preview-toggle", icons::EYE)
            .size(IconButtonSize::Sm)
            .tooltip(cx.tooltip_with_shortcut(
                "切换到预览模式",
                ShortcutCommandId::ViewTogglePreviewMode,
            ))
            .on_click(move |_, window, cx| {
                owner_preview.update(cx, |this, cx| this.toggle_preview_mode(window, cx));
            })
            .into_any_element()
    };

    let transient_status: Option<AnyElement> = if props.saving {
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .text_size(px(11.5))
                .text_color(theme.text.muted)
                .child(
                    div()
                        .w(px(6.))
                        .h(px(6.))
                        .rounded_full()
                        .bg(theme.accent.primary)
                        .with_animation("save-pulse", anim::pulse(), |el, delta| {
                            el.opacity(delta)
                        }),
                )
                .child("正在保存…")
                .into_any_element(),
        )
    } else if props.dirty {
        let dot = div()
            .id("cf-dirty-dot")
            .w(px(6.))
            .h(px(6.))
            .rounded_full()
            .bg(theme.accent.primary);
        Some(
            attach_anchored_tooltip(dot, "cf-dirty-dot".into(), "未保存修改".into(), cx)
                .into_any_element(),
        )
    } else {
        None
    };

    let left_group = div()
        .flex()
        .items_center()
        .gap(px(8.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(source_toggle)
        .child(preview_toggle)
        .when_some(transient_status, |el, status| el.child(status))
        .when(props.conflict, |el| {
            el.child(
                div()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(4.))
                    .bg(fade(theme.accent.danger, 0.12))
                    .text_size(px(11.5))
                    .text_color(theme.accent.danger)
                    .child("磁盘文件已变化"),
            )
        });

    let wc_label = format_footer_metric(
        state.metric,
        props.stats,
        props.lines,
        props.selection,
        props.words_per_minute,
    );
    let show_expand = state.hovered || state.word_count_open;
    let trigger_bounds = state.trigger_bounds.clone();
    let wc_btn = div()
        .id("cf-word-count")
        .relative()
        .h(px(24.))
        .px(px(8.))
        .rounded(px(5.))
        .cursor(CursorStyle::PointingHand)
        .flex()
        .items_center()
        .gap(px(3.))
        .text_size(px(11.5))
        .when(state.word_count_open, |el| {
            el.bg(theme.states.hover).text_color(theme.text.primary)
        })
        .when(!state.word_count_open, |el| {
            el.text_color(if state.hovered {
                theme.text.secondary
            } else {
                theme.text.muted
            })
            .hover(move |s| s.bg(theme.states.hover).text_color(theme.text.primary))
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            owner_word_count.update(cx, |this, cx| this.content_footer.toggle_word_count(cx));
        })
        .child(
            canvas(
                move |bounds, _, _| {
                    trigger_bounds.set(bounds);
                },
                |_, _, _, _| (),
            )
            .absolute()
            .inset_0(),
        )
        .child(wc_label)
        .child(
            div()
                .flex()
                .items_center()
                .opacity(if show_expand { 0.85 } else { 0.0 })
                .child(icons::inherit(icons::CHEVRON_DOWN, 10.).with_rotation(Radians(PI))),
        );

    let right_group: AnyElement = if state.word_count_open {
        wc_btn.into_any_element()
    } else {
        attach_anchored_tooltip(wc_btn, "cf-word-count".into(), "字数统计".into(), cx)
            .into_any_element()
    };

    div()
        .id("content-footer")
        .absolute()
        .bottom_0()
        .left_0()
        .right_0()
        .h(px(metrics::CONTENT_FOOTER_H))
        .px(px(12.))
        .when(!props.wide, |el| {
            el.bg(theme.surfaces.window_bg)
                .border_t_1()
                .border_color(fade(theme.borders.subtle, 0.8))
        })
        .flex()
        .items_center()
        .justify_between()
        .text_size(px(12.))
        .text_color(theme.text.muted)
        .on_hover(move |&hovered, _, cx| {
            owner_hover.update(cx, |this, cx| this.content_footer.set_hovered(hovered, cx));
        })
        .child(left_group)
        .child(right_group)
        .into_any_element()
}

pub fn render_word_count_popover(
    props: &ContentFooterProps,
    state: &ContentFooterState,
    entity: &Entity<Workspace>,
    cx: &App,
) -> Option<AnyElement> {
    if !state.word_count_open {
        return None;
    }

    let theme = *cx.theme();
    let trigger_bounds = state.trigger_bounds.clone();
    let owner_close = entity.clone();

    let rows: [(WordCountMetric, String, &'static str); 4] = [
        (
            WordCountMetric::ReadTime,
            format_read_time(props.stats.words, props.words_per_minute),
            "阅读时间",
        ),
        (WordCountMetric::Lines, props.lines.to_string(), "行数"),
        (
            WordCountMetric::Words,
            props.stats.words.to_string(),
            "词数",
        ),
        (
            WordCountMetric::Chars,
            props.stats.chars.to_string(),
            "字符数",
        ),
    ];

    let mut surface = MenuSurface::new("word-count-popover")
        .width(204.)
        .padding(6.)
        .gap(2.)
        .child(
            div()
                .px(px(8.))
                .py(px(2.))
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text.muted)
                .child(if props.selection.is_some() {
                    "总计"
                } else {
                    "字数统计"
                }),
        )
        .child(Divider::horizontal().my(2.));

    for (idx, (metric, value, label)) in rows.into_iter().enumerate() {
        let active = state.metric == metric;
        let owner_select = entity.clone();
        surface = surface.child(
            div()
                .id(("wc-metric-row", idx))
                .h(px(26.))
                .px(px(8.))
                .rounded(px(5.))
                .cursor(CursorStyle::PointingHand)
                .flex()
                .items_center()
                .gap(px(10.))
                .when(active, |el| {
                    el.bg(theme.states.selected).text_color(theme.text.primary)
                })
                .when(!active, |el| {
                    el.text_color(theme.text.secondary)
                        .hover(move |s| s.bg(theme.states.hover).text_color(theme.text.primary))
                })
                .on_click(move |_, window, cx| {
                    owner_select.update(cx, |this, cx| {
                        this.content_footer.select_metric(metric, cx);
                        this.editor.read(cx).focus_view(window);
                    });
                })
                .child(
                    div()
                        .w(px(64.))
                        .text_right()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(value),
                )
                .child(div().flex_1().text_size(px(12.)).child(label))
                .child(if active {
                    icons::icon(icons::CHECK, 12., theme.accent.primary).into_any_element()
                } else {
                    div().w(px(12.)).into_any_element()
                }),
        );
    }

    if let Some(sel) = props.selection {
        let sel_rows = [(sel.words.to_string(), "词数"), (sel.chars.to_string(), "字符数")];
        surface = surface
            .child(Divider::horizontal().my(3.))
            .child(
                div()
                    .px(px(8.))
                    .py(px(2.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text.muted)
                    .child("选中部分"),
            );
        for (idx, (value, label)) in sel_rows.into_iter().enumerate() {
            surface = surface.child(
                div()
                    .id(("wc-sel-row", idx))
                    .h(px(24.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .text_color(theme.text.secondary)
                    .child(
                        div()
                            .w(px(64.))
                            .text_right()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(value),
                    )
                    .child(div().flex_1().text_size(px(12.)).child(label))
                    .child(div().w(px(12.))),
            );
        }
    }

    Some(
        div()
            .id("word-count-popover-wrap")
            .absolute()
            .right(px(12.))
            .bottom(px(metrics::CONTENT_FOOTER_H + 6.))
            .on_mouse_down_out(move |event, _, cx| {
                if !trigger_bounds.get().contains(&event.position) {
                    owner_close.update(cx, |this, cx| {
                        this.content_footer.close_word_count(cx);
                    });
                }
            })
            .child(anim::fade_slide_in(
                div().child(surface),
                ("word-count-popover", state.word_count_gen),
                6.,
                anim::OVERLAY,
            ))
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_time_formats_zero_under_one_and_rounded_minutes() {
        assert_eq!(format_read_time(0, 382), "≤ 1 分钟");
        assert_eq!(format_read_time(120, 382), "≤ 1 分钟");
        assert_eq!(format_read_time(382, 382), "1 分钟");
        assert_eq!(format_read_time(764, 382), "2 分钟");
        // 自定义阅读速度实时影响估算结果。
        assert_eq!(format_read_time(240, 120), "2 分钟");
        assert_eq!(format_read_time(240, 240), "1 分钟");
        assert_eq!(format_read_time(50, 0), "50 分钟");
    }

    #[test]
    fn footer_metric_formats_total_and_selection() {
        let stats = DocStats {
            words: 120,
            chars: 260,
        };
        assert_eq!(
            format_footer_metric(WordCountMetric::Words, stats, 12, None, 382),
            "120 词"
        );
        assert_eq!(
            format_footer_metric(WordCountMetric::Chars, stats, 12, None, 382),
            "260 字符"
        );
        assert_eq!(
            format_footer_metric(WordCountMetric::Lines, stats, 12, None, 382),
            "12 行"
        );
        assert_eq!(
            format_footer_metric(WordCountMetric::ReadTime, stats, 12, None, 382),
            "≤ 1 分钟"
        );
        assert_eq!(
            format_footer_metric(WordCountMetric::ReadTime, stats, 12, None, 120),
            "1 分钟"
        );

        let sel = Some(SelectionStats {
            words: 15,
            chars: 32,
        });
        assert_eq!(
            format_footer_metric(WordCountMetric::Words, stats, 12, sel, 382),
            "15 / 120 词"
        );
        assert_eq!(
            format_footer_metric(WordCountMetric::Chars, stats, 12, sel, 382),
            "32 / 260 字符"
        );
    }
}
