//! 侧栏平铺文件库视图：三行摘要卡片、相对时间与超限提示。

use gpui::{prelude::*, *};
use pumice_storage::{LibraryItem, LibraryScanResult, SidebarViewMode};

use super::{
    SidebarView,
    state::{ContextTarget, InlineEdit},
    time::format_relative_time,
};
use crate::ui::{
    SplitFilename, attach_anchored_tooltip, bind_submit_cancel,
    theme::{ActiveTheme, fade, metrics, mix},
};

const SETTLED_EPSILON: f32 = 0.0005;

impl SidebarView {
    pub(super) fn render_library(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = *cx.theme();
        if self.state.root.is_none() {
            return self.render_no_folder(cx);
        }

        if self.state.library_loading && self.state.library.is_none() {
            return div()
                .px(px(10.))
                .py(px(24.))
                .text_size(px(12.5))
                .text_color(theme.text.muted)
                .child("正在加载文件列表…")
                .into_any_element();
        }

        match &self.state.library {
            None => div().into_any_element(),
            Some(LibraryScanResult::Oversize { limit }) => {
                self.render_oversize_notice(*limit, cx)
            }
            Some(LibraryScanResult::Items(items)) if items.is_empty() => div()
                .px(px(10.))
                .py(px(24.))
                .text_size(px(12.5))
                .text_color(theme.text.muted)
                .child("文件列表为空")
                .into_any_element(),
            Some(LibraryScanResult::Items(items)) => {
                let now = std::time::SystemTime::now();
                let show_dir = self.settings.group_by_folder
                    || items.iter().any(|it| !it.entry.rel_dir.is_empty());
                let mut list = div().flex().flex_col();
                for item in items {
                    list = list.child(self.render_library_card(item, show_dir, now, window, cx));
                }
                list.into_any_element()
            }
        }
    }

    fn render_library_card(
        &self,
        item: &LibraryItem,
        show_dir: bool,
        now: std::time::SystemTime,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = *cx.theme();
        let entry = &item.entry;
        let path = entry.path.clone();
        let active = self.active_path.as_ref() == Some(&path);
        let active_t = self.state.active_progress(&path);
        let kb_selected = self.state.selected_path.as_ref() == Some(&path);
        let key: SharedString = format!("lib:{}", path.display()).into();
        let hover_t = self.state.item_hover.progress(&key);
        let lit = active_t.max(hover_t);

        let time_label = entry
            .modified
            .map(|t| format_relative_time(t, now))
            .unwrap_or_default();
        let folder_label = if entry.rel_dir.is_empty() {
            self.state
                .root
                .as_ref()
                .and_then(|r| r.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            entry.rel_dir.clone()
        };

        let rename_field = match &self.state.inline_edit {
            Some(InlineEdit::Rename {
                path: edit_path,
                field,
                ..
            }) if edit_path == &path => Some(field),
            _ => None,
        };
        let is_renaming = rename_field.is_some();

        let title_row: AnyElement = if let Some(field) = rename_field {
            if !field.read(cx).focus().is_focused(window) {
                field.read(cx).focus().focus(window);
            }
            let owner_enter = cx.entity().clone();
            let owner_esc = cx.entity().clone();
            bind_submit_cancel(
                div().child(field.clone()),
                move |window, cx| owner_enter.update(cx, |this, cx| this.commit_inline_edit(window, cx)),
                move |_, cx| owner_esc.update(cx, |this, cx| this.cancel_inline_edit(cx)),
            )
            .into_any_element()
        } else {
            SplitFilename::new(entry.stem.clone(), entry.ext.clone())
                .colors(theme.text.primary, fade(theme.text.muted, 0.72).into())
                .font_size(13.)
                .ext_size(12.)
                .font_weight(FontWeight::SEMIBOLD)
                .into_any_element()
        };

        let click_entry = entry.clone();
        let ctx_path = path.clone();
        let hover_key = key.clone();

        let card = div()
            .id(key)
            .relative()
            .flex()
            .flex_col()
            .gap(px(3.))
            .p(px(metrics::LIBRARY_CARD_PAD))
            .rounded(px(6.))
            .border_b_1()
            .border_color(theme.borders.subtle)
            .cursor_pointer()
            .when(!entry.editable, |el| el.opacity(0.65))
            .bg(fade(theme.states.hover, hover_t * (1.0 - active_t)))
            .when(kb_selected && !active, |el| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(theme.accent.primary),
                )
            })
            .when(active_t > SETTLED_EPSILON, |el| {
                el.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(6.))
                        .bottom(px(6.))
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
                    this.state.selected_path = Some(ctx_path.clone());
                    this.open_context_menu(
                        event.position,
                        ContextTarget::File(ctx_path.clone()),
                        cx,
                    );
                }),
            )
            .when(!is_renaming, |el| {
                el.on_click(cx.listener(move |this, _, window, cx| {
                    this.state.selected_path = Some(click_entry.path.clone());
                    this.state.focus.focus(window);
                    this.open_entry(&click_entry, cx);
                }))
            })
            .when(show_dir || !time_label.is_empty(), |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_size(px(11.))
                        .text_color(mix(theme.text.muted, theme.text.secondary, lit * 0.45))
                        .child(div().flex_1().min_w(px(0.)).truncate().child(folder_label))
                        .child(div().flex_shrink_0().child(time_label)),
                )
            })
            .child(title_row)
            .when(!item.summary.is_empty(), |el| {
                el.child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(mix(theme.text.secondary, theme.text.primary, lit * 0.35))
                        .line_clamp(2)
                        .child(item.summary.clone()),
                )
            });

        let tip_id = ElementId::from(SharedString::from(format!("lib-tip:{}", path.display())));
        let mut wrap = div()
            .id(tip_id.clone())
            .relative()
            .rounded(px(6.))
            .bg(fade(theme.states.selected, active_t));
        if !is_renaming {
            let path_tip: SharedString = path.display().to_string().into();
            wrap = attach_anchored_tooltip(wrap, tip_id, path_tip, cx);
        }
        wrap.child(card).into_any_element()
    }

    fn render_oversize_notice(&self, limit: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = *cx.theme();
        div()
            .m(px(8.))
            .p(px(14.))
            .rounded(px(8.))
            .bg(theme.surfaces.window_bg)
            .border_1()
            .border_color(theme.borders.subtle)
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .text_size(px(12.5))
                    .line_height(px(19.))
                    .text_color(theme.text.secondary)
                    .child(format!(
                        "当前文件夹内文件超过 {limit} 个，请切换至文件树视图以获得更佳的使用体验。"
                    )),
            )
            .child(
                div()
                    .id("switch-to-tree-btn")
                    .px(px(12.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(theme.accent.primary)
                    .text_color(theme.text.on_accent)
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_view_mode(SidebarViewMode::Tree, cx);
                    }))
                    .child("切换到文件树视图"),
            )
            .into_any_element()
    }
}
