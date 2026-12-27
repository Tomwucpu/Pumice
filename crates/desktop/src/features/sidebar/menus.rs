//! 侧栏浮层菜单：右键上下文菜单与底部上拉文件夹/排序菜单。

use std::path::PathBuf;

use gpui::{prelude::*, *};
use pumice_storage::{
    ShortcutCommandId, SortBy, SortOrder, open_with_default_app, reveal_in_explorer,
};

use super::{SidebarEvent, SidebarView, state::ContextTarget};
use crate::ui::{
    AppShortcuts, Divider, IconButton, IconButtonSize, MenuItem, MenuSurface,
    attach_anchored_tooltip, icons, smooth_scroll_box,
    theme::{ActiveTheme, fade, metrics, mix},
};

impl SidebarView {
    /// 渲染侧栏所属全局点击关闭浮层（右键菜单或底部上拉菜单）。
    pub fn render_overlays(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(menu) = &self.state.context_menu {
            return Some(self.render_context_menu(menu.position, &menu.target, window, cx));
        }
        if self.state.footer_menu_open {
            return Some(self.render_footer_menu(window, cx));
        }
        None
    }

    fn render_context_menu(
        &self,
        pos: Point<Pixels>,
        target: &ContextTarget,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let viewport = window.viewport_size();
        let menu_w = 196.0_f32;
        let menu_h = match target {
            ContextTarget::File(_) => 320.0_f32,
            ContextTarget::Folder(_) => 210.0_f32,
            ContextTarget::Empty => 126.0_f32,
        };
        let left = (f32::from(pos.x)).clamp(8.0, (f32::from(viewport.width) - menu_w - 8.0).max(8.0));
        let top = (f32::from(pos.y)).clamp(8.0, (f32::from(viewport.height) - menu_h - 8.0).max(8.0));

        let mut surface = MenuSurface::new("sidebar-context-menu").width(menu_w);

        match target {
            ContextTarget::Empty => {
                if let Some(root) = self.state.root.clone() {
                    let r1 = root.clone();
                    let r2 = root;
                    surface = surface
                        .child(
                            MenuItem::new("ctx-new-file", "新建笔记")
                                .leading_icon(icons::PLUS)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.close_context_menu(cx);
                                    this.start_inline_create(r1.clone(), false, window, cx);
                                })),
                        )
                        .child(
                            MenuItem::new("ctx-new-dir", "新建文件夹")
                                .leading_icon(icons::FOLDER)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.close_context_menu(cx);
                                    this.start_inline_create(r2.clone(), true, window, cx);
                                })),
                        )
                        .child(Divider::horizontal().my(4.))
                        .child(
                            MenuItem::new("ctx-refresh", "刷新目录")
                                .leading_icon(icons::REFRESH)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_context_menu(cx);
                                    this.refresh(cx);
                                })),
                        );
                }
            }
            ContextTarget::Folder(dir) => {
                let d1 = dir.clone();
                let d2 = dir.clone();
                let d3 = dir.clone();
                let d4 = dir.clone();
                let d5 = dir.clone();
                surface = surface
                    .child(
                        MenuItem::new("ctx-dir-new-file", "在此新建笔记")
                            .leading_icon(icons::PLUS)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_context_menu(cx);
                                this.start_inline_create(d1.clone(), false, window, cx);
                            })),
                    )
                    .child(
                        MenuItem::new("ctx-dir-new-dir", "在此新建子文件夹")
                            .leading_icon(icons::FOLDER)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_context_menu(cx);
                                this.start_inline_create(d2.clone(), true, window, cx);
                            })),
                    )
                    .child(Divider::horizontal().my(4.))
                    .child(
                        MenuItem::new("ctx-dir-rename", "重命名")
                            .leading_icon(icons::FILE)
                            .shortcut("F2")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_context_menu(cx);
                                this.start_inline_rename(d3.clone(), window, cx);
                            })),
                    )
                    .child(
                        MenuItem::new("ctx-dir-reveal", "在文件管理器中显示")
                            .leading_icon(icons::FOLDER_OPEN)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_context_menu(cx);
                                let _ = reveal_in_explorer(&d4);
                            })),
                    )
                    .child(Divider::horizontal().my(4.))
                    .child(
                        MenuItem::new("ctx-dir-trash", "移入回收站")
                            .leading_icon(icons::TRASH)
                            .danger(true)
                            .shortcut("Del")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_context_menu(cx);
                                this.confirm_trash_entry(d5.clone(), window, cx);
                            })),
                    );
            }
            ContextTarget::File(file) => {
                let f1 = file.clone();
                let f2 = file.clone();
                let f3 = file.clone();
                let f4 = file.clone();
                let f5 = file.clone();
                let f6 = file.clone();
                let other_pane = file.clone();
                let new_window = file.clone();
                surface = surface
                    .child(
                        MenuItem::new("ctx-file-open", "打开")
                            .leading_icon(icons::FILE)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_context_menu(cx);
                                this.open_path_smart(f1.clone(), cx);
                            })),
                    )
                    .child(
                        MenuItem::new("ctx-file-other-pane", "在另一分屏打开")
                            .leading_icon(icons::SPLIT_HORIZONTAL)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_context_menu(cx);
                                cx.emit(SidebarEvent::OpenFileInOtherPane(other_pane.clone()));
                            })),
                    )
                    .child(
                        MenuItem::new("ctx-file-new-window", "在新窗口打开")
                            .leading_icon(icons::NEW_WINDOW)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_context_menu(cx);
                                cx.emit(SidebarEvent::OpenFileInNewWindow(new_window.clone()));
                            })),
                    )
                    .child(
                        MenuItem::new("ctx-file-rename", "重命名")
                            .leading_icon(icons::FILE)
                            .shortcut("F2")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_context_menu(cx);
                                this.start_inline_rename(f2.clone(), window, cx);
                            })),
                    )
                    .child(
                        MenuItem::new("ctx-file-dup", "创建副本")
                            .leading_icon(icons::PLUS)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_context_menu(cx);
                                this.duplicate_sidebar_file(f3.clone(), cx);
                            })),
                    )
                    .child(Divider::horizontal().my(4.))
                    .child(
                        MenuItem::new("ctx-file-reveal", "在文件管理器中显示")
                            .leading_icon(icons::FOLDER_OPEN)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_context_menu(cx);
                                let _ = reveal_in_explorer(&f4);
                            })),
                    )
                    .child(
                        MenuItem::new("ctx-file-default", "用默认应用打开")
                            .leading_icon(icons::MODE)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_context_menu(cx);
                                let _ = open_with_default_app(&f5);
                            })),
                    )
                    .child(Divider::horizontal().my(4.))
                    .child(
                        MenuItem::new("ctx-file-trash", "移入回收站")
                            .leading_icon(icons::TRASH)
                            .danger(true)
                            .shortcut("Del")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_context_menu(cx);
                                this.confirm_trash_entry(f6.clone(), window, cx);
                            })),
                    );
            }
        }

        let entity = cx.entity().clone();
        div()
            .id("sidebar-ctx-panel")
            .absolute()
            .left(px(left))
            .top(px(top))
            .on_mouse_down_out(move |_, _, cx| {
                entity.update(cx, |this, cx| this.close_context_menu(cx));
            })
            .child(surface)
            .into_any_element()
    }

    fn render_footer_menu(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = *cx.theme();
        let viewport = window.viewport_size();
        let has_root = self.state.root.is_some();
        let sort_by = self.settings.sort_by;
        let sort_order = self.settings.sort_order;
        let group = self.settings.group_by_folder;
        let bottom = metrics::SIDEBAR_FOOTER_H + 6.0;
        let left = 8.0_f32;
        let menu_w = (self.state.width - 16.0).clamp(230.0, (f32::from(viewport.width) - 16.0).max(230.0));

        let mut surface = MenuSurface::new("sidebar-footer-menu")
            .width(menu_w)
            .padding(6.)
            .gap(2.);

        surface = surface
            .child(
                MenuItem::new("footer-new-doc", "新建文档")
                    .leading_icon(icons::PLUS)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::FileNew))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_footer_menu_open(false, cx);
                        cx.emit(SidebarEvent::NewDocument);
                    })),
            )
            .child(
                MenuItem::new("footer-search", "搜索…")
                    .leading_icon(icons::SEARCH)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewSearchFiles))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.set_footer_menu_open(false, cx);
                        this.open_search(window, cx);
                    })),
            )
            .child(
                MenuItem::new("footer-choose-folder", "打开文件夹…")
                    .leading_icon(icons::FOLDER_OPEN)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.set_footer_menu_open(false, cx);
                        this.choose_folder_dialog(window, cx);
                    })),
            );

        let root_for_reveal = self.state.root.clone();
        surface = surface.child(
            MenuItem::new("footer-reveal-root", "在文件管理器中显示")
                .leading_icon(icons::FOLDER)
                .disabled(!has_root)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_footer_menu_open(false, cx);
                    if let Some(root) = &root_for_reveal {
                        let _ = reveal_in_explorer(root);
                    }
                })),
        );

        let order_suffix = match sort_order {
            SortOrder::Asc => "（升序）",
            SortOrder::Desc => "（降序）",
        };
        let sort_btn = |id: &'static str, icon: &'static str, by: SortBy, base_tip: &'static str| {
            let active = sort_by == by;
            let tip = if active {
                format!("{base_tip}{order_suffix}")
            } else {
                base_tip.to_string()
            };
            IconButton::new(id, icon)
                .size(IconButtonSize::Md)
                .icon_size(13.)
                .active(active)
                .stop_propagation()
                .tooltip(tip)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_sort(by, cx);
                }))
        };

        let group_btn = IconButton::new("fsort-group", icons::FOLDER_GROUP)
            .size(IconButtonSize::Md)
            .icon_size(13.)
            .active(group)
            .stop_propagation()
            .tooltip("按文件夹分组")
            .on_click(cx.listener(|this, _, _, cx| {
                this.toggle_group_by_folder(cx);
            }));

        surface = surface.child(Divider::horizontal().my(2.)).child(
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .px(px(6.))
                .py(px(2.))
                .child(group_btn)
                .child(div().w(px(1.)).h(px(16.)).mx(px(2.)).bg(theme.borders.subtle))
                .child(sort_btn("nat", icons::SORT_NATURAL, SortBy::Natural, "自然排序"))
                .child(sort_btn("name", icons::SORT_ALPHA, SortBy::Name, "按文件名排序"))
                .child(sort_btn("mod", icons::SORT_MODIFIED, SortBy::Modified, "按修改时间排序"))
                .child(sort_btn("cre", icons::SORT_CREATED, SortBy::Created, "按创建时间排序")),
        );

        let mut locations: Vec<(PathBuf, bool, bool)> = Vec::new();
        if let Some(root) = &self.state.root {
            let is_pinned = self.settings.pinned_folders.contains(root);
            locations.push((root.clone(), true, is_pinned));
        }
        for p in &self.settings.pinned_folders {
            if !locations.iter().any(|(f, _, _)| f == p) {
                locations.push((p.clone(), false, true));
            }
        }
        for p in &self.settings.recent_folders {
            if !locations.iter().any(|(f, _, _)| f == p) {
                locations.push((p.clone(), false, false));
            }
        }

        if !locations.is_empty() {
            let mut loc_list = div()
                .id("footer-loc-list")
                .flex()
                .flex_col()
                .gap(px(1.))
                .max_h(px(180.))
                .overflow_y_scroll()
                .track_scroll(self.state.footer_menu_scroll.handle());

            for (idx, (folder, is_current, pinned)) in locations.into_iter().take(8).enumerate() {
                let label = folder
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| folder.display().to_string());
                let path_tip: SharedString = folder.display().to_string().into();
                let f_mount = folder.clone();
                let f_pin = folder.clone();
                let f_del = folder.clone();
                let hover_key: SharedString = format!("footer-loc:{}", folder.display()).into();
                let hover_key_ev = hover_key.clone();
                let hover_t = self.state.overlay_hover.progress(&hover_key);

                let label_color = if is_current {
                    theme.text.primary
                } else {
                    mix(theme.text.secondary, theme.text.primary, hover_t)
                };

                let folder_tip_id = ElementId::from(("footer-folder-tip", idx));
                let folder_label = attach_anchored_tooltip(
                    div()
                        .id(folder_tip_id.clone())
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .child(label),
                    folder_tip_id,
                    path_tip,
                    cx,
                );

                let mut row = div()
                    .id(("footer-loc-row", idx))
                    .w_full()
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(px(5.))
                    .cursor(CursorStyle::PointingHand)
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12.5))
                    .text_color(label_color)
                    .when(is_current, |el| el.bg(theme.states.selected))
                    .when(!is_current && hover_t > 0.01, |el| {
                        el.bg(fade(theme.states.hover, hover_t))
                    })
                    .on_hover(cx.listener(move |this, &hovered, _, cx| {
                        this.set_overlay_hover(hover_key_ev.clone(), hovered, cx);
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.sync_hover_from_window(window);
                        this.set_footer_menu_open(false, cx);
                        this.mount_folder(f_mount.clone(), true, cx);
                    }))
                    .child(
                        div()
                            .w(px(14.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .when(is_current, |slot| {
                                slot.child(icons::icon(icons::CHECK, 11., theme.accent.primary))
                            }),
                    )
                    .child(folder_label);

                // 无外框纯图标操作：已置顶时常驻摆正的强调色图钉；未置顶仅悬停淡入倾斜图钉与移除图标。
                if pinned || hover_t > 0.01 {
                    let pin_id = ElementId::from(("footer-pin", idx));
                    let pin_fg = if pinned {
                        theme.accent.primary
                    } else {
                        theme.text.muted
                    };
                    let pin_hover_fg = if pinned {
                        mix(theme.accent.primary, theme.text.primary, 0.25)
                    } else {
                        theme.text.primary
                    };
                    let pin_angle = if pinned {
                        0.0
                    } else {
                        std::f32::consts::FRAC_PI_4
                    };
                    let pin_btn = attach_anchored_tooltip(
                        div()
                            .id(pin_id.clone())
                            .w(px(20.))
                            .h(px(20.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor(CursorStyle::PointingHand)
                            .text_color(pin_fg)
                            .when(!pinned, |el| el.opacity(hover_t))
                            .hover(move |s| s.text_color(pin_hover_fg))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_pin_folder(&f_pin, cx);
                            }))
                            .child(
                                icons::inherit(icons::PIN, 12.)
                                    .with_rotation(Radians(pin_angle)),
                            ),
                        pin_id,
                        if pinned { "取消固定" } else { "固定" }.into(),
                        cx,
                    );
                    row = row.child(pin_btn);
                }

                if !is_current && hover_t > 0.01 {
                    let rm_id = ElementId::from(("footer-rm", idx));
                    let rm_btn = attach_anchored_tooltip(
                        div()
                            .id(rm_id.clone())
                            .w(px(20.))
                            .h(px(20.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor(CursorStyle::PointingHand)
                            .text_color(theme.text.muted)
                            .opacity(hover_t)
                            .hover(move |s| s.text_color(theme.accent.danger))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.remove_folder_from_list(&f_del, cx);
                            }))
                            .child(icons::inherit(icons::CLOSE, 10.)),
                        rm_id,
                        "从列表中移除".into(),
                        cx,
                    );
                    row = row.child(rm_btn);
                }

                loc_list = loc_list.child(row);
            }

            surface = surface
                .child(Divider::horizontal().my(2.))
                .child(
                    div()
                        .px(px(8.))
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text.muted)
                        .child("目录"),
                )
                .child(smooth_scroll_box(loc_list, &self.state.footer_menu_scroll));
        }

        let trigger_bounds = self.state.footer_trigger_bounds.clone();
        let entity = cx.entity().clone();
        div()
            .id("sidebar-footer-panel")
            .absolute()
            .left(px(left))
            .bottom(px(bottom))
            .max_h(px((f32::from(viewport.height) - metrics::TITLEBAR_H - 64.0).max(200.0)))
            .on_mouse_down_out(move |event, window, cx| {
                if !trigger_bounds.get().contains(&event.position) {
                    entity.update(cx, |this, cx| {
                        this.sync_hover_from_window(window);
                        this.set_footer_menu_open(false, cx);
                    });
                }
            })
            .child(surface)
            .into_any_element()
    }
}
