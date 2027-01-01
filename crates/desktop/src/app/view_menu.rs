//! 主页标题栏「视图」下拉菜单（统一勾选槽与实时快捷键提示）。

use std::{cell::Cell, rc::Rc};

use gpui::{prelude::*, *};
use pumice_storage::{ShortcutCommandId, SidebarViewMode};

use super::Workspace;
use crate::ui::{AppShortcuts, Divider, MenuItem, MenuSurface, anim, theme::metrics};

const MAIN_MENU_W: f32 = 248.;
const MENU_LEFT_FALLBACK: f32 = 74.;

fn bounds_hit(bounds: Bounds<Pixels>, pos: Point<Pixels>) -> bool {
    f32::from(bounds.size.width) > 0.0
        && f32::from(bounds.size.height) > 0.0
        && bounds.contains(&pos)
}

#[derive(Clone, Copy, Debug)]
pub struct ViewMenuProps {
    pub has_doc: bool,
    pub sidebar_visible: bool,
    pub sidebar_outline: bool,
    pub sidebar_search: bool,
    pub sidebar_view_mode: SidebarViewMode,
    pub source_mode: bool,
    pub readonly: bool,
    pub focus_mode: bool,
    pub typewriter_mode: bool,
    pub show_status_bar: bool,
    pub show_toolbar_active: bool,
    pub show_live_line_numbers: bool,
    pub is_actual_size: bool,
}

pub struct ViewMenuState {
    pub open: bool,
    pub gen_id: usize,
    pub trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub main_bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl Default for ViewMenuState {
    fn default() -> Self {
        Self {
            open: false,
            gen_id: 0,
            trigger_bounds: Rc::new(Cell::new(Bounds::default())),
            main_bounds: Rc::new(Cell::new(Bounds::default())),
        }
    }
}

impl ViewMenuState {
    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open();
        }
    }

    pub fn open(&mut self) {
        self.open = true;
        self.main_bounds.set(Bounds::default());
        self.gen_id += 1;
    }

    pub fn close(&mut self) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        self.main_bounds.set(Bounds::default());
        true
    }

    pub fn render(
        &self,
        props: ViewMenuProps,
        entity: &Entity<Workspace>,
        cx: &App,
    ) -> Option<AnyElement> {
        if !self.open {
            return None;
        }
        let top = metrics::TITLEBAR_H + 4.;
        let trigger_left = f32::from(self.trigger_bounds.get().origin.x);
        let main_left = if trigger_left > 1.0 {
            trigger_left
        } else {
            MENU_LEFT_FALLBACK
        };

        let outline_active = props.sidebar_visible && props.sidebar_outline && !props.sidebar_search;
        let file_list_active = props.sidebar_visible
            && !props.sidebar_outline
            && !props.sidebar_search
            && props.sidebar_view_mode == SidebarViewMode::Library;
        let file_tree_active = props.sidebar_visible
            && !props.sidebar_outline
            && !props.sidebar_search
            && props.sidebar_view_mode == SidebarViewMode::Tree;
        let search_active = props.sidebar_visible && props.sidebar_search;

        // 组 1：侧边栏与面板直达
        let e_sidebar = entity.clone();
        let e_outline = entity.clone();
        let e_file_list = entity.clone();
        let e_file_tree = entity.clone();
        let e_search = entity.clone();
        let e_replace = entity.clone();
        let e_palette = entity.clone();
        // 组 2：编辑模式
        let e_source = entity.clone();
        let e_readonly = entity.clone();
        // 组 3：专注与打字机
        let e_focus = entity.clone();
        let e_typewriter = entity.clone();
        // 组 4：辅助界面显隐
        let e_status_bar = entity.clone();
        let e_toolbar = entity.clone();
        let e_live_line_numbers = entity.clone();
        // 组 5：缩放
        let e_zoom_reset = entity.clone();
        let e_zoom_in = entity.clone();
        let e_zoom_out = entity.clone();

        let surface = MenuSurface::new("view-menu-surface")
            .width(MAIN_MENU_W)
            .padding(6.)
            .radius(10.)
            // 组 1
            .child(
                MenuItem::new("vm-toggle-sidebar", "侧边栏")
                    .checkmark(props.sidebar_visible)
                    .selected(props.sidebar_visible)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewToggleSidebar))
                    .on_click(move |_, window, cx| {
                        e_sidebar.update(cx, |this, cx| {
                            this.close_view_menu(cx);
                            this.toggle_sidebar(window, cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("vm-outline", "大纲")
                    .checkmark(outline_active)
                    .selected(outline_active)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewOutline))
                    .on_click(move |_, _, cx| {
                        e_outline.update(cx, |this, cx| {
                            this.close_view_menu(cx);
                            this.show_outline_panel(cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("vm-file-list", "文档列表")
                    .checkmark(file_list_active)
                    .selected(file_list_active)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewFileList))
                    .on_click(move |_, _, cx| {
                        e_file_list.update(cx, |this, cx| {
                            this.close_view_menu(cx);
                            this.show_file_list_panel(cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("vm-file-tree", "文件树")
                    .checkmark(file_tree_active)
                    .selected(file_tree_active)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewFileTree))
                    .on_click(move |_, _, cx| {
                        e_file_tree.update(cx, |this, cx| {
                            this.close_view_menu(cx);
                            this.show_file_tree_panel(cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("vm-search", "搜索")
                    .checkmark(search_active)
                    .selected(search_active)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewSearchFiles))
                    .on_click(move |_, window, cx| {
                        e_search.update(cx, |this, cx| {
                            this.close_view_menu(cx);
                            this.sidebar.update(cx, |sb, cx| sb.open_search(window, cx));
                            this.sync_overlay_blocks(cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("vm-replace", "查找和替换")
                    .disabled(!props.has_doc)
                    .checkmark(false)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewReplace))
                    .on_click(move |_, window, cx| {
                        e_replace.update(cx, |this, cx| {
                            this.close_view_menu(cx);
                            this.open_find(true, window, cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("vm-palette", "命令面板")
                    .checkmark(false)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewPalette))
                    .on_click(move |_, window, cx| {
                        e_palette.update(cx, |this, cx| this.open_palette(window, cx));
                    }),
            )
            .child(Divider::horizontal().my(4.).mx(4.))
            // 组 2
            .child(
                MenuItem::new("vm-source", "源代码模式")
                    .disabled(!props.has_doc)
                    .checkmark(props.has_doc && props.source_mode)
                    .selected(props.has_doc && props.source_mode)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewToggleSource))
                    .on_click(move |_, window, cx| {
                        e_source.update(cx, |this, cx| {
                            this.close_view_menu(cx);
                            this.toggle_source_mode(window, cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("vm-readonly", "只读模式")
                    .disabled(!props.has_doc)
                    .checkmark(props.has_doc && props.readonly)
                    .selected(props.has_doc && props.readonly)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewTogglePreviewMode))
                    .on_click(move |_, window, cx| {
                        e_readonly.update(cx, |this, cx| {
                            this.close_view_menu(cx);
                            this.toggle_preview_mode(window, cx);
                        });
                    }),
            )
            .child(Divider::horizontal().my(4.).mx(4.))
            // 组 3
            .child(
                MenuItem::new("vm-focus-mode", "专注模式")
                    .checkmark(props.focus_mode)
                    .selected(props.focus_mode)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewToggleFocusMode))
                    .on_click(move |_, _, cx| {
                        e_focus.update(cx, |this, cx| {
                            this.close_view_menu(cx);
                            this.toggle_focus_mode(cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("vm-typewriter-mode", "打字机模式")
                    .checkmark(props.typewriter_mode)
                    .selected(props.typewriter_mode)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewToggleTypewriterMode))
                    .on_click(move |_, _, cx| {
                        e_typewriter.update(cx, |this, cx| {
                            this.close_view_menu(cx);
                            this.toggle_typewriter_mode(cx);
                        });
                    }),
            )
            .child(Divider::horizontal().my(4.).mx(4.))
            // 组 4
            .child(
                MenuItem::new("vm-status-bar", "状态栏")
                    .checkmark(props.show_status_bar)
                    .selected(props.show_status_bar)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewToggleStatusBar))
                    .on_click(move |_, _, cx| {
                        e_status_bar.update(cx, |this, cx| {
                            this.close_view_menu(cx);
                            this.toggle_status_bar(cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("vm-toolbar", "工具栏")
                    .checkmark(props.show_toolbar_active)
                    .selected(props.show_toolbar_active)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewToggleToolbar))
                    .on_click(move |_, _, cx| {
                        e_toolbar.update(cx, |this, cx| {
                            this.close_view_menu(cx);
                            this.toggle_toolbar(cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("vm-live-line-numbers", "实时模式行号")
                    .checkmark(props.show_live_line_numbers)
                    .selected(props.show_live_line_numbers)
                    .on_click(move |_, _, cx| {
                        e_live_line_numbers.update(cx, |this, cx| {
                            this.close_view_menu(cx);
                            this.toggle_live_line_numbers(cx);
                        });
                    }),
            )
            .child(Divider::horizontal().my(4.).mx(4.))
            // 组 5
            .child(
                MenuItem::new("vm-zoom-reset", "实际大小")
                    .checkmark(props.is_actual_size)
                    .selected(props.is_actual_size)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewZoomReset))
                    .on_click(move |_, _, cx| {
                        e_zoom_reset.update(cx, |this, cx| {
                            this.close_view_menu(cx);
                            this.reset_zoom(cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("vm-zoom-in", "放大")
                    .checkmark(false)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewZoomIn))
                    .on_click(move |_, _, cx| {
                        e_zoom_in.update(cx, |this, cx| {
                            this.close_view_menu(cx);
                            this.step_zoom(1, cx);
                        });
                    }),
            )
            .child(
                MenuItem::new("vm-zoom-out", "缩小")
                    .checkmark(false)
                    .shortcut(cx.shortcut_text(ShortcutCommandId::ViewZoomOut))
                    .on_click(move |_, _, cx| {
                        e_zoom_out.update(cx, |this, cx| {
                            this.close_view_menu(cx);
                            this.step_zoom(-1, cx);
                        });
                    }),
            );

        let trigger_bounds_read = self.trigger_bounds.clone();
        let main_bounds_read = self.main_bounds.clone();
        let main_bounds_write = self.main_bounds.clone();
        let owner_dismiss = entity.clone();

        let positioned = div()
            .id("view-menu-panel")
            .absolute()
            .top(px(top))
            .left(px(main_left))
            .on_mouse_down_out(move |event, _, cx| {
                if !bounds_hit(trigger_bounds_read.get(), event.position)
                    && !bounds_hit(main_bounds_read.get(), event.position)
                {
                    owner_dismiss.update(cx, |this, cx| {
                        this.close_view_menu(cx);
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
                    .child(surface),
                ("view-menu-anim", self.gen_id),
                -6.,
                anim::OVERLAY,
            ));

        Some(positioned.into_any_element())
    }
}
