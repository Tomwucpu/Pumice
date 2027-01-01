//! 右下角可交互缩放胶囊：`[−] [100%] [+] | [重置]`，支持步进、内联编辑百分比与 3.5s 悬停/编辑暂停自动收起。

use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, SharedString, StatefulInteractiveElement, Styled, Subscription,
    Task, WeakFocusHandle, Window, div, px, transparent_black,
};
use pumice_core::Alignment;
use pumice_storage::{
    DEFAULT_ZOOM_FACTOR, MAX_ZOOM_FACTOR, MIN_ZOOM_FACTOR, ShortcutCommandId,
};

use super::Workspace;
use crate::ui::{
    AppShortcuts, Divider, Field, IconButton, IconButtonSize, anim, attach_anchored_tooltip,
    bind_submit_cancel, icons,
    theme::{ActiveTheme, metrics},
};

/// 自动收起时长（毫秒）。
const ZOOM_BAR_MS: u64 = 3500;
/// 胶囊外框高度（22px 按钮 + 上下各 4px 内边距 + 上下各 1px 边框）。
pub const ZOOM_BAR_H: f32 = 32.0;
/// 并发 Toast 堆叠在缩放胶囊上方的垂直间距。
pub const ZOOM_BAR_GAP: f32 = 8.0;

const MIN_ZOOM_PCT: u32 = 50;
const MAX_ZOOM_PCT: u32 = 200;
const ZOOM_EPS: f32 = 0.005;

/// 计算右下角浮层的基础底部偏移（供缩放胶囊与 Toast 共用）。
pub fn base_bottom_offset(show_status_bar: bool) -> f32 {
    if show_status_bar {
        metrics::CONTENT_FOOTER_H + 14.0
    } else {
        14.0
    }
}

/// 计算 Toast 的底部偏移；缩放胶囊同时显示时上抬避让，避免重叠或打断数字编辑。
pub fn toast_bottom_offset(show_status_bar: bool, zoom_bar_open: bool) -> f32 {
    let base = base_bottom_offset(show_status_bar);
    if zoom_bar_open {
        base + ZOOM_BAR_H + ZOOM_BAR_GAP
    } else {
        base
    }
}

/// 过滤缩放百分比输入：仅保留 ASCII 数字且最多 3 位（如 `"125%"` → `"125"`）。
pub(crate) fn sanitize_zoom_input(raw: &str) -> String {
    raw.chars()
        .filter(|ch| ch.is_ascii_digit())
        .take(3)
        .collect()
}

/// 解析整数百分比文本：空串或含非数字返回 `None`，否则钳制到 50%–200% 并换算为倍率。
pub(crate) fn parse_zoom_percent(text: &str) -> Option<f32> {
    if text.is_empty() || !text.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let pct = text.parse::<u32>().ok()?;
    Some((pct.clamp(MIN_ZOOM_PCT, MAX_ZOOM_PCT) as f32 / 100.0).clamp(MIN_ZOOM_FACTOR, MAX_ZOOM_FACTOR))
}

/// 返回缩放胶囊按钮的禁用状态：`(缩小禁用, 放大禁用, 重置禁用)`。
pub(crate) fn zoom_button_states(factor: f32) -> (bool, bool, bool) {
    let zoom_out_disabled = factor <= MIN_ZOOM_FACTOR + ZOOM_EPS;
    let zoom_in_disabled = factor >= MAX_ZOOM_FACTOR - ZOOM_EPS;
    let reset_disabled = (factor - DEFAULT_ZOOM_FACTOR).abs() < ZOOM_EPS;
    (zoom_out_disabled, zoom_in_disabled, reset_disabled)
}

struct ZoomPercentEdit {
    field: Entity<Field>,
    previous_focus: Option<WeakFocusHandle>,
    _filter_sub: Subscription,
    _blur_sub: Subscription,
}

#[derive(Default)]
pub struct ZoomBarState {
    pub open: bool,
    hovered: bool,
    anim_gen: usize,
    timer_gen: usize,
    _timer: Option<Task<()>>,
    editing: Option<ZoomPercentEdit>,
}

impl ZoomBarState {
    /// 打开或刷新缩放胶囊；连续触发时不重置入场动画，仅刷新自动收起计时。
    pub fn show(&mut self, cx: &mut Context<Workspace>) {
        if !self.open {
            self.open = true;
            self.hovered = false;
            self.anim_gen += 1;
        }
        self.refresh_timer(cx);
        cx.notify();
    }

    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    /// 悬停时暂停自动收起；移出且非编辑态时重新倒计时。
    pub fn set_hovered(&mut self, hovered: bool, cx: &mut Context<Workspace>) {
        if self.hovered == hovered {
            return;
        }
        self.hovered = hovered;
        self.refresh_timer(cx);
        cx.notify();
    }

    /// 根据当前显隐、悬停与编辑态决定启动或取消 3.5s 自动收起计时。
    pub fn refresh_timer(&mut self, cx: &mut Context<Workspace>) {
        self.timer_gen += 1;
        let current = self.timer_gen;
        if !self.open || self.hovered || self.editing.is_some() {
            self._timer = None;
            return;
        }
        self._timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(ZOOM_BAR_MS))
                .await;
            _ = weak.update(cx, |this, cx| {
                let bar = &mut this.zoom_bar;
                if bar.timer_gen == current && bar.open && !bar.hovered && bar.editing.is_none() {
                    bar.close(cx);
                }
            });
        }));
    }

    /// 进入中间百分比的内联编辑态。
    pub fn begin_edit(
        &mut self,
        current_pct: u16,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if self.editing.is_some() {
            return;
        }
        let previous_focus = window.focused(cx).map(|focus| focus.downgrade());
        let theme = *cx.theme();
        let initial = current_pct.to_string();
        let field = cx.new(|cx| {
            Field::new_mono(&initial, cx).inline_cell(
                px(12.),
                px(22.),
                FontWeight::NORMAL,
                theme.overlay.floating_bar_fg,
                Alignment::Center,
                None,
            )
        });
        let filter_sub = cx.observe(&field, |_this, field, cx| {
            let raw = field.read(cx).text();
            let cleaned = sanitize_zoom_input(&raw);
            if cleaned != raw {
                field.update(cx, |field, cx| field.set(&cleaned, cx));
            }
        });
        let field_focus = field.read(cx).focus().clone();
        let blur_sub = cx.on_blur(&field_focus, window, |this, window, cx| {
            if this.zoom_bar.is_editing() {
                this.commit_zoom_bar_edit(false, window, cx);
            }
        });
        field.update(cx, |field, cx| field.select_all(cx));
        self.editing = Some(ZoomPercentEdit {
            field,
            previous_focus,
            _filter_sub: filter_sub,
            _blur_sub: blur_sub,
        });
        if let Some(edit) = &self.editing {
            edit.field.read(cx).focus().focus(window);
        }
        self.refresh_timer(cx);
        cx.notify();
    }

    /// 编辑态下外部（滚轮/按钮/快捷键）改变缩放倍率时同步更新输入框文本。
    pub fn sync_edit_text(&mut self, current_pct: u16, cx: &mut Context<Workspace>) {
        let Some(field) = self.editing.as_ref().map(|edit| edit.field.clone()) else {
            return;
        };
        let next = current_pct.to_string();
        if field.read(cx).text() != next {
            field.update(cx, |field, cx| field.set(&next, cx));
        }
    }

    /// 提交内联编辑并释放输入框，返回解析后的目标缩放倍率（非法或空串返回 `None`）。
    pub fn commit_edit(
        &mut self,
        window: &mut Window,
        restore_focus: bool,
        cx: &mut Context<Workspace>,
    ) -> Option<f32> {
        let text = self.end_edit(window, restore_focus, cx)?;
        parse_zoom_percent(&text)
    }

    /// 取消内联编辑并丢弃未提交输入。
    pub fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Workspace>) {
        self.end_edit(window, true, cx);
    }

    fn end_edit(
        &mut self,
        window: &mut Window,
        restore_focus: bool,
        cx: &mut Context<Workspace>,
    ) -> Option<String> {
        let edit = self.editing.take()?;
        let text = edit.field.read(cx).text();
        let previous_focus = edit
            .previous_focus
            .as_ref()
            .and_then(WeakFocusHandle::upgrade);
        // 先释放输入框与失焦订阅，避免回焦触发重入。
        drop(edit);
        if restore_focus {
            if let Some(focus) = previous_focus {
                focus.focus(window);
            } else {
                window.blur();
            }
        }
        self.refresh_timer(cx);
        cx.notify();
        Some(text)
    }

    /// 收起缩放胶囊并清理悬停、编辑与计时状态。
    pub fn close(&mut self, cx: &mut Context<Workspace>) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        self.hovered = false;
        self.timer_gen += 1;
        self._timer = None;
        self.editing = None;
        cx.notify();
        true
    }

    pub fn render(
        &self,
        zoom_factor: f32,
        zoom_percent: u16,
        show_status_bar: bool,
        entity: &Entity<Workspace>,
        window: &Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        if !self.open {
            return None;
        }
        let theme = *cx.theme();
        let ov = &theme.overlay;
        let (out_disabled, in_disabled, reset_disabled) = zoom_button_states(zoom_factor);
        let bottom = base_bottom_offset(show_status_bar);

        let e_hover = entity.clone();
        let e_out = entity.clone();
        let e_in = entity.clone();
        let e_reset = entity.clone();

        let percent_control: AnyElement = if let Some(edit) = &self.editing {
            let field = edit.field.clone();
            let focused = field.read(cx).focus().is_focused(window);
            let border = if focused {
                theme.accent.primary
            } else {
                theme.borders.strong
            };
            let e_enter = entity.clone();
            let e_esc = entity.clone();
            bind_submit_cancel(
                div()
                    .w(px(52.))
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .bg(ov.floating_bar_hover)
                    .border_1()
                    .border_color(border)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(div().w(px(30.)).child(field)),
                move |window, cx| {
                    e_enter.update(cx, |this, cx| {
                        this.commit_zoom_bar_edit(true, window, cx);
                    });
                },
                move |window, cx| {
                    e_esc.update(cx, |this, cx| {
                        this.cancel_zoom_bar_edit(window, cx);
                    });
                },
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(ov.floating_bar_fg_muted)
                    .child("%"),
            )
            .into_any_element()
        } else {
            let e_edit = entity.clone();
            let hover_bg = ov.floating_bar_hover;
            let label: SharedString = format!("{zoom_percent}%").into();
            let el = div()
                .id("zoom-bar-percent")
                .w(px(52.))
                .h(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .border_1()
                .border_color(transparent_black())
                .text_size(px(12.))
                .text_color(ov.floating_bar_fg)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    e_edit.update(cx, |this, cx| {
                        this.begin_zoom_bar_edit(window, cx);
                    });
                })
                .child(label);
            attach_anchored_tooltip(el, "zoom-bar-percent".into(), "点击编辑缩放比例".into(), cx)
                .into_any_element()
        };

        let surface = div()
            .id("zoom-bar-surface")
            .flex()
            .items_center()
            .gap(px(2.))
            .p(px(4.))
            .rounded(px(8.))
            .bg(ov.floating_bar_bg)
            .border_1()
            .border_color(ov.floating_bar_border)
            .shadow(theme.shadow_floating_bar())
            .on_hover(move |hovered, _, cx| {
                e_hover.update(cx, |this, cx| {
                    this.zoom_bar.set_hovered(*hovered, cx);
                });
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                IconButton::new("zoom-bar-out", icons::MINUS)
                    .floating()
                    .size(IconButtonSize::Sm)
                    .height(22.)
                    .icon_size(12.5)
                    .disabled(out_disabled)
                    .stop_propagation()
                    .tooltip(cx.tooltip_with_shortcut("缩小", ShortcutCommandId::ViewZoomOut))
                    .on_click(move |_, _, cx| {
                        e_out.update(cx, |this, cx| this.step_zoom(-1, cx));
                    }),
            )
            .child(percent_control)
            .child(
                IconButton::new("zoom-bar-in", icons::PLUS)
                    .floating()
                    .size(IconButtonSize::Sm)
                    .height(22.)
                    .icon_size(12.5)
                    .disabled(in_disabled)
                    .stop_propagation()
                    .tooltip(cx.tooltip_with_shortcut("放大", ShortcutCommandId::ViewZoomIn))
                    .on_click(move |_, _, cx| {
                        e_in.update(cx, |this, cx| this.step_zoom(1, cx));
                    }),
            )
            .child(Divider::vertical(14.).floating().mx(2.))
            .child(
                IconButton::new("zoom-bar-reset", icons::REFRESH)
                    .floating()
                    .size(IconButtonSize::Sm)
                    .height(22.)
                    .icon_size(12.5)
                    .disabled(reset_disabled)
                    .stop_propagation()
                    .tooltip(
                        cx.tooltip_with_shortcut("重置缩放 (100%)", ShortcutCommandId::ViewZoomReset),
                    )
                    .on_click(move |_, _, cx| {
                        e_reset.update(cx, |this, cx| this.reset_zoom(cx));
                    }),
            );

        Some(
            div()
                .absolute()
                .right(px(18.))
                .bottom(px(bottom))
                .child(crate::ui::elevate_layer(anim::fade_slide_in(
                    surface,
                    ("zoom-bar-anim", self.anim_gen),
                    8.,
                    anim::OVERLAY,
                )))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_zoom_input_keeps_ascii_digits_and_caps_at_three() {
        assert_eq!(sanitize_zoom_input("125%"), "125");
        assert_eq!(sanitize_zoom_input("1234"), "123");
        assert_eq!(sanitize_zoom_input("ab9c0"), "90");
        assert_eq!(sanitize_zoom_input("缩放"), "");
    }

    #[test]
    fn parse_zoom_percent_clamps_to_editor_bounds_and_rejects_invalid() {
        assert_eq!(parse_zoom_percent(""), None);
        assert_eq!(parse_zoom_percent("abc"), None);
        assert_eq!(parse_zoom_percent("10"), Some(0.5));
        assert_eq!(parse_zoom_percent("50"), Some(0.5));
        assert_eq!(parse_zoom_percent("135"), Some(1.35));
        assert_eq!(parse_zoom_percent("200"), Some(2.0));
        assert_eq!(parse_zoom_percent("500"), Some(2.0));
    }

    #[test]
    fn zoom_button_states_reflect_boundaries_and_default() {
        assert_eq!(zoom_button_states(0.5), (true, false, false));
        assert_eq!(zoom_button_states(1.0), (false, false, true));
        assert_eq!(zoom_button_states(1.25), (false, false, false));
        assert_eq!(zoom_button_states(2.0), (false, true, false));
    }

    #[test]
    fn toast_stacks_above_open_zoom_bar_without_overlap() {
        let base_with_bar = base_bottom_offset(true);
        let base_no_bar = base_bottom_offset(false);
        assert_eq!(toast_bottom_offset(true, false), base_with_bar);
        assert_eq!(toast_bottom_offset(false, false), base_no_bar);
        assert_eq!(
            toast_bottom_offset(true, true),
            base_with_bar + ZOOM_BAR_H + ZOOM_BAR_GAP
        );
        assert_eq!(
            toast_bottom_offset(false, true),
            base_no_bar + ZOOM_BAR_H + ZOOM_BAR_GAP
        );
    }
}
