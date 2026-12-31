//! 外观设置项渲染：主题、字体大小、缩放、状态栏、字数统计与编辑器工具栏（6 卡片 Winc 风格）。

use std::time::Instant;

use gpui::{
    AnyElement, App, ClickEvent, Context, ElementId, InteractiveElement, IntoElement, MouseButton,
    ParentElement, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _,
    px,
};
use pumice_storage::{
    Appearance, CONTENT_WIDTH_STEP, ContentWidthMode, DEFAULT_WORDS_PER_MINUTE,
    MAX_CONTENT_WIDTH_PERCENT, MAX_CUSTOM_FONT_SIZE, MIN_CONTENT_WIDTH_PERCENT,
    MIN_CUSTOM_FONT_SIZE, WPM_PRESETS, ZOOM_PRESETS,
};

use super::{SettingsEvent, SettingsView, catalog::SettingId, state::SettingsDropdown};
use crate::ui::{
    Button, ButtonSize, ButtonVariant, DeferredPopoverPin, DropdownOption, MenuItem,
    MenuSurface, PopoverAlign, PopoverPlacement, SegmentedControl, SegmentedOption, SelectRow,
    SwitchRow, attach_anchored_tooltip, bind_submit_cancel, icons,
    menu::DropdownSelect,
    theme::{ActiveTheme, mix},
};

/// 根据 `SettingId` 渲染「外观」分组下的单项设置行。
pub(super) fn render_appearance_item(
    view: &SettingsView,
    id: SettingId,
    window: &Window,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    match id {
        SettingId::ThemeAppearance => render_theme_appearance(view, cx),
        SettingId::FontSize => render_font_size(view, cx),
        SettingId::ZoomLevel => render_zoom_level(view, window, cx),
        SettingId::ZoomByMouse => render_zoom_by_mouse(view, cx),
        SettingId::ContentWidth => render_content_width(view, cx),
        SettingId::ShowLiveLineNumbers => render_show_live_line_numbers(view, cx),
        SettingId::ShowStatusBar => render_show_status_bar(view, cx),
        SettingId::ReadingSpeed => render_reading_speed(view, cx),
        SettingId::ShowToolbar => render_show_toolbar(view, cx),
        SettingId::SidebarHoverReveal => render_sidebar_hover_reveal(view, cx),
        _ => div().into_any_element(),
    }
}

fn render_theme_appearance(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let current = view.appearance;
    let entity = cx.entity();

    let options = [
        (Appearance::System, "跟随系统"),
        (Appearance::Light, "浅色"),
        (Appearance::Dark, "深色"),
    ]
    .into_iter()
    .map(|(choice, label)| {
        let opt_entity = entity.clone();
        DropdownOption::new(label, current == choice, move |_, _, cx| {
            opt_entity.update(cx, |this, cx| {
                this.appearance = choice;
                this.ui.dropdown_open = None;
                cx.emit(SettingsEvent::AppearanceChanged(choice));
                cx.notify();
            });
        })
    });

    let toggle_entity = entity.clone();
    SelectRow::new(
        "主题模式",
        "appearance-mode-trigger",
        "appearance-mode-dropdown",
        appearance_label(current),
        view.ui.dropdown_open == Some(SettingsDropdown::Appearance),
        move |_, _, cx| {
            toggle_entity.update(cx, |this, cx| {
                this.commit_pending_inputs_silent(cx);
                this.ui.dropdown_open = (this.ui.dropdown_open
                    != Some(SettingsDropdown::Appearance))
                .then_some(SettingsDropdown::Appearance);
                cx.notify();
            });
        },
    )
    .detail("选择跟随系统外观，或手动固定为浅色、深色主题")
    .options(options)
    .into_any_element()
}

fn render_stepper_button(
    id: impl Into<ElementId>,
    icon_path: &'static str,
    disabled: bool,
    theme: crate::ui::theme::Theme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let icon_color = if disabled {
        theme.text.muted
    } else {
        theme.text.primary
    };
    let hover_bg = if theme.dark {
        mix(theme.surfaces.panel_bg, theme.text.primary, 0.14)
    } else {
        mix(theme.surfaces.window_bg, theme.text.primary, 0.09)
    };
    div()
        .id(id.into())
        .w(px(24.))
        .h(px(24.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .when(disabled, |el| el.opacity(0.42))
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(on_click)
        })
        .child(icons::icon(icon_path, 12., icon_color))
        .into_any_element()
}

fn render_font_size(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let theme = *cx.theme();
    let entity = cx.entity();
    let use_custom = view.display.use_custom_font_size;
    let current_px = view.display.effective_custom_font_size();
    let active_idx = usize::from(use_custom);

    let auto_entity = entity.clone();
    let custom_entity = entity.clone();
    let mode_control = div().w(px(196.)).flex_shrink_0().child(
        SegmentedControl::new("appearance-font-size-mode", active_idx, 196.)
            .option(SegmentedOption::new(
                "font-mode-auto",
                "自动（推荐）",
                move |_, _, cx| {
                    auto_entity.update(cx, |this, cx| {
                        this.commit_pending_inputs_silent(cx);
                        if this.display.use_custom_font_size {
                            this.display.use_custom_font_size = false;
                            cx.emit(SettingsEvent::DisplayChanged(this.display));
                            cx.notify();
                        }
                    });
                },
            ))
            .option(SegmentedOption::new(
                "font-mode-custom",
                "自定义",
                move |_, window, cx| {
                    custom_entity.update(cx, |this, cx| {
                        this.commit_pending_inputs_silent(cx);
                        if !this.display.use_custom_font_size {
                            this.display.use_custom_font_size = true;
                            let val = this.display.effective_custom_font_size().to_string();
                            this.font_size_field.update(cx, |f, cx| {
                                f.set(&val, cx);
                                f.select_all(cx);
                            });
                            this.font_size_field.read(cx).focus().focus(window);
                            cx.emit(SettingsEvent::DisplayChanged(this.display));
                            cx.notify();
                        }
                    });
                },
            )),
    );

    let main_row = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.))
        .px(px(16.))
        .py(px(13.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(13.5))
                        .line_height(px(19.))
                        .text_color(theme.text.primary)
                        .child("字体大小"),
                )
                .child(
                    div()
                        .mt(px(3.))
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(theme.text.muted)
                        .child("自动使用默认 16 px 正文字号，或自定义 9–24 px 基准字号"),
                ),
        )
        .child(mode_control);

    if !use_custom {
        return main_row.into_any_element();
    }

    let submit_entity = entity.clone();
    let cancel_entity = entity.clone();
    let dec_entity = entity.clone();
    let inc_entity = entity;

    let size_input = bind_submit_cancel(
        div()
            .w(px(56.))
            .flex_shrink_0()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(view.font_size_field.clone()),
        move |_, cx| {
            submit_entity.update(cx, |this, cx| this.commit_custom_font_size(cx));
        },
        move |_, cx| {
            cancel_entity.update(cx, |this, cx| {
                let current = this.display.effective_custom_font_size().to_string();
                this.font_size_field.update(cx, |f, cx| f.set(&current, cx));
                cx.notify();
            });
        },
    );

    let sub_row = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .px(px(16.))
        .pb(px(13.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(12.))
                .text_color(theme.text.muted)
                .child("基准字号（9–24 px）"),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .flex_shrink_0()
                .child(render_stepper_button(
                    "font-size-dec",
                    icons::MINUS,
                    current_px <= MIN_CUSTOM_FONT_SIZE,
                    theme,
                    move |_, _, cx| {
                        dec_entity.update(cx, |this, cx| {
                            let next = this
                                .display
                                .effective_custom_font_size()
                                .saturating_sub(1)
                                .max(MIN_CUSTOM_FONT_SIZE);
                            this.display.custom_font_size = next;
                            let text = next.to_string();
                            this.font_size_field.update(cx, |f, cx| f.set(&text, cx));
                            cx.emit(SettingsEvent::DisplayChanged(this.display));
                            cx.notify();
                        });
                    },
                ))
                .child(size_input)
                .child(render_stepper_button(
                    "font-size-inc",
                    icons::PLUS,
                    current_px >= MAX_CUSTOM_FONT_SIZE,
                    theme,
                    move |_, _, cx| {
                        inc_entity.update(cx, |this, cx| {
                            let next = this
                                .display
                                .effective_custom_font_size()
                                .saturating_add(1)
                                .min(MAX_CUSTOM_FONT_SIZE);
                            this.display.custom_font_size = next;
                            let text = next.to_string();
                            this.font_size_field.update(cx, |f, cx| f.set(&text, cx));
                            cx.emit(SettingsEvent::DisplayChanged(this.display));
                            cx.notify();
                        });
                    },
                )),
        );

    div()
        .flex()
        .flex_col()
        .child(main_row)
        .child(sub_row)
        .into_any_element()
}

fn render_zoom_level(
    view: &SettingsView,
    window: &Window,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let theme = *cx.theme();
    let entity = cx.entity();
    let current = view.display.effective_zoom_factor();
    let menu_open = view.ui.dropdown_open == Some(SettingsDropdown::Zoom);
    let input_focused = view.zoom_field.read(cx).focus().is_focused(window);

    let submit_entity = entity.clone();
    let cancel_entity = entity.clone();
    let step_entity = entity.clone();
    let toggle_entity = entity.clone();

    let zoom_input = bind_submit_cancel(
        div()
            .w(px(64.))
            .h_full()
            .pl(px(4.))
            .pr(px(7.))
            .flex()
            .items_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(move |event: &gpui::KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "up" => {
                        step_entity.update(cx, |this, cx| this.step_zoom_percent(1, cx));
                        cx.stop_propagation();
                    }
                    "down" => {
                        step_entity.update(cx, |this, cx| this.step_zoom_percent(-1, cx));
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            })
            .child(div().flex_1().min_w(px(0.)).child(view.zoom_field.clone()))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.5))
                    .text_color(theme.text.muted)
                    .child("%"),
            ),
        move |_, cx| {
            submit_entity.update(cx, |this, cx| this.commit_zoom_percent(cx));
        },
        move |_, cx| {
            cancel_entity.update(cx, |this, cx| {
                let current = this.display.zoom_percent().to_string();
                this.zoom_field.update(cx, |f, cx| f.set(&current, cx));
                cx.notify();
            });
        },
    );

    let dropdown = menu_open.then(|| {
        let mut menu = MenuSurface::new("appearance-zoom-dropdown")
            .width(156.)
            .padding(4.)
            .radius(8.);
        for (idx, &preset) in ZOOM_PRESETS.iter().enumerate() {
            let pct = (preset * 100.0).round() as u16;
            let selected = (current - preset).abs() < 0.005;
            if pct == 100 || pct == 110 {
                menu = menu.child(
                    div()
                        .h(px(1.))
                        .my(px(3.))
                        .mx(px(4.))
                        .bg(theme.borders.subtle),
                );
            }
            let opt_entity = entity.clone();
            let mut item = MenuItem::new(("appearance-zoom-dropdown", idx), format!("{pct}%"))
                .checkmark(selected)
                .selected(selected)
                .on_click(move |_, _, cx| {
                    opt_entity.update(cx, |this, cx| {
                        this.display.zoom_factor = preset;
                        this.ui.dropdown_open = None;
                        let text = pct.to_string();
                        this.zoom_field.update(cx, |f, cx| f.set(&text, cx));
                        cx.emit(SettingsEvent::DisplayChanged(this.display));
                        cx.notify();
                    });
                });
            if pct == 100 {
                item = item.hint("推荐");
            }
            menu = menu.child(item);
        }
        DeferredPopoverPin::new(menu)
            .placement(PopoverPlacement::AutoFlip)
            .align(PopoverAlign::End)
            .fill_anchor()
            .gap(4.)
            .bottom_margin(10.)
    });

    let highlighted = input_focused || menu_open;
    let trigger_btn = div()
        .id("appearance-zoom-trigger")
        .w(px(28.))
        .h_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_r(px(if highlighted { 4. } else { 6. }))
        .cursor_pointer()
        .when(menu_open, |el| el.bg(theme.states.active))
        .hover(move |s| {
            s.bg(if menu_open {
                theme.states.active
            } else {
                theme.states.hover
            })
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            toggle_entity.update(cx, |this, cx| {
                this.commit_pending_inputs_silent(cx);
                this.ui.dropdown_open = (this.ui.dropdown_open != Some(SettingsDropdown::Zoom))
                    .then_some(SettingsDropdown::Zoom);
                cx.notify();
            });
        })
        .child(icons::icon(
            icons::CHEVRONS_UP_DOWN,
            12.,
            if menu_open {
                theme.text.primary
            } else {
                theme.text.muted
            },
        ));
    let trigger = attach_anchored_tooltip(
        trigger_btn,
        "appearance-zoom-trigger".into(),
        "选择预设缩放".into(),
        cx,
    );

    let combobox = div()
        .relative()
        .flex_shrink_0()
        .child(
            div()
                .h(px(28.))
                .flex()
                .items_center()
                .rounded(px(6.))
                .bg(theme.surfaces.seg_bg)
                .when(highlighted, |el| {
                    el.border(px(2.)).border_color(theme.accent.primary)
                })
                .child(zoom_input)
                .child(trigger),
        )
        .children(dropdown);

    div()
        .relative()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.))
        .px(px(16.))
        .py(px(13.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(13.5))
                        .line_height(px(19.))
                        .text_color(theme.text.primary)
                        .child("缩放级别"),
                )
                .child(
                    div()
                        .mt(px(3.))
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(theme.text.muted)
                        .child("等比缩放编辑区排版、公式、图片与图表，标题栏与侧边栏保持原尺寸（50%–200%）"),
                ),
        )
        .child(combobox)
        .into_any_element()
}

fn render_zoom_by_mouse(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let on = view.display.zoom_by_mouse;
    let entity = cx.entity();
    SwitchRow::new(
        "appearance-zoom-by-mouse-switch",
        "按住 Ctrl 时使用鼠标滑轮缩放",
        "在编辑区按住 Ctrl 键滚动鼠标滑轮可按预设档位步进缩放",
        view.ui
            .switch_progress("appearance-zoom-by-mouse-switch", on),
        move |_, _, cx| {
            entity.update(cx, |this, cx| {
                this.ui.set_switch(
                    "appearance-zoom-by-mouse-switch",
                    on,
                    Instant::now(),
                    false,
                );
                this.display.zoom_by_mouse = !this.display.zoom_by_mouse;
                cx.emit(SettingsEvent::DisplayChanged(this.display));
                cx.notify();
            });
        },
    )
    .into_any_element()
}

fn render_content_width(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let theme = *cx.theme();
    let entity = cx.entity();
    let mode = view.display.content_width_mode;
    let current_pct = view.display.effective_content_width_percent();
    let active_idx = match mode {
        ContentWidthMode::Comfortable => 0,
        ContentWidthMode::Full => 1,
        ContentWidthMode::Custom => 2,
    };

    let comfort_entity = entity.clone();
    let full_entity = entity.clone();
    let custom_entity = entity.clone();
    let mode_control = div().w(px(210.)).flex_shrink_0().child(
        SegmentedControl::new("appearance-content-width-mode", active_idx, 210.)
            .option(SegmentedOption::new(
                "content-width-comfortable",
                "适合",
                move |_, _, cx| {
                    comfort_entity.update(cx, |this, cx| {
                        this.commit_pending_inputs_silent(cx);
                        if this.display.content_width_mode != ContentWidthMode::Comfortable {
                            this.display.content_width_mode = ContentWidthMode::Comfortable;
                            cx.emit(SettingsEvent::DisplayChanged(this.display));
                            cx.notify();
                        }
                    });
                },
            ))
            .option(SegmentedOption::new(
                "content-width-full",
                "铺满",
                move |_, _, cx| {
                    full_entity.update(cx, |this, cx| {
                        this.commit_pending_inputs_silent(cx);
                        if this.display.content_width_mode != ContentWidthMode::Full {
                            this.display.content_width_mode = ContentWidthMode::Full;
                            cx.emit(SettingsEvent::DisplayChanged(this.display));
                            cx.notify();
                        }
                    });
                },
            ))
            .option(SegmentedOption::new(
                "content-width-custom",
                "自定义",
                move |_, window, cx| {
                    custom_entity.update(cx, |this, cx| {
                        this.commit_pending_inputs_silent(cx);
                        if this.display.content_width_mode != ContentWidthMode::Custom {
                            this.display.content_width_mode = ContentWidthMode::Custom;
                            let val = this.display.effective_content_width_percent().to_string();
                            this.content_width_field.update(cx, |f, cx| {
                                f.set(&val, cx);
                                f.select_all(cx);
                            });
                            this.content_width_field.read(cx).focus().focus(window);
                            cx.emit(SettingsEvent::DisplayChanged(this.display));
                            cx.notify();
                        }
                    });
                },
            )),
    );

    let main_row = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.))
        .px(px(16.))
        .py(px(13.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(13.5))
                        .line_height(px(19.))
                        .text_color(theme.text.primary)
                        .child("文本展示宽度"),
                )
                .child(
                    div()
                        .mt(px(3.))
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(theme.text.muted)
                        .child("适合、铺满或自定义占比（40%–100%）"),
                ),
        )
        .child(mode_control);

    if mode != ContentWidthMode::Custom {
        return main_row.into_any_element();
    }

    let submit_entity = entity.clone();
    let cancel_entity = entity.clone();
    let dec_entity = entity.clone();
    let inc_entity = entity;

    let pct_input = bind_submit_cancel(
        div()
            .w(px(54.))
            .flex_shrink_0()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(view.content_width_field.clone()),
        move |_, cx| {
            submit_entity.update(cx, |this, cx| this.commit_content_width_percent(cx));
        },
        move |_, cx| {
            cancel_entity.update(cx, |this, cx| {
                let current = this.display.effective_content_width_percent().to_string();
                this.content_width_field
                    .update(cx, |f, cx| f.set(&current, cx));
                cx.notify();
            });
        },
    );

    let sub_row = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .px(px(16.))
        .pb(px(13.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(12.))
                .text_color(theme.text.muted)
                .child("正文占比（40%–100%）"),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .flex_shrink_0()
                .child(render_stepper_button(
                    "content-width-dec",
                    icons::MINUS,
                    current_pct <= MIN_CONTENT_WIDTH_PERCENT,
                    theme,
                    move |_, _, cx| {
                        dec_entity.update(cx, |this, cx| {
                            let next = this
                                .display
                                .effective_content_width_percent()
                                .saturating_sub(CONTENT_WIDTH_STEP)
                                .max(MIN_CONTENT_WIDTH_PERCENT);
                            this.display.content_width_percent = next;
                            let text = next.to_string();
                            this.content_width_field
                                .update(cx, |f, cx| f.set(&text, cx));
                            cx.emit(SettingsEvent::DisplayChanged(this.display));
                            cx.notify();
                        });
                    },
                ))
                .child(pct_input)
                .child(render_stepper_button(
                    "content-width-inc",
                    icons::PLUS,
                    current_pct >= MAX_CONTENT_WIDTH_PERCENT,
                    theme,
                    move |_, _, cx| {
                        inc_entity.update(cx, |this, cx| {
                            let next = this
                                .display
                                .effective_content_width_percent()
                                .saturating_add(CONTENT_WIDTH_STEP)
                                .min(MAX_CONTENT_WIDTH_PERCENT);
                            this.display.content_width_percent = next;
                            let text = next.to_string();
                            this.content_width_field
                                .update(cx, |f, cx| f.set(&text, cx));
                            cx.emit(SettingsEvent::DisplayChanged(this.display));
                            cx.notify();
                        });
                    },
                )),
        );

    div()
        .flex()
        .flex_col()
        .child(main_row)
        .child(sub_row)
        .into_any_element()
}

fn render_show_live_line_numbers(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let on = view.display.show_live_line_numbers;
    let entity = cx.entity();
    SwitchRow::new(
        "appearance-show-live-line-numbers-switch",
        "实时模式显示行号",
        "在实时渲染模式正文左侧显示源文件物理行号，光标所在行自动高亮提示",
        view.ui
            .switch_progress("appearance-show-live-line-numbers-switch", on),
        move |_, _, cx| {
            entity.update(cx, |this, cx| {
                this.ui.set_switch(
                    "appearance-show-live-line-numbers-switch",
                    on,
                    Instant::now(),
                    false,
                );
                this.display.show_live_line_numbers = !this.display.show_live_line_numbers;
                cx.emit(SettingsEvent::DisplayChanged(this.display));
                cx.notify();
            });
        },
    )
    .into_any_element()
}

fn render_show_status_bar(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let on = view.display.show_status_bar;
    let entity = cx.entity();
    SwitchRow::new(
        "appearance-show-status-bar-switch",
        "显示状态栏",
        "在编辑区底部显示源码切换、字数统计与阅读时间",
        view.ui
            .switch_progress("appearance-show-status-bar-switch", on),
        move |_, _, cx| {
            entity.update(cx, |this, cx| {
                this.ui.set_switch(
                    "appearance-show-status-bar-switch",
                    on,
                    Instant::now(),
                    false,
                );
                this.display.show_status_bar = !this.display.show_status_bar;
                cx.emit(SettingsEvent::DisplayChanged(this.display));
                cx.notify();
            });
        },
    )
    .into_any_element()
}

fn render_reading_speed(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let theme = *cx.theme();
    let entity = cx.entity();
    let current_wpm = view.display.effective_words_per_minute();
    let is_default = current_wpm == DEFAULT_WORDS_PER_MINUTE;

    let submit_entity = entity.clone();
    let cancel_entity = entity.clone();
    let reset_entity = entity.clone();
    let toggle_entity = entity.clone();

    let wpm_input = bind_submit_cancel(
        div()
            .w(px(64.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(view.wpm_field.clone()),
        move |_, cx| {
            submit_entity.update(cx, |this, cx| this.commit_reading_speed(cx));
        },
        move |_, cx| {
            cancel_entity.update(cx, |this, cx| {
                let current = this.display.effective_words_per_minute().to_string();
                this.wpm_field.update(cx, |f, cx| f.set(&current, cx));
                cx.notify();
            });
        },
    );

    let preset_options = WPM_PRESETS.iter().map(|&(wpm, label)| {
        let opt_entity = entity.clone();
        DropdownOption::new(label, current_wpm == wpm, move |_, _, cx| {
            opt_entity.update(cx, |this, cx| {
                this.display.words_per_minute = wpm;
                this.ui.dropdown_open = None;
                let text = wpm.to_string();
                this.wpm_field.update(cx, |f, cx| f.set(&text, cx));
                cx.emit(SettingsEvent::DisplayChanged(this.display));
                cx.notify();
            });
        })
    });

    div()
        .relative()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.))
        .px(px(16.))
        .py(px(13.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(13.5))
                        .line_height(px(19.))
                        .text_color(theme.text.primary)
                        .child("阅读速度"),
                )
                .child(
                    div()
                        .mt(px(3.))
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(theme.text.muted)
                        .child("用于估算底栏与字数统计浮层中的预计阅读时间（1–999 词每分钟）"),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .flex_shrink_0()
                .child(wpm_input)
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.text.muted)
                        .child("词每分钟"),
                )
                .child(
                    Button::new("appearance-wpm-reset", "重置")
                        .variant(ButtonVariant::Secondary)
                        .size(ButtonSize::Sm)
                        .disabled(is_default)
                        .on_click(move |_, _, cx| {
                            reset_entity.update(cx, |this, cx| {
                                this.display.words_per_minute = DEFAULT_WORDS_PER_MINUTE;
                                let text = DEFAULT_WORDS_PER_MINUTE.to_string();
                                this.wpm_field.update(cx, |f, cx| f.set(&text, cx));
                                cx.emit(SettingsEvent::DisplayChanged(this.display));
                                cx.notify();
                            });
                        }),
                )
                .child(
                    DropdownSelect::new(
                        "appearance-wpm-preset-trigger",
                        "appearance-wpm-preset-dropdown",
                        "预设",
                        view.ui.dropdown_open == Some(SettingsDropdown::ReadingSpeedPresets),
                        move |_, _, cx| {
                            toggle_entity.update(cx, |this, cx| {
                                this.commit_pending_inputs_silent(cx);
                                this.ui.dropdown_open = (this.ui.dropdown_open
                                    != Some(SettingsDropdown::ReadingSpeedPresets))
                                .then_some(SettingsDropdown::ReadingSpeedPresets);
                                cx.notify();
                            });
                        },
                    )
                    .inline()
                    .options(preset_options),
                ),
        )
        .into_any_element()
}

fn render_show_toolbar(view: &SettingsView, cx: &mut Context<SettingsView>) -> AnyElement {
    let on = view.display.show_toolbar;
    let entity = cx.entity();
    SwitchRow::new(
        "appearance-show-toolbar-switch",
        "显示编辑器工具栏",
        "在编辑区底部显示浮动胶囊格式工具栏，快速切换块样式与行内格式",
        view.ui
            .switch_progress("appearance-show-toolbar-switch", on),
        move |_, _, cx| {
            entity.update(cx, |this, cx| {
                this.ui.set_switch(
                    "appearance-show-toolbar-switch",
                    on,
                    Instant::now(),
                    false,
                );
                this.display.show_toolbar = !this.display.show_toolbar;
                cx.emit(SettingsEvent::DisplayChanged(this.display));
                cx.notify();
            });
        },
    )
    .into_any_element()
}

fn render_sidebar_hover_reveal(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let on = view.sidebar.hover_reveal;
    let entity = cx.entity();
    SwitchRow::new(
        "appearance-sidebar-hover-reveal-switch",
        "收起侧边栏时悬停左侧显示",
        "侧边栏隐藏时，将鼠标移至窗口左边缘自动以浮层方式展开，不挤压正文区域",
        view.ui
            .switch_progress("appearance-sidebar-hover-reveal-switch", on),
        move |_, _, cx| {
            entity.update(cx, |this, cx| {
                this.ui.set_switch(
                    "appearance-sidebar-hover-reveal-switch",
                    on,
                    Instant::now(),
                    false,
                );
                this.sidebar.hover_reveal = !this.sidebar.hover_reveal;
                cx.emit(SettingsEvent::SidebarChanged(this.sidebar.clone()));
                cx.notify();
            });
        },
    )
    .into_any_element()
}

fn appearance_label(appearance: Appearance) -> &'static str {
    match appearance {
        Appearance::System => "跟随系统",
        Appearance::Light => "浅色",
        Appearance::Dark => "深色",
    }
}
