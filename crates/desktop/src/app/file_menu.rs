//! 主页标题栏「文件」下拉菜单（横线分组 + 快捷键纯文本提示 + 「打开最近文件」二级浮层）。

use std::{
    cell::Cell,
    path::PathBuf,
    rc::Rc,
};

use gpui::{prelude::*, *};
use pumice_storage::{MAX_RECENT_FILES, ShortcutCommandId, split_name_parts};

use super::{Workspace, files::Destination};
use crate::ui::{
    AppShortcuts, Divider, EmptyState, IconButton, IconButtonSize, MenuItem, MenuSurface,
    SUBMENU_GAP, SplitFilename, anim, elevate_layer, icons,
    theme::{ActiveTheme, metrics},
    tooltip_text,
};

const MAIN_MENU_W: f32 = 248.;
const RECENT_MENU_W: f32 = 296.;
const MENU_LEFT: f32 = 10.;

fn bounds_hit(bounds: Bounds<Pixels>, pos: Point<Pixels>) -> bool {
    f32::from(bounds.size.width) > 0.0
        && f32::from(bounds.size.height) > 0.0
        && bounds.contains(&pos)
}

pub struct FileMenuState {
    pub open: bool,
    pub gen_id: usize,
    pub recent_open: bool,
    pub recent_gen_id: usize,
    pub trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub main_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub submenu_bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl Default for FileMenuState {
    fn default() -> Self {
        Self {
            open: false,
            gen_id: 0,
            recent_open: false,
            recent_gen_id: 0,
            trigger_bounds: Rc::new(Cell::new(Bounds::default())),
            main_bounds: Rc::new(Cell::new(Bounds::default())),
            submenu_bounds: Rc::new(Cell::new(Bounds::default())),
        }
    }
}

impl FileMenuState {
    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open();
        }
    }

    pub fn open(&mut self) {
        self.open = true;
        self.recent_open = false;
        self.main_bounds.set(Bounds::default());
        self.submenu_bounds.set(Bounds::default());
        self.gen_id += 1;
    }

    pub fn close(&mut self) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        self.recent_open = false;
        self.main_bounds.set(Bounds::default());
        self.submenu_bounds.set(Bounds::default());
        true
    }

    pub fn set_recent_open(&mut self, open: bool) -> bool {
        if self.recent_open == open {
            return false;
        }
        self.recent_open = open;
        self.submenu_bounds.set(Bounds::default());
        if open {
            self.recent_gen_id += 1;
        }
        true
    }

    pub fn render(
        &self,
        has_doc: bool,
        has_path: bool,
        conflict: bool,
        recent_files: &[PathBuf],
        viewport: Size<Pixels>,
        entity: &Entity<Workspace>,
        cx: &App,
    ) -> Option<AnyElement> {
        if !self.open {
            return None;
        }
        let theme = *cx.theme();
        let top = metrics::TITLEBAR_H + 4.;
        let trigger_left = f32::from(self.trigger_bounds.get().origin.x);
        let main_left = if trigger_left > 1.0 {
            trigger_left
        } else {
            MENU_LEFT
        };

        let close_recent_hover = |target: Entity<Workspace>| {
            move |hovered: &bool, _: &mut Window, cx: &mut App| {
                if *hovered {
                    target.update(cx, |this, cx| {
                        if this.file_menu.set_recent_open(false) {
                            cx.notify();
                        }
                    });
                }
            }
        };

        // 组 1：新建 / 新建窗口 / 打开 / 打开文件夹 / 快速打开 / 打开最近文件 ▸
        let e_new = entity.clone();
        let e_new_win = entity.clone();
        let e_open = entity.clone();
        let e_open_folder = entity.clone();
        let e_quick = entity.clone();
        let e_recent_hover = entity.clone();
        let e_recent_click = entity.clone();

        // 组 2：保存 / 另存为
        let e_save = entity.clone();
        let e_save_as = entity.clone();

        // 组 3：重命名 / 从磁盘重新加载 / 打开文件位置
        let e_rename = entity.clone();
        let e_reload = entity.clone();
        let e_reveal = entity.clone();

        // 组 4：偏好设置
        let e_settings = entity.clone();

        // 组 5：关闭窗口
        let e_close_win = entity.clone();

        let mut reload_item = MenuItem::new("fm-reload", "从磁盘重新加载")
            .leading_icon(icons::REFRESH)
            .disabled(!has_path)
            .on_hover(close_recent_hover(entity.clone()))
            .on_click(move |_, window, cx| {
                e_reload.update(cx, |this, cx| {
                    this.close_file_menu(cx);
                    this.reload_from_disk(window, cx);
                });
            });
        if has_path && conflict {
            reload_item = reload_item.badge_dot(theme.accent.primary);
        }

        let main_surface = MenuSurface::new("file-menu-surface")
            .width(MAIN_MENU_W)
            .padding(6.)
            .radius(10.)
            .elevate(false)
            .child(
                MenuItem::new("fm-new", "新建")
                    .leading_icon(icons::PLUS)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::FileNew))
                    .on_hover(close_recent_hover(entity.clone()))
                    .on_click(move |_, window, cx| {
                        e_new.update(cx, |this, cx| {
                            this.close_file_menu(cx);
                            this.visit(Destination::New, window, cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("fm-new-window", "新建窗口")
                    .leading_icon(icons::NEW_WINDOW)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::FileNewWindow))
                    .on_hover(close_recent_hover(entity.clone()))
                    .on_click(move |_, _, cx| {
                        e_new_win.update(cx, |this, cx| {
                            this.close_file_menu(cx);
                            this.open_new_window(cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("fm-open", "打开…")
                    .leading_icon(icons::FOLDER_OPEN)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::FileOpen))
                    .on_hover(close_recent_hover(entity.clone()))
                    .on_click(move |_, window, cx| {
                        e_open.update(cx, |this, cx| {
                            this.close_file_menu(cx);
                            this.open_dialog(window, cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("fm-open-folder", "打开文件夹…")
                    .leading_icon(icons::FOLDER)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::FileOpenFolder))
                    .on_hover(close_recent_hover(entity.clone()))
                    .on_click(move |_, window, cx| {
                        e_open_folder.update(cx, |this, cx| {
                            this.close_file_menu(cx);
                            this.sidebar
                                .update(cx, |sb, cx| sb.choose_folder_dialog(window, cx));
                        });
                    }),
            )
            .child(
                MenuItem::new("fm-quick-open", "快速打开…")
                    .leading_icon(icons::SEARCH)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::FileQuickOpen))
                    .on_hover(close_recent_hover(entity.clone()))
                    .on_click(move |_, window, cx| {
                        e_quick.update(cx, |this, cx| {
                            this.close_file_menu(cx);
                            this.open_quick_open(window, cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("fm-recent", "打开最近文件")
                    .leading_icon(icons::HISTORY)
                    .trailing_icon(icons::CHEVRON_RIGHT)
                    .selected(self.recent_open)
                    .on_hover(move |hovered, _, cx| {
                        if *hovered {
                            e_recent_hover.update(cx, |this, cx| {
                                if this.file_menu.set_recent_open(true) {
                                    cx.notify();
                                }
                            });
                        }
                    })
                    .on_click(move |_, _, cx| {
                        e_recent_click.update(cx, |this, cx| {
                            let next = !this.file_menu.recent_open;
                            if this.file_menu.set_recent_open(next) {
                                cx.notify();
                            }
                        });
                    }),
            )
            .child(Divider::horizontal().my(4.).mx(4.))
            .child(
                MenuItem::new("fm-save", "保存")
                    .leading_icon(icons::SAVE)
                    .disabled(!has_doc)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::FileSave))
                    .on_hover(close_recent_hover(entity.clone()))
                    .on_click(move |_, window, cx| {
                        e_save.update(cx, |this, cx| {
                            this.close_file_menu(cx);
                            this.save(false, None, window, cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("fm-save-as", "另存为…")
                    .leading_icon(icons::SAVE_AS)
                    .disabled(!has_doc)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::FileSaveAs))
                    .on_hover(close_recent_hover(entity.clone()))
                    .on_click(move |_, window, cx| {
                        e_save_as.update(cx, |this, cx| {
                            this.close_file_menu(cx);
                            this.save(true, None, window, cx);
                        });
                    }),
            )
            .child(Divider::horizontal().my(4.).mx(4.))
            .child(
                MenuItem::new("fm-rename", "重命名…")
                    .leading_icon(icons::RENAME)
                    .disabled(!has_path)
                    .on_hover(close_recent_hover(entity.clone()))
                    .on_click(move |_, window, cx| {
                        e_rename.update(cx, |this, cx| {
                            this.close_file_menu(cx);
                            this.open_rename_modal(window, cx);
                        });
                    }),
            )
            .child(reload_item)
            .child(
                MenuItem::new("fm-reveal", "打开文件位置")
                    .leading_icon(icons::FOLDER_OPEN)
                    .disabled(!has_path)
                    .on_hover(close_recent_hover(entity.clone()))
                    .on_click(move |_, _, cx| {
                        e_reveal.update(cx, |this, cx| {
                            this.close_file_menu(cx);
                            this.reveal_current_file(cx);
                        });
                    }),
            )
            .child(Divider::horizontal().my(4.).mx(4.))
            .child(
                MenuItem::new("fm-settings", "偏好设置…")
                    .leading_icon(icons::SETTINGS)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::AppOpenSettings))
                    .on_hover(close_recent_hover(entity.clone()))
                    .on_click(move |_, window, cx| {
                        e_settings.update(cx, |this, cx| {
                            this.close_file_menu(cx);
                            this.open_settings(window, cx);
                        });
                    }),
            )
            .child(Divider::horizontal().my(4.).mx(4.))
            .child(
                MenuItem::new("fm-close-window", "关闭窗口")
                    .leading_icon(icons::CLOSE)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::WindowClose))
                    .on_hover(close_recent_hover(entity.clone()))
                    .on_click(move |_, window, cx| {
                        e_close_win.update(cx, |this, cx| {
                            this.close_file_menu(cx);
                            this.visit(Destination::Close, window, cx);
                        });
                    }),
            );

        let main_bounds_read = self.main_bounds.clone();
        let main_bounds_write = self.main_bounds.clone();
        let submenu_bounds_read = self.submenu_bounds.clone();
        let trigger_bounds_read = self.trigger_bounds.clone();
        let owner_dismiss = entity.clone();

        let main_positioned = div()
            .id("file-menu-panel")
            .absolute()
            .top(px(top))
            .left(px(main_left))
            .on_mouse_down_out(move |event, _, cx| {
                if !bounds_hit(trigger_bounds_read.get(), event.position)
                    && !bounds_hit(main_bounds_read.get(), event.position)
                    && !bounds_hit(submenu_bounds_read.get(), event.position)
                {
                    owner_dismiss.update(cx, |this, cx| {
                        this.close_file_menu(cx);
                    });
                }
            })
            .child(anim::fade_slide_in(
                div()
                    .relative()
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                main_bounds_write.set(bounds);
                            },
                            |_, _, _, _| (),
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .child(main_surface),
                ("file-menu-anim", self.gen_id),
                -6.,
                anim::OVERLAY,
            ));

        if !self.recent_open {
            self.submenu_bounds.set(Bounds::default());
        }

        let recent_submenu = self.recent_open.then(|| {
            let items: Vec<&PathBuf> = recent_files.iter().take(MAX_RECENT_FILES).collect();
            let vp_w = f32::from(viewport.width);
            let vp_h = f32::from(viewport.height);
            let right_left = main_left + MAIN_MENU_W + SUBMENU_GAP;
            let sub_left = if right_left + RECENT_MENU_W + 10. <= vp_w {
                right_left
            } else {
                (main_left - RECENT_MENU_W - SUBMENU_GAP).max(8.)
            };
            // 正常不重叠时与主菜单共享渲染层（双向无阴影遮挡）；超窄视口被迫重叠时独立抬层防文字透穿。
            let sub_overlaps =
                sub_left < main_left + MAIN_MENU_W && sub_left + RECENT_MENU_W > main_left;
            let approx_h = 56. + (items.len().max(1) as f32) * 44.;
            let desired_top = top + 6. + 5. * 28.;
            let sub_top = desired_top.min((vp_h - approx_h - 10.).max(top)).max(top);

            let mut surface = MenuSurface::new("file-menu-recent-surface")
                .width(RECENT_MENU_W)
                .padding(6.)
                .radius(10.)
                .elevate(sub_overlaps);

            if items.is_empty() {
                surface = surface.child(EmptyState::new("暂无最近打开的文件").padding(12., 16.));
            } else {
                for (idx, path) in items.iter().enumerate() {
                    let full_str = path.display().to_string();
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&full_str);
                    let (stem, ext) = split_name_parts(name, false);
                    let parent = path
                        .parent()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default();

                    let open_path = (*path).clone();
                    let rm_path = (*path).clone();
                    let owner_open = entity.clone();
                    let owner_rm = entity.clone();

                    let row = div()
                        .id(("fm-recent-item", idx))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(8.))
                        .py(px(5.))
                        .rounded(px(6.))
                        .cursor(CursorStyle::PointingHand)
                        .hover(move |style| style.bg(theme.states.hover))
                        .tooltip(tooltip_text(full_str))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            let target = open_path.clone();
                            owner_open.update(cx, |this, cx| {
                                this.close_file_menu(cx);
                                this.visit(Destination::Open(target), window, cx);
                            });
                        })
                        .child(icons::icon(icons::FILE, 13., theme.text.muted))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(1.))
                                .child(SplitFilename::new(stem, ext).font_size(12.5))
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(theme.text.muted)
                                        .truncate()
                                        .child(parent),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(
                                    IconButton::new(("fm-recent-rm", idx), icons::CLOSE)
                                        .size(IconButtonSize::Xs)
                                        .icon_size(10.)
                                        .danger(true)
                                        .tooltip("从最近文件中移除")
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            let target = rm_path.clone();
                                            owner_rm.update(cx, |this, cx| {
                                                this.remove_recent_file(&target, cx);
                                            });
                                        }),
                                ),
                        );
                    surface = surface.child(row);
                }
            }

            let e_clear = entity.clone();
            surface = surface
                .child(Divider::horizontal().my(4.).mx(4.))
                .child(
                    MenuItem::new("fm-clear-recent", "清除最近文件")
                        .leading_icon(icons::TRASH)
                        .danger(true)
                        .disabled(items.is_empty())
                        .on_click(move |_, _, cx| {
                            e_clear.update(cx, |this, cx| {
                                this.clear_recent_files_only(cx);
                            });
                        }),
                );

            let submenu_bounds_write = self.submenu_bounds.clone();
            div()
                .absolute()
                .top(px(sub_top))
                .left(px(sub_left))
                .child(anim::fade_slide_in(
                    div()
                        .relative()
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    submenu_bounds_write.set(bounds);
                                },
                                |_, _, _, _| (),
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .child(surface),
                    ("file-menu-recent-anim", self.recent_gen_id),
                    -4.,
                    anim::OVERLAY,
                ))
        });

        let mut group = div().absolute().top_0().left_0().child(main_positioned);
        if let Some(sub) = recent_submenu {
            group = group.child(sub);
        }

        Some(elevate_layer(group).into_any_element())
    }
}
