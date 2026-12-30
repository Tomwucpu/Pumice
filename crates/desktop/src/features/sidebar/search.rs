//! 侧栏跨文件全文检索面板（顶栏向左展开的固定搜索输入条、固定汇总栏与独立滚动命中列表）。

use std::ops::Range;

use gpui::{prelude::*, *};
use pumice_storage::split_name_parts;

use super::{SidebarEvent, SidebarView};
use crate::ui::{
    IconButton, IconButtonSize, SplitFilename, bind_submit_cancel, icons,
    theme::{ActiveTheme, Theme, fade, metrics, mix},
};

impl SidebarView {
    /// 顶栏向左展开的搜索输入条：左侧返回按钮 + 统一描边输入盒（内联紧凑的 Aa / ab / .* 选项）。
    pub(super) fn render_search_bar(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let theme = *cx.theme();
        let opts = self.state.search_options;
        let input_focused = self.state.search_field.read(cx).focus().is_focused(window);
        let has_error = self.state.search_error.is_some();
        let input_bg = if theme.dark {
            theme.surfaces.seg_bg
        } else {
            theme.surfaces.window_bg
        };
        let border_color = if has_error {
            theme.accent.danger
        } else if input_focused {
            theme.accent.primary
        } else {
            theme.borders.subtle
        };
        let back_tip = if self.show_outline {
            "返回大纲  Esc"
        } else {
            "返回文件列表  Esc"
        };

        let owner_enter = cx.entity().clone();
        let owner_esc = cx.entity().clone();
        let search_input = bind_submit_cancel(
            div().flex_1().min_w(px(0.)).child(self.state.search_field.clone()),
            move |_, cx| owner_enter.update(cx, |this, cx| this.submit_cross_search(cx)),
            move |_, cx| owner_esc.update(cx, |this, cx| this.close_search(cx)),
        );

        let back_btn = IconButton::new("search-back", icons::BACK)
            .size(IconButtonSize::Md)
            .height(32.)
            .icon_size(15.)
            .tooltip(back_tip)
            .on_click(cx.listener(|this, _, _, cx| this.close_search(cx)));

        let input_box = div()
            .flex_1()
            .min_w(px(0.))
            .h(px(32.))
            .rounded(px(8.))
            .bg(input_bg)
            .when(input_focused, |el| el.border(px(1.5)).pr(px(2.5)))
            .when(!input_focused, |el| {
                el.border_1().pl(px(0.5)).pr(px(3.))
            })
            .border_color(border_color)
            .overflow_hidden()
            .flex()
            .items_center()
            .gap(px(2.))
            .child(search_input)
            .child(
                IconButton::new("opt-case", icons::CASE_SENSITIVE)
                    .size(IconButtonSize::Sm)
                    .icon_size(17.)
                    .active(opts.case_sensitive)
                    .tooltip("区分大小写")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.search_options.case_sensitive =
                            !this.state.search_options.case_sensitive;
                        this.rerun_cross_search_if_submitted(cx);
                    })),
            )
            .child(
                IconButton::new("opt-word", icons::WHOLE_WORD)
                    .size(IconButtonSize::Sm)
                    .icon_size(17.)
                    .active(opts.whole_word)
                    .tooltip("全字匹配")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.search_options.whole_word =
                            !this.state.search_options.whole_word;
                        this.rerun_cross_search_if_submitted(cx);
                    })),
            )
            .child(
                IconButton::new("opt-regex", icons::REGEX)
                    .size(IconButtonSize::Sm)
                    .icon_size(17.)
                    .active(opts.use_regex)
                    .tooltip("正则表达式")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.search_options.use_regex = !this.state.search_options.use_regex;
                        this.rerun_cross_search_if_submitted(cx);
                    })),
            );

        div()
            .h_full()
            .w_full()
            .flex()
            .items_center()
            .gap(px(4.))
            .child(back_btn)
            .child(input_box)
    }

    /// 命中结果汇总栏（固定于顶栏下方，不随结果列表滚走）。
    pub(super) fn render_search_meta_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.state.search_open
            || self.state.search_error.is_some()
            || self.state.search_submitted_query.is_none()
            || self.state.search_results.is_empty()
        {
            return None;
        }
        let theme = *cx.theme();
        let groups = &self.state.search_results;
        let total_hits: usize = groups.iter().map(|g| g.hits.len()).sum();

        Some(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .px(px(14.))
                .pb(px(6.))
                .mb(px(2.))
                .border_b_1()
                .border_color(theme.borders.subtle)
                .text_size(px(metrics::SIDEBAR_FONT_META))
                .text_color(theme.text.muted)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .child(format!("{} 个文件 · {} 处匹配", groups.len(), total_hits)),
                )
                .child(
                    div()
                        .id("search-expand-all")
                        .px(px(4.))
                        .cursor_pointer()
                        .hover(move |el| el.text_color(theme.text.primary))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.search_collapsed.clear();
                            cx.notify();
                        }))
                        .child("展开"),
                )
                .child(
                    div()
                        .id("search-collapse-all")
                        .px(px(4.))
                        .cursor_pointer()
                        .hover(move |el| el.text_color(theme.text.primary))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.search_collapsed = this
                                .state
                                .search_results
                                .iter()
                                .map(|g| g.path.clone())
                                .collect();
                            cx.notify();
                        }))
                        .child("折叠"),
                )
                .into_any_element(),
        )
    }

    /// 滚动容器内的检索状态提示与文件命中列表。
    pub(super) fn render_search_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = *cx.theme();
        let mut body = div().flex().flex_col().gap(px(2.));

        if let Some(err) = &self.state.search_error {
            body = body.child(
                div()
                    .px(px(8.))
                    .py(px(6.))
                    .text_size(px(metrics::SIDEBAR_FONT_EXT))
                    .text_color(theme.accent.danger)
                    .child(err.clone()),
            );
            return body.into_any_element();
        }

        if self.state.search_searching && self.state.search_results.is_empty() {
            body = body.child(
                div()
                    .px(px(8.))
                    .py(px(12.))
                    .text_size(px(metrics::SIDEBAR_FONT_SECONDARY))
                    .text_color(theme.text.muted)
                    .child("正在搜索…"),
            );
            return body.into_any_element();
        }

        if self.state.search_submitted_query.is_none() {
            body = body.child(
                div()
                    .px(px(8.))
                    .py(px(12.))
                    .text_size(px(metrics::SIDEBAR_FONT_SECONDARY))
                    .text_color(theme.text.muted)
                    .child("输入关键词并按回车在当前文件夹内检索"),
            );
            return body.into_any_element();
        }

        let groups = &self.state.search_results;
        if groups.is_empty() {
            body = body.child(
                div()
                    .px(px(8.))
                    .py(px(12.))
                    .text_size(px(metrics::SIDEBAR_FONT_SECONDARY))
                    .text_color(theme.text.muted)
                    .child("没有找到匹配结果"),
            );
            return body.into_any_element();
        }

        for (g_idx, group) in groups.iter().enumerate() {
            let collapsed = self.state.search_collapsed.contains(&group.path);
            let group_path = group.path.clone();
            let mid_group_path = group.path.clone();
            let head_key: SharedString = format!("search-group:{g_idx}").into();
            let head_t = self.state.item_hover.progress(&head_key);
            let hover_head_key = head_key.clone();
            let (stem, ext) = split_name_parts(&group.name, false);

            let group_header = div()
                .id(head_key)
                .flex()
                .items_center()
                .gap(px(5.))
                .h(px(metrics::SIDEBAR_SEARCH_GROUP_H))
                .px(px(6.))
                .rounded(px(5.))
                .cursor_pointer()
                .bg(fade(theme.states.hover, head_t))
                .on_hover(cx.listener(move |this, &hovered, _, cx| {
                    this.set_item_hover(hover_head_key.clone(), hovered, cx);
                }))
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |_, _, _, cx| {
                        cx.stop_propagation();
                        cx.emit(SidebarEvent::OpenFileSilent(mid_group_path.clone()));
                    }),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.state.search_collapsed.remove(&group_path) {
                        this.state.search_collapsed.insert(group_path.clone());
                    }
                    cx.notify();
                }))
                .child(icons::icon(
                    if collapsed {
                        icons::CHEVRON_RIGHT
                    } else {
                        icons::CHEVRON_DOWN
                    },
                    metrics::SIDEBAR_CHEVRON_TREE,
                    theme.text.muted,
                ))
                .child(
                    SplitFilename::new(stem, ext)
                        .colors(theme.text.primary, fade(theme.text.muted, 0.72).into())
                        .font_size(metrics::SIDEBAR_FONT_BASE)
                        .ext_size(metrics::SIDEBAR_FONT_EXT)
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(
                    div()
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(px(8.))
                        .bg(theme.surfaces.seg_bg)
                        .text_size(px(metrics::SIDEBAR_FONT_BADGE))
                        .text_color(theme.text.secondary)
                        .child(group.hits.len().to_string()),
                );

            body = body.child(group_header);

            if !collapsed {
                for (h_idx, hit) in group.hits.iter().enumerate() {
                    let hit_key: SharedString = format!("search-hit:{g_idx}:{h_idx}").into();
                    let hit_t = self.state.item_hover.progress(&hit_key);
                    let hover_hit_key = hit_key.clone();
                    let target_path = group.path.clone();
                    let mid_target_path = group.path.clone();
                    let byte_offset = hit.byte_offset;
                    let styled = styled_search_line(&hit.line_text, &hit.highlight, theme);

                    body = body.child(
                        div()
                            .id(hit_key)
                            .flex()
                            .items_baseline()
                            .gap(px(6.))
                            .pl(px(18.))
                            .pr(px(6.))
                            .py(px(3.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .bg(fade(theme.states.hover, hit_t))
                            .on_hover(cx.listener(move |this, &hovered, _, cx| {
                                this.set_item_hover(hover_hit_key.clone(), hovered, cx);
                            }))
                            .on_mouse_down(
                                MouseButton::Middle,
                                cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(SidebarEvent::OpenFileAtSilent {
                                        path: mid_target_path.clone(),
                                        offset: byte_offset,
                                    });
                                }),
                            )
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(SidebarEvent::OpenFileAt {
                                    path: target_path.clone(),
                                    offset: byte_offset,
                                });
                            }))
                            .child(
                                div()
                                    .w(px(metrics::SIDEBAR_SEARCH_LINE_NUM_W))
                                    .flex_shrink_0()
                                    .text_size(px(metrics::SIDEBAR_FONT_BADGE))
                                    .font_family(theme.mono())
                                    .text_color(theme.text.muted)
                                    .child(hit.line_number.to_string()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .text_size(px(metrics::SIDEBAR_FONT_SECONDARY))
                                    .text_color(mix(theme.text.secondary, theme.text.primary, hit_t * 0.4))
                                    .child(styled),
                            ),
                    );
                }
            }
        }

        body.into_any_element()
    }
}

fn styled_search_line(line: &str, highlight: &Range<usize>, theme: Theme) -> StyledText {
    let mut runs = Vec::new();
    let start = highlight.start.min(line.len());
    let end = highlight.end.min(line.len()).max(start);
    let base_font = font(theme.font());

    if start > 0 {
        runs.push(TextRun {
            len: start,
            font: base_font.clone(),
            color: theme.text.secondary.into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    if end > start {
        runs.push(TextRun {
            len: end - start,
            font: base_font.clone(),
            color: theme.text.primary.into(),
            background_color: Some(theme.states.find.into()),
            underline: None,
            strikethrough: None,
        });
    }
    if end < line.len() {
        runs.push(TextRun {
            len: line.len() - end,
            font: base_font,
            color: theme.text.secondary.into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }

    StyledText::new(line.to_owned()).with_runs(runs)
}
