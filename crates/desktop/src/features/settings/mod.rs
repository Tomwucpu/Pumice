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
use pumice_storage::{
    DefaultExtensionPreset, FileSettings, ImageMode, ImageSettings, MarkdownSettings, Settings,
    SidebarSettings, normalize_default_extension,
};

use state::{SettingsSection, SettingsUiState};
use crate::ui::{
    Field, ListRow, SectionHeader, anim, file_dialog, icons,
    theme::ActiveTheme,
};

#[derive(Clone, Debug)]
pub enum SettingsEvent {
    Close,
    SidebarChanged(SidebarSettings),
    ImagesChanged(ImageSettings),
    MarkdownChanged(MarkdownSettings),
    FileChanged(FileSettings),
    OpenDraftsFolder,
    RequestClearHistory,
    Notice(String),
}

pub struct SettingsView {
    pub(super) ui: SettingsUiState,
    pub(super) sidebar: SidebarSettings,
    pub(super) images: ImageSettings,
    pub(super) markdown: MarkdownSettings,
    pub(super) file: FileSettings,
    pub(super) has_history: bool,
    pub(super) path_field: Entity<Field>,
    pub(super) ext_field: Entity<Field>,
    generation: usize,
}

fn has_any_history(settings: &Settings) -> bool {
    !settings.recent.is_empty()
        || !settings.sidebar.recent_folders.is_empty()
        || !settings.sidebar.pinned_folders.is_empty()
}

impl SettingsView {
    pub fn new(settings: &Settings, cx: &mut Context<Self>) -> Self {
        let path_field = cx.new(|cx| Field::new_mono(&settings.images.directory, cx));
        let ext_field = cx.new(|cx| {
            Field::new_mono(settings.file.effective_extension(), cx)
                .placeholder("例如：md、markdown、rmd")
                .compact()
        });
        let mut ui = SettingsUiState::default();
        ui.custom_ext_editing = settings.file.extension_preset() == DefaultExtensionPreset::Custom;
        Self {
            ui,
            sidebar: settings.sidebar.clone(),
            images: settings.images.clone(),
            markdown: settings.markdown,
            file: settings.file.clone(),
            has_history: has_any_history(settings),
            path_field,
            ext_field,
            generation: 0,
        }
    }

    pub fn open(&mut self, settings: &Settings, cx: &mut Context<Self>) {
        self.sidebar = settings.sidebar.clone();
        self.images = settings.images.clone();
        self.markdown = settings.markdown;
        self.file = settings.file.clone();
        self.has_history = has_any_history(settings);
        self.ui.dropdown_open = None;
        self.ui.glob_modal = None;
        self.ui.custom_ext_editing =
            self.file.extension_preset() == DefaultExtensionPreset::Custom;
        self.ui.scroll.reset();
        self.ui.glob_scroll.reset();
        let directory = self.images.directory.clone();
        self.path_field.update(cx, |field, cx| field.set(&directory, cx));
        let ext = self.file.effective_extension().to_owned();
        self.ext_field.update(cx, |field, cx| field.set(&ext, cx));
        self.generation += 1;
        cx.notify();
    }

    /// 供外部或跨窗口广播全量同步最新配置与历史状态。
    pub fn sync_all(&mut self, settings: &Settings, cx: &mut Context<Self>) {
        self.sidebar = settings.sidebar.clone();
        self.images = settings.images.clone();
        self.markdown = settings.markdown;
        self.file = settings.file.clone();
        self.has_history = has_any_history(settings);
        self.ui.custom_ext_editing =
            self.file.extension_preset() == DefaultExtensionPreset::Custom;
        self.ui.reset_switches();
        let directory = self.images.directory.clone();
        self.path_field.update(cx, |field, cx| field.set(&directory, cx));
        let ext = self.file.effective_extension().to_owned();
        self.ext_field.update(cx, |field, cx| field.set(&ext, cx));
        cx.notify();
    }

    /// 规范化并提交「自定义」默认扩展名；仅在值变化时发出 `FileChanged`。
    pub(super) fn commit_custom_extension(&mut self, cx: &mut Context<Self>) {
        if !self.ui.custom_ext_editing {
            return;
        }
        let raw = self.ext_field.read(cx).text();
        let normalized = normalize_default_extension(&raw);
        if raw != normalized {
            let text = normalized.clone();
            self.ext_field.update(cx, |field, cx| field.set(&text, cx));
        }
        if self.file.default_extension != normalized {
            self.file.default_extension = normalized;
            cx.emit(SettingsEvent::FileChanged(self.file.clone()));
        }
        cx.notify();
    }

    /// 尝试提交图片路径与自定义扩展名并关闭设置页；路径不合法时发送提示并返回 `false`。
    pub fn try_close(&mut self, cx: &mut Context<Self>) -> bool {
        let directory = self.path_field.read(cx).text().trim().to_owned();
        if self.images.mode == ImageMode::Custom && directory.is_empty() {
            cx.emit(SettingsEvent::Notice("请输入自定义图片目录".into()));
            return false;
        }
        self.commit_custom_extension(cx);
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

    /// 延迟到主线程空闲周期弹出启动目录选择框，避免在 GPUI 借用栈中重入模态消息循环。
    pub(super) fn choose_startup_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui.picking_startup_folder {
            return;
        }
        self.ui.picking_startup_folder = true;
        let parent = file_dialog::parent_hwnd(window);
        let directory = self.file.startup_folder.clone().filter(|dir| dir.exists());
        let opts = file_dialog::PickFolderOptions {
            title: Some("选择启动文件夹".to_owned()),
            directory,
        };
        cx.spawn_in(window, async move |weak, cx| {
            let picked = file_dialog::pick_folder(parent, opts);
            _ = weak.update_in(cx, |this, _, cx| {
                this.ui.picking_startup_folder = false;
                match picked {
                    Ok(Some(dir)) => {
                        this.file.startup_folder = Some(dir);
                        cx.emit(SettingsEvent::FileChanged(this.file.clone()));
                        cx.notify();
                    }
                    Ok(None) => {}
                    Err(err) => {
                        cx.emit(SettingsEvent::Notice(format!("无法打开文件夹选择框：{err:#}")));
                    }
                }
            });
        })
        .detach();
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
                        this.commit_custom_extension(cx);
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
                    this.commit_custom_extension(cx);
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
