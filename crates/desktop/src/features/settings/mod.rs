//! Winc 风格独立设置实体 `SettingsView` 与强类型事件 `SettingsEvent`。

mod appearance_panel;
pub mod catalog;
mod editor_panel;
mod file_panel;
mod glob_modal;
mod image_panel;
mod markdown_panel;
mod shortcuts_panel;
pub mod state;

use std::time::Instant;

use gpui::{
    AnyElement, AppContext, Context, CursorStyle, Entity, EventEmitter, FocusHandle, FontWeight,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Render,
    StatefulInteractiveElement, Styled, Subscription, Window, WindowControlArea, canvas, div,
    prelude::FluentBuilder as _, px, transparent_black,
};
use pumice_storage::{
    Appearance, AppearanceSettings, DEFAULT_CODE_LANG_LAST_USED, DefaultExtensionPreset,
    EditorSettings, FileSettings, ImageMode, ImageSettings, MAX_CONTENT_WIDTH_PERCENT,
    MAX_CUSTOM_FONT_SIZE, MAX_WORDS_PER_MINUTE, MAX_ZOOM_FACTOR, MIN_CONTENT_WIDTH_PERCENT,
    MIN_CUSTOM_FONT_SIZE, MIN_WORDS_PER_MINUTE, MIN_ZOOM_FACTOR, MarkdownSettings,
    ResolvedShortcuts, Settings, ShortcutSettings, SidebarSettings, normalize_default_extension,
};

use catalog::{SettingGroupSlice, SettingId, count_group_items, groups_for_section, search_settings};
use state::{SettingsSection, SettingsUiState};
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Field, IconButton, IconButtonSize, SettingCard, SettingPage,
    file_dialog, icons,
    theme::{ActiveTheme, fade, mix},
    toggle_window_maximize,
};

#[derive(Clone, Debug)]
pub enum SettingsEvent {
    Close,
    AppearanceChanged(Appearance),
    DisplayChanged(AppearanceSettings),
    EditorChanged(EditorSettings),
    DisableTypewriterAndFocusMode,
    SidebarChanged(SidebarSettings),
    ImagesChanged(ImageSettings),
    MarkdownChanged(MarkdownSettings),
    FileChanged(FileSettings),
    ShortcutsChanged(ShortcutSettings),
    OpenDraftsFolder,
    RequestClearHistory,
    RequestResetAllShortcuts,
    Notice(String),
}

pub struct SettingsView {
    pub(super) ui: SettingsUiState,
    pub(super) appearance: Appearance,
    pub(super) display: AppearanceSettings,
    pub(super) editor: EditorSettings,
    pub(super) sidebar: SidebarSettings,
    pub(super) images: ImageSettings,
    pub(super) markdown: MarkdownSettings,
    pub(super) file: FileSettings,
    pub(super) shortcuts: ShortcutSettings,
    pub(super) resolved_shortcuts: ResolvedShortcuts,
    pub(super) has_history: bool,
    pub(super) search_field: Entity<Field>,
    pub(super) shortcut_search_field: Entity<Field>,
    pub(super) record_focus: FocusHandle,
    pub(super) path_field: Entity<Field>,
    pub(super) ext_field: Entity<Field>,
    pub(super) font_size_field: Entity<Field>,
    pub(super) zoom_field: Entity<Field>,
    pub(super) content_width_field: Entity<Field>,
    pub(super) wpm_field: Entity<Field>,
    pub(super) default_code_lang_field: Entity<Field>,
    _subscriptions: Vec<Subscription>,
}

fn has_any_history(settings: &Settings) -> bool {
    !settings.recent.is_empty()
        || !settings.sidebar.recent_folders.is_empty()
        || !settings.sidebar.pinned_folders.is_empty()
}

fn code_lang_field_display(stored: &str) -> (&str, &'static str) {
    if stored == DEFAULT_CODE_LANG_LAST_USED {
        ("", "上次使用的")
    } else {
        (stored, "留空或输入语言名")
    }
}

fn section_icon(section: SettingsSection) -> &'static str {
    match section {
        SettingsSection::Appearance => icons::APPEARANCE,
        SettingsSection::File => icons::FILE,
        SettingsSection::Editor => icons::RENAME,
        SettingsSection::Image => icons::IMAGE,
        SettingsSection::Markdown => icons::MARKDOWN,
        SettingsSection::Shortcuts => icons::KEYBOARD,
    }
}

impl SettingsView {
    pub fn new(settings: &Settings, cx: &mut Context<Self>) -> Self {
        let search_field = cx.new(|cx| Field::new("", cx).placeholder("搜索设置").plain().compact());
        let shortcut_search_field = cx.new(|cx| {
            Field::new("", cx)
                .placeholder("搜索命令")
                .plain()
                .compact()
        });
        let record_focus = cx.focus_handle();
        let path_field = cx.new(|cx| {
            Field::new_mono(&settings.images.directory, cx)
                .placeholder("例如：./${filename}.assets")
                .compact()
        });
        let ext_field = cx.new(|cx| {
            Field::new_mono(settings.file.effective_extension(), cx)
                .placeholder("例如：md、markdown、rmd")
                .compact()
        });
        let font_size_field = cx.new(|cx| {
            Field::new_mono(
                &settings.display.effective_custom_font_size().to_string(),
                cx,
            )
            .suffix("px")
            .integer_max(100)
            .centered()
            .borderless_idle()
            .compact()
        });
        let zoom_field = cx.new(|cx| {
            Field::new_mono(&settings.display.zoom_percent().to_string(), cx)
                .integer_max(999)
                .centered()
                .plain()
                .compact()
                .with_height(px(24.))
        });
        let content_width_field = cx.new(|cx| {
            Field::new_mono(
                &settings.display.effective_content_width_percent().to_string(),
                cx,
            )
            .suffix("%")
            .integer_max(100)
            .centered()
            .borderless_idle()
            .compact()
        });
        let wpm_field = cx.new(|cx| {
            Field::new_mono(
                &settings.display.effective_words_per_minute().to_string(),
                cx,
            )
            .placeholder("1–999")
            .compact()
        });
        let (code_lang_init, code_lang_placeholder) =
            code_lang_field_display(&settings.markdown.default_code_lang);
        let default_code_lang_field = cx.new(|cx| {
            Field::new_mono(code_lang_init, cx)
                .placeholder(code_lang_placeholder)
                .compact()
        });
        let initial_code_lang_version = default_code_lang_field.read(cx).content_version();
        let search_sub = cx.observe(&search_field, |this, field, cx| {
            let version = field.read(cx).content_version();
            if version != this.ui.last_search_version {
                this.ui.last_search_version = version;
                this.ui.dropdown_open = None;
                this.ui.shortcut_record = None;
                this.ui.shortcut_edit_reveal.clear();
                this.ui.shortcut_context_menu = None;
                this.ui.shortcut_key_search_recording = false;
                this.ui.shortcut_key_search_preview = None;
                this.ui.scroll.reset();
            }
            cx.notify();
        });
        let shortcut_search_sub = cx.observe(&shortcut_search_field, |this, field, cx| {
            let version = field.read(cx).content_version();
            if version != this.ui.last_shortcut_search_version {
                this.ui.last_shortcut_search_version = version;
                this.ui.shortcut_record = None;
                this.ui.shortcut_edit_reveal.clear();
                this.ui.shortcut_context_menu = None;
                this.ui.shortcut_key_search_filter = None;
                this.ui.scroll.reset();
            }
            cx.notify();
        });
        let code_lang_sub = cx.observe(&default_code_lang_field, |this, field, cx| {
            let version = field.read(cx).content_version();
            if version != this.ui.last_code_lang_version {
                this.ui.last_code_lang_version = version;
                this.ui.code_lang_dirty = true;
                this.ui.dropdown_open = Some(state::SettingsDropdown::MdDefaultCodeLang);
            }
            cx.notify();
        });
        let mut ui = SettingsUiState::default();
        ui.custom_ext_editing = settings.file.extension_preset() == DefaultExtensionPreset::Custom;
        ui.last_code_lang_version = initial_code_lang_version;
        let resolved_shortcuts = ResolvedShortcuts::from_settings(&settings.shortcuts);
        Self {
            ui,
            appearance: settings.appearance,
            display: settings.display,
            editor: settings.editor,
            sidebar: settings.sidebar.clone(),
            images: settings.images.clone(),
            markdown: settings.markdown.clone(),
            file: settings.file.clone(),
            shortcuts: settings.shortcuts.clone(),
            resolved_shortcuts,
            has_history: has_any_history(settings),
            search_field,
            shortcut_search_field,
            record_focus,
            path_field,
            ext_field,
            font_size_field,
            zoom_field,
            content_width_field,
            wpm_field,
            default_code_lang_field,
            _subscriptions: vec![search_sub, shortcut_search_sub, code_lang_sub],
        }
    }

    /// 供外部或跨窗口广播全量同步最新配置与历史状态。
    pub fn sync_all(&mut self, settings: &Settings, cx: &mut Context<Self>) {
        self.appearance = settings.appearance;
        self.display = settings.display;
        self.editor = settings.editor;
        self.sidebar = settings.sidebar.clone();
        self.images = settings.images.clone();
        self.markdown = settings.markdown.clone();
        self.file = settings.file.clone();
        self.shortcuts = settings.shortcuts.clone();
        self.resolved_shortcuts = ResolvedShortcuts::from_settings(&settings.shortcuts);
        self.has_history = has_any_history(settings);
        self.ui.custom_ext_editing =
            self.file.extension_preset() == DefaultExtensionPreset::Custom;
        self.ui.shortcut_record = None;
        self.ui.shortcut_edit_reveal.clear();
        self.ui.shortcut_context_menu = None;
        self.ui.hovered_shortcut = None;
        self.ui.reset_switches();
        let directory = self.images.directory.clone();
        self.path_field.update(cx, |field, cx| field.set(&directory, cx));
        let ext = self.file.effective_extension().to_owned();
        self.ext_field.update(cx, |field, cx| field.set(&ext, cx));
        let font_px = self.display.effective_custom_font_size().to_string();
        self.font_size_field
            .update(cx, |field, cx| field.set(&font_px, cx));
        let zoom_pct = self.display.zoom_percent().to_string();
        self.zoom_field
            .update(cx, |field, cx| field.set(&zoom_pct, cx));
        let width_pct = self.display.effective_content_width_percent().to_string();
        self.content_width_field
            .update(cx, |field, cx| field.set(&width_pct, cx));
        let wpm = self.display.effective_words_per_minute().to_string();
        self.wpm_field.update(cx, |field, cx| field.set(&wpm, cx));
        self.sync_default_code_lang_field(cx);
        cx.notify();
    }

    pub(super) fn sync_default_code_lang_field(&mut self, cx: &mut Context<Self>) {
        let (text, placeholder) = code_lang_field_display(&self.markdown.default_code_lang);
        let text = text.to_owned();
        self.default_code_lang_field.update(cx, |field, cx| {
            field.set(&text, cx);
            field.set_placeholder(placeholder, cx);
        });
        self.ui.last_code_lang_version = self.default_code_lang_field.read(cx).content_version();
        self.ui.code_lang_dirty = false;
    }

    /// 提交手动输入的默认代码块语言（仅在输入框被编辑过时生效，避免覆盖 `"__LAST"` 选项）。
    pub(super) fn commit_default_code_lang(&mut self, cx: &mut Context<Self>) {
        if !self.ui.code_lang_dirty {
            return;
        }
        let raw = self.default_code_lang_field.read(cx).text().trim().to_owned();
        self.ui.code_lang_dirty = false;
        if self.markdown.default_code_lang != raw {
            self.markdown.default_code_lang = raw;
            cx.emit(SettingsEvent::MarkdownChanged(self.markdown.clone()));
        }
        self.sync_default_code_lang_field(cx);
        cx.notify();
    }

    /// 聚焦搜索框并全选现有关键词（在快捷键页且非全局搜索时聚焦快捷键页内搜索框，其余聚焦左侧全局搜索框）。
    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_shortcut_record(cx);
        self.ui.shortcut_context_menu = None;
        let global_searching = !self.search_field.read(cx).text().trim().is_empty();
        if self.ui.active_section == SettingsSection::Shortcuts && !global_searching {
            self.ui.shortcut_key_search_recording = false;
            self.ui.shortcut_key_search_preview = None;
            self.ui.shortcut_key_search_filter = None;
            self.shortcut_search_field
                .update(cx, |field, cx| field.select_all(cx));
            self.shortcut_search_field.read(cx).focus().focus(window);
        } else {
            self.search_field.update(cx, |field, cx| field.select_all(cx));
            self.search_field.read(cx).focus().focus(window);
        }
        cx.notify();
    }

    /// 清空搜索关键词并复位滚动位置。
    pub fn clear_search(&mut self, cx: &mut Context<Self>) {
        if self.search_field.read(cx).text().is_empty() {
            return;
        }
        self.search_field.update(cx, |field, cx| field.set("", cx));
        self.ui.last_search_version = self.search_field.read(cx).content_version();
        self.ui.dropdown_open = None;
        self.ui.scroll.reset();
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

    /// 提交自定义图片目录；当 `notify_empty` 为真且自定义路径为空时发出提示并返回 `false`。
    pub(super) fn commit_custom_image_dir(
        &mut self,
        notify_empty: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let directory = self.path_field.read(cx).text().trim().to_owned();
        if self.images.mode == ImageMode::Custom && directory.is_empty() {
            if notify_empty {
                cx.emit(SettingsEvent::Notice("请输入自定义图片目录".into()));
            }
            return false;
        }
        if self.images.directory != directory {
            self.images.directory = directory;
            cx.emit(SettingsEvent::ImagesChanged(self.images.clone()));
        }
        true
    }

    /// 规范化并提交「自定义字体大小」（裁剪至 9–24 px）。
    pub(super) fn commit_custom_font_size(&mut self, cx: &mut Context<Self>) {
        let raw = self.font_size_field.read(cx).text();
        let parsed = raw
            .trim()
            .parse::<u16>()
            .map(|n| n.clamp(MIN_CUSTOM_FONT_SIZE, MAX_CUSTOM_FONT_SIZE))
            .unwrap_or_else(|_| self.display.effective_custom_font_size());
        let normalized = parsed.to_string();
        if raw != normalized {
            self.font_size_field
                .update(cx, |field, cx| field.set(&normalized, cx));
        }
        if self.display.custom_font_size != parsed {
            self.display.custom_font_size = parsed;
            cx.emit(SettingsEvent::DisplayChanged(self.display));
        }
        cx.notify();
    }

    /// 规范化并提交「自定义缩放百分比」（裁剪至 50%–200%）。
    pub(super) fn commit_zoom_percent(&mut self, cx: &mut Context<Self>) {
        let raw = self.zoom_field.read(cx).text();
        let parsed = normalize_zoom_percent(&raw, self.display.zoom_percent());
        let normalized = parsed.to_string();
        if raw != normalized {
            self.zoom_field
                .update(cx, |field, cx| field.set(&normalized, cx));
        }
        let next_factor = (parsed as f32 / 100.0).clamp(MIN_ZOOM_FACTOR, MAX_ZOOM_FACTOR);
        if (self.display.effective_zoom_factor() - next_factor).abs() > 1e-4 {
            self.display.zoom_factor = next_factor;
            cx.emit(SettingsEvent::DisplayChanged(self.display));
        }
        cx.notify();
    }

    /// 按整数百分比步进（如输入框上下方向键 ±1），实时更新输入框与缩放倍率。
    pub(super) fn step_zoom_percent(&mut self, delta: i16, cx: &mut Context<Self>) {
        let raw = self.zoom_field.read(cx).text();
        let current = normalize_zoom_percent(&raw, self.display.zoom_percent());
        let next = step_zoom_percent_value(current, delta);
        let text = next.to_string();
        if raw != text {
            self.zoom_field
                .update(cx, |field, cx| field.set(&text, cx));
        }
        let next_factor = (next as f32 / 100.0).clamp(MIN_ZOOM_FACTOR, MAX_ZOOM_FACTOR);
        if (self.display.effective_zoom_factor() - next_factor).abs() > 1e-4 {
            self.display.zoom_factor = next_factor;
            cx.emit(SettingsEvent::DisplayChanged(self.display));
        }
        cx.notify();
    }

    /// 规范化并提交「自定义文本宽度百分比」（裁剪至 40–100）。
    pub(super) fn commit_content_width_percent(&mut self, cx: &mut Context<Self>) {
        let raw = self.content_width_field.read(cx).text();
        let parsed = raw
            .trim()
            .parse::<u8>()
            .map(|n| n.clamp(MIN_CONTENT_WIDTH_PERCENT, MAX_CONTENT_WIDTH_PERCENT))
            .unwrap_or_else(|_| self.display.effective_content_width_percent());
        let normalized = parsed.to_string();
        if raw != normalized {
            self.content_width_field
                .update(cx, |field, cx| field.set(&normalized, cx));
        }
        if self.display.content_width_percent != parsed {
            self.display.content_width_percent = parsed;
            cx.emit(SettingsEvent::DisplayChanged(self.display));
        }
        cx.notify();
    }

    /// 规范化并提交「阅读速度」（裁剪至 1–999 词每分钟）。
    pub(super) fn commit_reading_speed(&mut self, cx: &mut Context<Self>) {
        let raw = self.wpm_field.read(cx).text();
        let parsed = raw
            .trim()
            .parse::<u16>()
            .map(|n| n.clamp(MIN_WORDS_PER_MINUTE, MAX_WORDS_PER_MINUTE))
            .unwrap_or_else(|_| self.display.effective_words_per_minute());
        let normalized = parsed.to_string();
        if raw != normalized {
            self.wpm_field
                .update(cx, |field, cx| field.set(&normalized, cx));
        }
        if self.display.words_per_minute != parsed {
            self.display.words_per_minute = parsed;
            cx.emit(SettingsEvent::DisplayChanged(self.display));
        }
        cx.notify();
    }

    /// 切组或失焦时静默提交未落盘的文本输入（字号、缩放、阅读速度、扩展名、默认代码语言与非空图片路径）。
    pub(super) fn commit_pending_inputs_silent(&mut self, cx: &mut Context<Self>) {
        self.commit_custom_font_size(cx);
        self.commit_zoom_percent(cx);
        self.commit_content_width_percent(cx);
        self.commit_reading_speed(cx);
        self.commit_custom_extension(cx);
        self.commit_default_code_lang(cx);
        let _ = self.commit_custom_image_dir(false, cx);
    }

    /// 关闭窗口前校验并提交全部输入；自定义图片目录为空时拦截关闭并提示。
    pub fn validate_before_close(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.commit_custom_image_dir(true, cx) {
            return false;
        }
        self.commit_custom_font_size(cx);
        self.commit_zoom_percent(cx);
        self.commit_content_width_percent(cx);
        self.commit_reading_speed(cx);
        self.commit_custom_extension(cx);
        self.commit_default_code_lang(cx);
        self.ui.dropdown_open = None;
        self.ui.glob_modal = None;
        self.ui.shortcut_record = None;
        self.ui.shortcut_edit_reveal.clear();
        self.ui.shortcut_key_search_recording = false;
        self.ui.shortcut_key_search_preview = None;
        self.ui.shortcut_context_menu = None;
        true
    }

    /// 尝试提交配置并发出关闭事件。
    pub fn try_close(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.validate_before_close(cx) {
            return false;
        }
        cx.emit(SettingsEvent::Close);
        true
    }

    /// Esc 逐层关闭：行内快捷键录制 → 退出按键反查 → 快捷键右键菜单 → Glob 弹窗 → 下拉菜单 → 清空快捷键页内搜索 → 清空左侧全局搜索 → 校验并关闭设置窗口。
    pub fn dismiss_overlay_or_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.ui.shortcut_record.is_some() {
            self.cancel_shortcut_record(cx);
            return true;
        }
        if self.ui.shortcut_key_search_recording {
            self.ui.shortcut_key_search_recording = false;
            self.ui.shortcut_key_search_preview = None;
            self.ui.shortcut_key_search_filter = None;
            self.ui.scroll.reset();
            cx.notify();
            return true;
        }
        if self.ui.shortcut_context_menu.take().is_some() {
            cx.notify();
            return true;
        }
        if self.ui.glob_modal.is_some() {
            self.close_glob_modal(cx);
            return true;
        }
        if self.ui.dropdown_open.is_some() {
            self.ui.dropdown_open = None;
            cx.notify();
            return true;
        }
        if self.ui.active_section == SettingsSection::Shortcuts
            && self.search_field.read(cx).text().is_empty()
            && (!self.shortcut_search_field.read(cx).text().is_empty()
                || self.ui.shortcut_key_search_filter.is_some())
        {
            self.clear_shortcut_search(cx);
            return true;
        }
        if !self.search_field.read(cx).text().is_empty() {
            self.clear_search(cx);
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

    /// 延迟到主线程空闲周期弹出自定义图片目录选择框，避免在 GPUI 借用栈中重入模态消息循环。
    pub(super) fn choose_custom_image_folder(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ui.picking_image_folder {
            return;
        }
        self.ui.picking_image_folder = true;
        let parent = file_dialog::parent_hwnd(window);
        let candidate = std::path::PathBuf::from(&self.images.directory);
        let directory = candidate.is_dir().then_some(candidate);
        let opts = file_dialog::PickFolderOptions {
            title: Some("选择自定义图片文件夹".to_owned()),
            directory,
        };
        cx.spawn_in(window, async move |weak, cx| {
            let picked = file_dialog::pick_folder(parent, opts);
            _ = weak.update_in(cx, |this, _, cx| {
                this.ui.picking_image_folder = false;
                match picked {
                    Ok(Some(dir)) => {
                        let text = dir.to_string_lossy().into_owned();
                        this.images.directory = text.clone();
                        this.path_field.update(cx, |field, cx| field.set(&text, cx));
                        cx.emit(SettingsEvent::ImagesChanged(this.images.clone()));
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

    /// 统一单项设置渲染入口：供正常分组页与跨分组搜索结果页复用。
    fn render_setting_item(
        &self,
        id: SettingId,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match id {
            SettingId::ThemeAppearance
            | SettingId::FontSize
            | SettingId::ZoomLevel
            | SettingId::ZoomByMouse
            | SettingId::ContentWidth
            | SettingId::ShowLiveLineNumbers
            | SettingId::ShowStatusBar
            | SettingId::ReadingSpeed
            | SettingId::ShowToolbar
            | SettingId::SidebarHoverReveal => {
                appearance_panel::render_appearance_item(self, id, window, cx)
            }
            SettingId::StartupAction
            | SettingId::OutlineCollapsible
            | SettingId::DefaultExtension
            | SettingId::AutoSave
            | SettingId::AutoSaveOnSwitch
            | SettingId::RecoverDrafts
            | SettingId::RememberRecent
            | SettingId::ClearHistory
            | SettingId::DropFolder
            | SettingId::DropMarkdown
            | SettingId::DropOther
            | SettingId::ShowHiddenFiles
            | SettingId::TreeFilter
            | SettingId::LibraryFilter => file_panel::render_file_item(self, id, cx),
            SettingId::EditorIndentSize
            | SettingId::EditorPrettyIndent
            | SettingId::EditorAutoPairBrackets
            | SettingId::EditorAutoPairMarkdown
            | SettingId::EditorEmojiAutocomplete
            | SettingId::EditorExpandSimpleBlock
            | SettingId::EditorCopyMarkdown
            | SettingId::EditorLineWiseCopyCut
            | SettingId::EditorDefaultLineEnding
            | SettingId::EditorTypewriterMode
            | SettingId::EditorFocusMode
            | SettingId::EditorTypewriterMiddle
            | SettingId::EditorTurnOffTypewriterFocus => editor_panel::render_editor_item(self, id, cx),
            SettingId::ImageSaveMode
            | SettingId::ImageApplyToLocal
            | SettingId::ImageApplyToWeb
            | SettingId::ImageAllowTypora
            | SettingId::ImagePreferRelative
            | SettingId::ImageAddDotSlash
            | SettingId::ImageAutoEscapeUrl => image_panel::render_image_item(self, id, cx),
            SettingId::MdHeadingStyle
            | SettingId::MdUlStyle
            | SettingId::MdOlStyle
            | SettingId::MdAutoLink
            | SettingId::MdInlineMath
            | SettingId::MdSubscript
            | SettingId::MdSuperscript
            | SettingId::MdHighlight
            | SettingId::MdAlert
            | SettingId::MdDiagram
            | SettingId::MdMermaidTheme
            | SettingId::MdCodeLineNumbers
            | SettingId::MdCodeLineWrapping
            | SettingId::MdCodeShiftTabAutoIndent
            | SettingId::MdCodeIndentSize
            | SettingId::MdDefaultCodeLang
            | SettingId::MdDefaultCodeLangTrigger
            | SettingId::MdLatexDelimiters
            | SettingId::MdCodeBlockMath
            | SettingId::MdPhysicsPackage
            | SettingId::MdLegacyInlineMath
            | SettingId::MdMathAutoNumbering
            | SettingId::MdMathCopyFormat
            | SettingId::MdIndentFirstLine
            | SettingId::MdShowBrTags
            | SettingId::MdIgnoreLineBreak
            | SettingId::MdRemapCjkPunctuation => markdown_panel::render_markdown_item(self, id, cx),
        }
    }

    fn render_group_cards(
        &self,
        groups: &[SettingGroupSlice],
        include_section_prefix: bool,
        extra_section: Option<AnyElement>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut page = SettingPage::new();
        for group in groups {
            let heading = if include_section_prefix {
                format!("{} · {}", group.section.label(), group.group)
            } else {
                group.group.to_owned()
            };
            let rows: Vec<AnyElement> = group
                .items
                .iter()
                .map(|&id| self.render_setting_item(id, window, cx))
                .collect();
            page = page.section(SettingCard::new().heading(heading).rows(rows));
        }
        if let Some(extra) = extra_section {
            page = page.section(extra);
        }
        page.into_any_element()
    }

    fn render_search_empty(&self, query: &str, cx: &mut Context<Self>) -> AnyElement {
        let theme = *cx.theme();
        let entity = cx.entity();
        div()
            .w_full()
            .pt(px(88.))
            .px(px(24.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.))
            .child(icons::icon(icons::SEARCH, 26., fade(theme.text.muted, 0.7)))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text.primary)
                    .child(format!("未找到与「{query}」匹配的设置项")),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(theme.text.muted)
                    .child("可尝试搜索中文关键词或英文别名（如 dark、glob、latex、自动保存）"),
            )
            .child(
                div().pt(px(4.)).occlude().child(
                    Button::new("settings-empty-clear", "清空搜索")
                        .variant(ButtonVariant::Secondary)
                        .size(ButtonSize::Sm)
                        .on_click(move |_, _, cx| {
                            entity.update(cx, |this, cx| this.clear_search(cx));
                        }),
                ),
            )
            .into_any_element()
    }
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.ui.advance_animations(Instant::now()) {
            window.request_animation_frame();
        }
        self.ui.scroll.advance(window);
        self.ui.glob_scroll.advance(window);
        let theme = *cx.theme();
        let section = self.ui.active_section;
        let entity = cx.entity();
        let raw_query = self.search_field.read(cx).text();
        let trimmed_query = raw_query.trim().to_owned();
        let searching = !trimmed_query.is_empty();
        let search_focused = self.search_field.read(cx).focus().is_focused(window);

        let search_groups = if searching {
            search_settings(&trimmed_query)
        } else {
            Vec::new()
        };
        let shortcut_search_matches = if searching {
            self.resolved_shortcuts.search_commands(&trimmed_query).len()
        } else {
            0
        };
        let search_match_count =
            count_group_items(&search_groups) + usize::from(shortcut_search_matches > 0);
        let is_maximized = window.is_maximized();
        // 非最大化时为窗口外缘留出 5px 原生缩放热区，避免 HTCAPTION 覆盖系统缩放边框。
        let edge_inset = if is_maximized { 0. } else { 5. };

        // 左侧搜索框（Winc 中性圆角搜索输入，无静态描边，聚焦呈现主题环；occlude 隔离底层窗口拖拽热区）
        let search_bg = mix(
            theme.surfaces.panel_bg,
            theme.text.primary,
            if theme.dark { 0.06 } else { 0.045 },
        );
        let search_border = if search_focused {
            fade(theme.accent.primary, 1.0)
        } else {
            transparent_black()
        };
        let clear_entity = entity.clone();
        let search_box = div()
            .w_full()
            .h(px(30.))
            .pl(px(if search_focused { 8.5 } else { 9. }))
            .pr(px(if search_focused { 5.5 } else { 6. }))
            .rounded(px(8.))
            .bg(search_bg)
            .when(search_focused, |el| el.border(px(1.5)))
            .when(!search_focused, |el| el.border_1())
            .border_color(search_border)
            .occlude()
            .flex()
            .items_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(icons::icon(icons::SEARCH, 13., theme.text.muted))
            .child(div().flex_1().min_w(px(0.)).child(self.search_field.clone()))
            .when(!raw_query.is_empty(), |el| {
                el.child(
                    IconButton::new("settings-search-clear", icons::CLOSE)
                        .size(IconButtonSize::Xs)
                        .icon_size(10.)
                        .tooltip("清空搜索 (Esc)")
                        .on_click(move |_, _, cx| {
                            clear_entity.update(cx, |this, cx| this.clear_search(cx));
                        }),
                )
            });

        // 左侧导航项（中性灰激活胶囊，无蓝色高亮；每项 occlude 隔离拖拽热区）
        let nav_active_bg = mix(
            theme.surfaces.panel_bg,
            theme.text.primary,
            if theme.dark { 0.10 } else { 0.08 },
        );
        let mut nav_list = div().mt(px(4.)).px(px(10.)).flex().flex_col().gap(px(2.));
        for target in SettingsSection::ALL {
            let active = !searching && section == target;
            let nav_entity = entity.clone();
            nav_list = nav_list.child(
                div()
                    .id(("settings-nav", target as usize))
                    .h(px(34.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .occlude()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .cursor(CursorStyle::PointingHand)
                    .when(active, |el| el.bg(nav_active_bg))
                    .when(!active, |el| {
                        el.hover(move |style| {
                            style.bg(theme.states.hover).text_color(theme.text.primary)
                        })
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        nav_entity.update(cx, |this, cx| {
                            this.commit_pending_inputs_silent(cx);
                            if !this.search_field.read(cx).text().is_empty() {
                                this.search_field.update(cx, |f, cx| f.set("", cx));
                                this.ui.last_search_version =
                                    this.search_field.read(cx).content_version();
                            }
                            this.ui.active_section = target;
                            this.ui.dropdown_open = None;
                            this.ui.shortcut_record = None;
                            this.ui.shortcut_edit_reveal.clear();
                            this.ui.shortcut_context_menu = None;
                            this.ui.hovered_shortcut = None;
                            this.ui.shortcut_key_search_recording = false;
                            this.ui.shortcut_key_search_preview = None;
                            this.ui.scroll.reset();
                            cx.notify();
                        });
                    })
                    .child(icons::icon(
                        section_icon(target),
                        15.,
                        if active {
                            theme.text.primary
                        } else {
                            theme.text.muted
                        },
                    ))
                    .child(
                        div()
                            .text_size(px(13.))
                            .when(active, |el| el.font_weight(FontWeight::MEDIUM))
                            .text_color(if active {
                                theme.text.primary
                            } else {
                                theme.text.secondary
                            })
                            .child(target.label()),
                    ),
            );
        }

        let sidebar = div()
            .w(px(220.))
            .flex_shrink_0()
            .h_full()
            .bg(theme.surfaces.panel_bg)
            .border_r_1()
            .border_color(fade(theme.borders.subtle, 0.85))
            .flex()
            .flex_col()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.commit_pending_inputs_silent(cx);
                    this.cancel_shortcut_record(cx);
                    this.close_shortcut_context_menu(cx);
                    if this.ui.dropdown_open.is_some() {
                        this.ui.dropdown_open = None;
                        cx.notify();
                    }
                }),
            )
            // 侧栏顶部 44px 与右侧标题栏对齐，搜索框外围顶部留白可拖拽窗口。
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(44.))
                    .flex_shrink_0()
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .absolute()
                            .top(px(edge_inset))
                            .bottom_0()
                            .left(px(edge_inset))
                            .right_0()
                            .window_control_area(WindowControlArea::Drag),
                    )
                    .child(search_box),
            )
            .child(nav_list);

        // 右侧顶部栏：面包屑（设置 > 当前分组 / 搜索结果）+ 原生窗口控制按钮
        let breadcrumb_title = if searching {
            "搜索结果"
        } else {
            section.label()
        };
        let window_controls = {
            let close_entity = entity.clone();
            let min_btn = IconButton::new("settings-win-min", icons::MINIMIZE)
                .window_control(WindowControlArea::Min)
                .height(44.)
                .tooltip("最小化")
                .on_click(|_, window, cx| {
                    cx.stop_propagation();
                    window.minimize_window();
                });
            let max_btn = IconButton::new(
                "settings-win-max",
                if is_maximized {
                    icons::RESTORE
                } else {
                    icons::MAXIMIZE
                },
            )
            .window_control(WindowControlArea::Max)
            .height(44.)
            .tooltip(if is_maximized { "向下还原" } else { "最大化" })
            .on_click(|_, window, cx| {
                cx.stop_propagation();
                toggle_window_maximize(window);
            });
            let close_btn = IconButton::new("settings-win-close", icons::CLOSE)
                .danger(true)
                .window_control(WindowControlArea::Close)
                .height(44.)
                .tooltip("关闭")
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    close_entity.update(cx, |this, cx| {
                        let _ = this.try_close(cx);
                    });
                });

            div()
                .flex()
                .items_start()
                .flex_shrink_0()
                .child(min_btn)
                .child(max_btn)
                .child(close_btn)
        };

        let shortcuts_header_search = (!searching && section == SettingsSection::Shortcuts)
            .then(|| self.render_shortcuts_header_search(window, cx));

        let header = div()
            .h(px(44.))
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_start()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.commit_pending_inputs_silent(cx);
                    this.cancel_shortcut_record(cx);
                    this.close_shortcut_context_menu(cx);
                    if this.ui.dropdown_open.is_some() {
                        this.ui.dropdown_open = None;
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .pt(px(edge_inset))
                    .pb(px(edge_inset))
                    .pl(px(24.))
                    .pr(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .window_control_area(WindowControlArea::Drag)
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(13.))
                            .text_color(theme.text.muted)
                            .child("设置"),
                    )
                    .child(icons::icon(icons::CHEVRON_RIGHT, 10., theme.text.muted))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text.primary)
                            .child(breadcrumb_title),
                    )
                    .when(searching, |el| {
                        el.child(
                            div()
                                .ml(px(2.))
                                .text_size(px(11.5))
                                .text_color(theme.text.muted)
                                .child(format!("{search_match_count} 项")),
                        )
                    }),
            )
            .when_some(shortcuts_header_search, |el, search_el| {
                el.child(
                    div()
                        .relative()
                        .h_full()
                        .pr(px(10.))
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .absolute()
                                .top(px(edge_inset))
                                .bottom_0()
                                .left_0()
                                .right_0()
                                .window_control_area(WindowControlArea::Drag),
                        )
                        .child(search_el),
                )
            })
            .child(window_controls);

        let content = if searching {
            if search_groups.is_empty() && shortcut_search_matches == 0 {
                self.render_search_empty(&trimmed_query, cx)
            } else {
                let extra = (shortcut_search_matches > 0).then(|| {
                    self.render_global_shortcut_matches_card(
                        &trimmed_query,
                        shortcut_search_matches,
                        cx,
                    )
                });
                self.render_group_cards(&search_groups, true, extra, window, cx)
            }
        } else if section == SettingsSection::Shortcuts {
            self.render_shortcuts_content(cx)
        } else {
            let groups = groups_for_section(section);
            self.render_group_cards(&groups, false, None, window, cx)
        };

        let record_focus_handle = self.record_focus.clone();
        div()
            .id("settings-container")
            .relative()
            .flex_1()
            .min_h_0()
            .size_full()
            .flex()
            .bg(theme.surfaces.window_bg)
            .text_color(theme.text.primary)
            .child(
                canvas(
                    move |_, window, cx| {
                        window.set_focus_handle(&record_focus_handle, cx);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_0(),
            )
            .child(sidebar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .w_full()
                            .flex()
                            .flex_col()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.commit_pending_inputs_silent(cx);
                                    this.cancel_shortcut_record(cx);
                                    this.close_shortcut_context_menu(cx);
                                    if this.ui.dropdown_open.is_some() {
                                        this.ui.dropdown_open = None;
                                        cx.notify();
                                    }
                                }),
                            )
                            .child(
                                div()
                                    .id("settings-scroll")
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .w_full()
                                    .overflow_y_scroll()
                                    .track_scroll(self.ui.scroll.handle())
                                    .child(content),
                            )
                            .child(self.ui.scroll.capture_wheel())
                            .child(self.ui.scroll.vertical_scrollbar("settings-scrollbar")),
                    ),
            )
            .children(self.render_glob_modal(cx))
            .children(self.render_shortcut_context_menu(window, cx))
    }
}

/// 将设置页缩放输入解析为整数百分比并钳制到 `50..=200`；空串或非法输入回退到 `fallback`。
fn normalize_zoom_percent(raw: &str, fallback: u16) -> u16 {
    let min_pct = (MIN_ZOOM_FACTOR * 100.0).round() as u16;
    let max_pct = (MAX_ZOOM_FACTOR * 100.0).round() as u16;
    raw.trim()
        .parse::<u16>()
        .map(|n| n.clamp(min_pct, max_pct))
        .unwrap_or(fallback)
        .clamp(min_pct, max_pct)
}

/// 按步长调整缩放百分比并钳制到 `50..=200`。
fn step_zoom_percent_value(current: u16, delta: i16) -> u16 {
    let min_pct = (MIN_ZOOM_FACTOR * 100.0).round() as u16;
    let max_pct = (MAX_ZOOM_FACTOR * 100.0).round() as u16;
    let next = (current as i32) + (delta as i32);
    next.clamp(min_pct as i32, max_pct as i32) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_zoom_percent_clamps_and_falls_back() {
        assert_eq!(normalize_zoom_percent("", 125), 125);
        assert_eq!(normalize_zoom_percent("abc", 125), 125);
        assert_eq!(normalize_zoom_percent("20", 100), 50);
        assert_eq!(normalize_zoom_percent("50", 100), 50);
        assert_eq!(normalize_zoom_percent(" 135 ", 100), 135);
        assert_eq!(normalize_zoom_percent("200", 100), 200);
        assert_eq!(normalize_zoom_percent("350", 100), 200);
        assert_eq!(normalize_zoom_percent("", 999), 200);
    }

    #[test]
    fn step_zoom_percent_value_steps_by_one_and_clamps() {
        assert_eq!(step_zoom_percent_value(100, 1), 101);
        assert_eq!(step_zoom_percent_value(100, -1), 99);
        assert_eq!(step_zoom_percent_value(50, -1), 50);
        assert_eq!(step_zoom_percent_value(200, 1), 200);
        assert_eq!(step_zoom_percent_value(10, -1), 50);
        assert_eq!(step_zoom_percent_value(250, 1), 200);
    }
}
