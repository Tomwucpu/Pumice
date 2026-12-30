//! 侧栏文件夹树视图、无文件夹空态（含最近打开文件）与行内新建/重命名渲染。

use gpui::{prelude::*, *};
use pumice_storage::split_name_parts;

use super::{
    SidebarEvent, SidebarView,
    state::{ContextTarget, DragBadge, DraggedEntry, InlineEdit, VisibleTreeItem},
};
use crate::ui::{
    SplitFilename, attach_anchored_tooltip, bind_submit_cancel, icons,
    theme::{ActiveTheme, fade, metrics, mix},
};

const SETTLED_EPSILON: f32 = 0.0005;

impl SidebarView {
    pub(super) fn render_tree(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = *cx.theme();
        let Some(root) = self.state.root.clone() else {
            return self.render_no_folder(cx);
        };

        let items = self.state.cached_tree_items();
        let inline_create = match &self.state.inline_edit {
            Some(InlineEdit::Create { dir, is_dir, field }) => {
                Some((dir.clone(), *is_dir, field.clone()))
            }
            _ => None,
        };
        let inline_rename = match &self.state.inline_edit {
            Some(InlineEdit::Rename { path, is_dir, field }) => {
                Some((path.clone(), *is_dir, field.clone()))
            }
            _ => None,
        };

        let create_slot = inline_create.as_ref().and_then(|(dir, is_dir, field)| {
            if dir == &root {
                Some((0usize, 0usize, *is_dir, field))
            } else {
                items.iter().enumerate().find_map(|(idx, item)| {
                    (item.entry.is_dir && item.expanded && &item.entry.path == dir)
                        .then_some((idx + 1, item.depth + 1, *is_dir, field))
                })
            }
        });

        let total_rows = items.len() + usize::from(create_slot.is_some());
        if total_rows == 0 {
            return div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .px(px(10.))
                        .py(px(16.))
                        .text_size(px(metrics::SIDEBAR_FONT_BASE))
                        .text_color(theme.text.muted)
                        .child("文件夹为空或无匹配文件"),
                )
                .into_any_element();
        }

        const TREE_OVERSCAN_ROWS: usize = 10;
        const FALLBACK_VIEWPORT_H: f32 = 900.0;
        let row_h = metrics::TREE_ROW_H;
        let handle = self.state.scroll.handle();
        let scroll_y = (-f32::from(handle.offset().y)).max(0.0);
        let raw_vp_h = f32::from(handle.bounds().size.height);
        let vp_h = if raw_vp_h > 1.0 {
            raw_vp_h
        } else {
            FALLBACK_VIEWPORT_H
        };
        let first = ((scroll_y / row_h).floor() as usize)
            .saturating_sub(TREE_OVERSCAN_ROWS)
            .min(total_rows);
        let last = (((scroll_y + vp_h) / row_h).ceil() as usize + TREE_OVERSCAN_ROWS).min(total_rows);

        let mut list = div().flex().flex_col();
        if first > 0 {
            list = list.child(div().h(px(first as f32 * row_h)).flex_shrink_0());
        }

        for row_idx in first..last {
            if let Some((slot_idx, depth, is_dir, field)) = create_slot {
                if row_idx == slot_idx {
                    list = list.child(self.render_inline_create_row(depth, is_dir, field, window, cx));
                    continue;
                }
                let item_idx = if row_idx > slot_idx { row_idx - 1 } else { row_idx };
                let item = &items[item_idx];
                let rename_field = inline_rename
                    .as_ref()
                    .and_then(|(p, _, f)| (p == &item.entry.path).then_some(f));
                list = list.child(self.render_tree_row(item, rename_field, window, cx));
            } else {
                let item = &items[row_idx];
                let rename_field = inline_rename
                    .as_ref()
                    .and_then(|(p, _, f)| (p == &item.entry.path).then_some(f));
                list = list.child(self.render_tree_row(item, rename_field, window, cx));
            }
        }

        if last < total_rows {
            list = list.child(div().h(px((total_rows - last) as f32 * row_h)).flex_shrink_0());
        }

        list.into_any_element()
    }

    fn render_tree_row(
        &self,
        item: &VisibleTreeItem,
        rename_field: Option<&Entity<crate::ui::Field>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = *cx.theme();
        let entry = &item.entry;
        let path = entry.path.clone();
        let is_dir = entry.is_dir;
        let active = !is_dir && self.active_path.as_ref() == Some(&path);
        let active_t = if is_dir { 0.0 } else { self.state.active_progress(&path) };
        let kb_selected = self.state.selected_path.as_ref() == Some(&path);
        let indent = 8.0 + item.depth as f32 * 14.0;
        let key: SharedString = format!("tree:{}", path.display()).into();
        let hover_t = self.state.item_hover.progress(&key);
        let lit = active_t.max(hover_t);

        let chevron = if is_dir {
            div()
                .w(px(12.))
                .h(px(12.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(icons::icon(
                    if item.expanded {
                        icons::CHEVRON_DOWN
                    } else {
                        icons::CHEVRON_RIGHT
                    },
                    metrics::SIDEBAR_CHEVRON_TREE,
                    mix(theme.text.muted, theme.text.secondary, hover_t),
                ))
                .into_any_element()
        } else {
            div().w(px(12.)).h(px(12.)).flex_shrink_0().into_any_element()
        };

        let icon_color = if is_dir {
            mix(theme.text.muted, theme.text.secondary, hover_t)
        } else {
            mix(
                mix(theme.text.muted, theme.text.secondary, hover_t * 0.5),
                theme.accent.primary,
                active_t,
            )
        };
        let icon = icons::icon(
            if is_dir {
                if item.expanded {
                    icons::FOLDER_OPEN
                } else {
                    icons::FOLDER
                }
            } else {
                icons::FILE
            },
            metrics::SIDEBAR_ICON_MD,
            icon_color,
        );

        let name_cell: AnyElement = if let Some(field) = rename_field {
            if !field.read(cx).focus().is_focused(window) {
                field.read(cx).focus().focus(window);
            }
            let owner_enter = cx.entity().clone();
            let owner_esc = cx.entity().clone();
            bind_submit_cancel(
                div().flex_1().min_w_0().child(field.clone()),
                move |window, cx| owner_enter.update(cx, |this, cx| this.commit_inline_edit(window, cx)),
                move |_, cx| owner_esc.update(cx, |this, cx| this.cancel_inline_edit(cx)),
            )
            .into_any_element()
        } else if is_dir {
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(mix(theme.text.secondary, theme.text.primary, lit))
                .child(entry.name.clone())
                .into_any_element()
        } else {
            let text_color = mix(theme.text.secondary, theme.text.primary, lit);
            let ext_color: Rgba = fade(theme.text.muted, 0.72).into();
            SplitFilename::new(entry.stem.clone(), entry.ext.clone())
                .colors(text_color, ext_color)
                .font_size(metrics::SIDEBAR_FONT_BASE)
                .ext_size(metrics::SIDEBAR_FONT_EXT)
                .font_weight(if active_t > 0.5 {
                    FontWeight(550.)
                } else {
                    FontWeight::NORMAL
                })
                .into_any_element()
        };

        let is_renaming = rename_field.is_some();
        let drag_payload = DraggedEntry {
            path: path.clone(),
            name: entry.name.clone(),
            is_dir,
            editable: entry.editable,
        };
        let target_ctx = if is_dir {
            ContextTarget::Folder(path.clone())
        } else {
            ContextTarget::File(path.clone())
        };
        let click_entry = entry.clone();
        let row_path = path.clone();
        let mid_path = path.clone();
        let drop_dir = if is_dir { path.clone() } else { item.parent.clone() };
        let hover_key = key.clone();

        let row = div()
            .id(key)
            .relative()
            .flex()
            .items_center()
            .gap(px(5.))
            .h(px(metrics::TREE_ROW_H))
            .pl(px(indent))
            .pr(px(8.))
            .rounded(px(6.))
            .cursor_pointer()
            .text_size(px(metrics::SIDEBAR_FONT_BASE))
            .when(!is_dir && !entry.editable, |el| el.opacity(0.65))
            .bg(fade(theme.states.hover, hover_t * (1.0 - active_t)))
            .when(kb_selected && !active && !is_renaming, |el| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(6.))
                        .border(px(1.5))
                        .border_color(fade(theme.accent.primary, 0.85)),
                )
            })
            .when(active_t > SETTLED_EPSILON, |el| {
                el.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(4.))
                        .bottom(px(4.))
                        .w(px(3.))
                        .rounded_r(px(2.))
                        .bg(fade(theme.accent.primary, active_t)),
                )
            })
            .on_hover(cx.listener(move |this, &hovered, _, cx| {
                this.set_item_hover(hover_key.clone(), hovered, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.state.selected_path = Some(row_path.clone());
                    this.open_context_menu(event.position, target_ctx.clone(), cx);
                }),
            )
            .when(!is_renaming, |el| {
                el.on_click(cx.listener(move |this, _, window, cx| {
                    this.state.selected_path = Some(click_entry.path.clone());
                    this.state.focus.focus(window);
                    this.open_entry(&click_entry, cx);
                }))
                .when(!is_dir && entry.editable, |el| {
                    el.on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |_, _, _, cx| {
                            cx.stop_propagation();
                            cx.emit(SidebarEvent::OpenFileSilent(mid_path.clone()));
                        }),
                    )
                })
                .on_drag(drag_payload, move |drag, _, _, cx| {
                    cx.new(|_| DragBadge {
                        label: drag.name.clone().into(),
                        is_dir: drag.is_dir,
                    })
                })
                .drag_over::<DraggedEntry>(move |style, _, _, _| {
                    style.bg(theme.accent.soft).rounded(px(6.))
                })
                .on_drop(cx.listener(move |this, drag: &DraggedEntry, window, cx| {
                    cx.stop_propagation();
                    this.handle_drop(drag, drop_dir.clone(), window, cx);
                }))
            })
            .child(chevron)
            .child(icon)
            .child(name_cell);

        let tip_id = ElementId::from(SharedString::from(format!("tree-tip:{}", path.display())));
        let mut wrap = div()
            .id(tip_id.clone())
            .relative()
            .rounded(px(6.))
            .bg(fade(theme.states.selected, active_t));
        if !is_dir && !is_renaming {
            let path_tip: SharedString = path.display().to_string().into();
            wrap = attach_anchored_tooltip(wrap, tip_id, path_tip, cx);
        }
        wrap.child(row).into_any_element()
    }

    fn render_inline_create_row(
        &self,
        depth: usize,
        is_dir: bool,
        field: &Entity<crate::ui::Field>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = *cx.theme();
        let indent = 8.0 + depth as f32 * 14.0;
        if !field.read(cx).focus().is_focused(window) {
            field.read(cx).focus().focus(window);
        }

        let owner_enter = cx.entity().clone();
        let owner_esc = cx.entity().clone();
        let field_box = bind_submit_cancel(
            div().flex_1().min_w_0().child(field.clone()),
            move |window, cx| owner_enter.update(cx, |this, cx| this.commit_inline_edit(window, cx)),
            move |_, cx| owner_esc.update(cx, |this, cx| this.cancel_inline_edit(cx)),
        );

        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(metrics::TREE_ROW_H))
            .pl(px(indent + 16.))
            .pr(px(6.))
            .child(icons::icon(
                if is_dir { icons::FOLDER } else { icons::FILE },
                metrics::SIDEBAR_ICON_SM,
                theme.accent.primary,
            ))
            .child(field_box)
            .into_any_element()
    }

    pub(super) fn render_no_folder(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = *cx.theme();
        let mut panel = div().flex().flex_col().gap(px(8.)).pt(px(4.));

        let open_key: SharedString = "empty-open-folder".into();
        let open_hover = self.state.item_hover.progress(&open_key);
        let open_btn = div()
            .id("empty-open-folder")
            .mx(px(4.))
            .px(px(12.))
            .py(px(10.))
            .rounded(px(8.))
            .bg(mix(
                theme.accent.soft,
                fade(theme.accent.primary, 0.18).into(),
                open_hover,
            ))
            .border_1()
            .border_color(fade(theme.accent.primary, 0.35))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(px(metrics::SIDEBAR_FONT_BASE))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.accent.primary)
            .on_hover(cx.listener(move |this, &hovered, _, cx| {
                this.set_item_hover(open_key.clone(), hovered, cx);
            }))
            .on_click(cx.listener(|this, _, window, cx| this.choose_folder_dialog(window, cx)))
            .child(icons::icon(icons::FOLDER_OPEN, metrics::SIDEBAR_ICON_LG, theme.accent.primary))
            .child("打开文件夹…");
        panel = panel.child(open_btn);

        if !self.recent_files.is_empty() {
            panel = panel.child(
                div()
                    .px(px(8.))
                    .pt(px(6.))
                    .text_size(px(metrics::SIDEBAR_FONT_META))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text.muted)
                    .child("最近打开的文件"),
            );
            for (index, path) in self.recent_files.iter().cloned().enumerate() {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let (stem, ext) = split_name_parts(&name, false);
                let active_t = self.state.active_progress(&path);
                let key: SharedString = format!("recent:{index}").into();
                let hover_t = self.state.item_hover.progress(&key);
                let lit = active_t.max(hover_t);
                let hover_key = key.clone();
                let click_path = path.clone();
                let mid_path = path.clone();
                let drag_payload = DraggedEntry {
                    path: path.clone(),
                    name: name.clone(),
                    is_dir: false,
                    editable: true,
                };
                let recent_tip_id = ElementId::from(("recent-doc-tip", index));
                let path_tip: SharedString = path.display().to_string().into();

                let recent_row = div()
                    .id(("recent-doc", index))
                    .relative()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(metrics::TREE_ROW_H))
                    .px(px(10.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_size(px(metrics::SIDEBAR_FONT_BASE))
                    .bg(fade(theme.states.hover, hover_t * (1.0 - active_t)))
                    .on_hover(cx.listener(move |this, &hovered, _, cx| {
                        this.set_item_hover(hover_key.clone(), hovered, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |_, _, _, cx| {
                            cx.stop_propagation();
                            cx.emit(SidebarEvent::OpenFileSilent(mid_path.clone()));
                        }),
                    )
                    .on_drag(drag_payload, move |drag, _, _, cx| {
                        cx.new(|_| DragBadge {
                            label: drag.name.clone().into(),
                            is_dir: false,
                        })
                    })
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(SidebarEvent::OpenFile(click_path.clone()));
                    }))
                    .child(icons::icon(
                        icons::FILE,
                        metrics::SIDEBAR_ICON_SM,
                        mix(theme.text.muted, theme.accent.primary, active_t),
                    ))
                    .child(
                        SplitFilename::new(stem, ext)
                            .colors(
                                mix(theme.text.secondary, theme.text.primary, lit),
                                fade(theme.text.muted, 0.72).into(),
                            )
                            .font_size(metrics::SIDEBAR_FONT_BASE)
                            .ext_size(metrics::SIDEBAR_FONT_EXT),
                    );

                let recent_wrap = attach_anchored_tooltip(
                    div()
                        .id(recent_tip_id.clone())
                        .relative()
                        .rounded(px(5.))
                        .bg(fade(theme.states.selected, active_t)),
                    recent_tip_id,
                    path_tip,
                    cx,
                )
                .child(recent_row);

                panel = panel.child(recent_wrap);
            }
        } else {
            panel = panel.child(
                div()
                    .px(px(10.))
                    .py(px(10.))
                    .text_size(px(metrics::SIDEBAR_FONT_SECONDARY))
                    .text_color(theme.text.muted)
                    .child("打开文件夹浏览与搜索本地笔记"),
            );
        }

        panel.into_any_element()
    }
}
