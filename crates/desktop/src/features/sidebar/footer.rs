//! 侧栏底部悬停停靠工具栏（目录菜单、快速新建与视图切换）。

use gpui::{prelude::*, *};
use pumice_storage::SidebarViewMode;

use super::SidebarView;
use crate::ui::{
    IconButton, IconButtonSize, icons,
    theme::{ActiveTheme, metrics, mix},
};

impl SidebarView {
    pub(super) fn render_footer(&self, occlude: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = *cx.theme();
        let has_root = self.state.root.is_some();
        let root_name: SharedString = self
            .state
            .root
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "打开文件夹…".to_string())
            .into();
        let is_library = self.settings.view_mode == SidebarViewMode::Library;

        let plus_btn = has_root.then(|| {
            IconButton::new("footer-plus", icons::PLUS)
                .size(IconButtonSize::Md)
                .stop_propagation()
                .tooltip("新建文件")
                .on_click(cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    if let Some(root) = this.state.root.clone() {
                        this.start_inline_create(root, false, window, cx);
                    }
                }))
        });

        let center_key: SharedString = "footer-menu-trigger".into();
        let center_t = if self.state.footer_menu_open {
            1.0
        } else {
            self.state.item_hover.progress(&center_key)
        };
        let trigger_bounds = self.state.footer_trigger_bounds.clone();
        let center_btn = div()
            .id("footer-menu-trigger")
            .relative()
            .flex_1()
            .min_w_0()
            .h(px(metrics::SIDEBAR_FOOTER_BTN_H))
            .px(px(6.))
            .rounded(px(5.))
            .cursor(CursorStyle::PointingHand)
            .flex()
            .items_center()
            .justify_center()
            .gap(px(4.))
            .text_size(px(metrics::SIDEBAR_FONT_SECONDARY))
            .text_color(mix(theme.text.secondary, theme.text.primary, center_t))
            .hover(move |s| s.bg(theme.states.hover).text_color(theme.text.primary))
            .on_hover(cx.listener(move |this, &hovered, _, cx| {
                this.set_item_hover(center_key.clone(), hovered, cx);
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.set_footer_menu_open(!this.state.footer_menu_open, cx);
            }))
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
            .child(div().truncate().child(root_name))
            .child(icons::inherit(icons::MORE_VERTICAL, metrics::SIDEBAR_ICON_SM));

        let view_tip = if is_library {
            "切换到文件树视图"
        } else {
            "切换到文件库视图"
        };
        let view_btn = IconButton::new(
            "footer-view-toggle",
            if is_library {
                icons::FILE_TREE
            } else {
                icons::FILE_LIST
            },
        )
        .size(IconButtonSize::Md)
        .stop_propagation()
        .tooltip(view_tip)
        .on_click(cx.listener(|this, _, _, cx| {
            cx.stop_propagation();
            this.toggle_view_mode(cx);
        }));

        div()
            .id("sidebar-footer")
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .h(px(metrics::SIDEBAR_FOOTER_H))
            .px(px(6.))
            .bg(theme.surfaces.panel_bg)
            .border_t_1()
            .border_color(theme.borders.subtle)
            .shadow(vec![BoxShadow {
                color: rgba(0x00000014).into(),
                offset: point(px(0.), px(-2.)),
                blur_radius: px(8.),
                spread_radius: px(-2.),
            }])
            // 底部栏为绝对定位浮层，可见时显式遮挡并阻断指针事件，防止点击/悬停/右键穿透到底层文件列表；
            // 同时自身跟踪悬停态，避免 `.occlude()` 遮挡父级侧栏命中区导致底栏显隐来回闪烁。
            .when(occlude, |el| el.occlude())
            .on_hover(cx.listener(|this, &hovered, window, cx| {
                if hovered && this.state.overlay_open() {
                    return;
                }
                if !hovered
                    && this.state.overlay_open()
                    && this
                        .state
                        .sidebar_bounds
                        .get()
                        .contains(&window.mouse_position())
                {
                    return;
                }
                if this.state.footer_hovered != hovered {
                    this.state.footer_hovered = hovered;
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .flex()
            .items_center()
            .gap(px(4.))
            .children(plus_btn)
            .child(center_btn)
            .child(view_btn)
    }
}
