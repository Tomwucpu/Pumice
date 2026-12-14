//! 独立设置实体 `SettingsView` 与强类型事件 `SettingsEvent`。

mod file_panel;
mod glob_modal;
mod image_panel;
mod markdown_panel;
pub mod state;

use std::time::Instant;

use gpui::{
    AppContext, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Render, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};
use pumice_storage::{ImageMode, ImageSettings, MarkdownSettings, Settings, SidebarSettings};

use state::{SettingsSection, SettingsUiState};
use crate::ui::{
    Field, ListRow, SectionHeader, anim, icons,
    theme::ActiveTheme,
};

#[derive(Clone, Debug)]
pub enum SettingsEvent {
    Close,
    SidebarChanged(SidebarSettings),
    ImagesChanged(ImageSettings),
    MarkdownChanged(MarkdownSettings),
    Notice(String),
}

pub struct SettingsView {
    pub(super) ui: SettingsUiState,
    pub(super) sidebar: SidebarSettings,
    pub(super) images: ImageSettings,
    pub(super) markdown: MarkdownSettings,
    pub(super) path_field: Entity<Field>,
    generation: usize,
}

impl SettingsView {
    pub fn new(settings: &Settings, cx: &mut Context<Self>) -> Self {
        let path_field = cx.new(|cx| Field::new_mono(&settings.images.directory, cx));
        Self {
            ui: SettingsUiState::default(),
            sidebar: settings.sidebar.clone(),
            images: settings.images.clone(),
            markdown: settings.markdown,
            path_field,
            generation: 0,
        }
    }

    pub fn open(&mut self, settings: &Settings, cx: &mut Context<Self>) {
        self.sidebar = settings.sidebar.clone();
        self.images = settings.images.clone();
        self.markdown = settings.markdown;
        self.ui.dropdown_open = None;
        self.ui.glob_modal = None;
        self.ui.scroll.reset();
        self.ui.glob_scroll.reset();
        let directory = self.images.directory.clone();
        self.path_field.update(cx, |field, cx| field.set(&directory, cx));
        self.generation += 1;
        cx.notify();
    }

    pub fn sync_sidebar(&mut self, sidebar: &SidebarSettings, cx: &mut Context<Self>) {
        self.sidebar = sidebar.clone();
        cx.notify();
    }

    /// 尝试提交图片路径并关闭设置页；路径不合法时发送提示并返回 `false`。
    pub fn try_close(&mut self, cx: &mut Context<Self>) -> bool {
        let directory = self.path_field.read(cx).text().trim().to_owned();
        if self.images.mode == ImageMode::Custom && directory.is_empty() {
            cx.emit(SettingsEvent::Notice("请输入自定义图片目录".into()));
            return false;
        }
        self.images.directory = directory;
        self.ui.dropdown_open = None;
        self.ui.glob_modal = None;
        cx.emit(SettingsEvent::ImagesChanged(self.images.clone()));
        cx.emit(SettingsEvent::Close);
        true
    }

    /// Esc 逐层关闭：Glob 弹窗 -> 下拉菜单 -> 尝试关闭设置页。
    pub fn dismiss_overlay_or_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.ui.glob_modal.is_some() {
            self.close_glob_modal(cx);
            return true;
        }
        if self.ui.dropdown_open.is_some() {
            self.ui.dropdown_open = None;
            cx.notify();
            return true;
        }
        self.try_close(cx)
    }

    /// 触发设置页或规则弹窗整页平滑翻页。
    pub fn page_scroll(&mut self, direction: f32, cx: &mut Context<Self>) {
        let scrolled = if self.ui.glob_modal.is_some() {
            self.ui.glob_scroll.page_scroll(direction)
        } else {
            self.ui.scroll.page_scroll(direction)
        };
        if scrolled {
            cx.notify();
        }
    }
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.ui.advance_switches(Instant::now()) {
            window.request_animation_frame();
        }
        self.ui.scroll.advance(window);
        self.ui.glob_scroll.advance(window);
        let theme = *cx.theme();
        let section = self.ui.active_section;
        let entity = cx.entity();

        let nav_item = |target: SettingsSection, icon: &'static str, label: &'static str| {
            let active = section == target;
            let nav_entity = entity.clone();
            ListRow::new(("settings-nav", target as usize))
                .height(32.)
                .padding(10., 0.)
                .gap(8.)
                .radius(6.)
                .active(active)
                .on_click(move |_, _, cx| {
                    nav_entity.update(cx, |this, cx| {
                        this.ui.active_section = target;
                        this.ui.dropdown_open = None;
                        this.ui.scroll.reset();
                        cx.notify();
                    });
                })
                .child(icons::icon(
                    icon,
                    14.,
                    if active {
                        theme.accent.primary
                    } else {
                        theme.text.muted
                    },
                ))
                .child(
                    div()
                        .text_size(px(13.))
                        .when(active, |el| el.font_weight(FontWeight::SEMIBOLD))
                        .text_color(if active {
                            theme.text.primary
                        } else {
                            theme.text.secondary
                        })
                        .child(label),
                )
        };

        let nav = div()
            .w(px(184.))
            .flex_shrink_0()
            .h_full()
            .p(px(14.))
            .bg(theme.surfaces.panel_bg)
            .border_r_1()
            .border_color(theme.borders.subtle)
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(SectionHeader::new("分组").px(10.).pt(0.))
            .child(nav_item(SettingsSection::File, icons::FOLDER, "文件"))
            .child(nav_item(SettingsSection::Image, icons::FILE, "图片"))
            .child(nav_item(SettingsSection::Markdown, icons::MODE, "Markdown"));

        let content = match section {
            SettingsSection::File => file_panel::render_file_panel(self, cx),
            SettingsSection::Image => image_panel::render_image_panel(self, cx),
            SettingsSection::Markdown => markdown_panel::render_markdown_panel(self, cx),
        };

        let page = div()
            .id("settings-container")
            .relative()
            .flex_1()
            .min_h_0()
            .size_full()
            .flex()
            .bg(theme.surfaces.window_bg)
            .text_color(theme.text.primary)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.ui.dropdown_open.is_some() {
                        this.ui.dropdown_open = None;
                        cx.notify();
                    }
                }),
            )
            .child(nav)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("settings-scroll")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .track_scroll(self.ui.scroll.handle())
                            .child(content),
                    )
                    .child(self.ui.scroll.capture_wheel()),
            )
            .children(self.render_glob_modal(cx));

        anim::fade_slide_in(page, ("settings-page", self.generation), 8., anim::PAGE)
    }
}
