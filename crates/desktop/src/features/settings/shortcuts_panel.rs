//! Winc 风格快捷键设置面板：顶栏内嵌命令搜索与按键反查、无描边键帽、仅编辑区展开/收起动画、统一卡片分割线与底部全量重置卡片。

use std::time::Instant;

use gpui::{
    AnyElement, Context, CursorStyle, FontWeight, InteractiveElement, IntoElement, Keystroke,
    Modifiers, MouseButton, MouseDownEvent, ParentElement, Pixels, Point,
    StatefulInteractiveElement, Styled, Window, canvas, div, prelude::FluentBuilder as _, px,
    transparent_black,
};
use pumice_storage::{
    MAX_KEYS_PER_COMMAND, ShortcutCommandId, ShortcutGroup, ShortcutScope, commands_in_group,
    format_modifiers_preview, format_shortcut_display, is_modifier_only_key, normalize_keystroke,
};

use super::{
    SettingsEvent, SettingsView,
    state::{SettingsSection, ShortcutContextMenuState, ShortcutRecordState},
};
use crate::ui::{
    ActionRow, Backdrop, Button, ButtonSize, ButtonVariant, Divider, IconButton, IconButtonSize,
    MenuItem, MenuSurface, SettingCard, SettingPage, icons,
    theme::{ActiveTheme, fade, mix},
    tooltip_text,
};

/// 编辑行内所有控件（芯片、录制框、取消/保存按钮）统一高度与圆角，保证严格水平对齐。
const EDIT_CONTROL_H: f32 = 30.;
const EDIT_CONTROL_RADIUS: f32 = 7.;
/// 首次展开尚未测得自然高度时的兜底高度（px）。
const EDIT_BODY_FALLBACK_H: f32 = 74.;

impl SettingsView {
    /// 将当前编辑态同步至编辑区展开/收起补间状态机。
    fn sync_shortcut_edit_reveal(&mut self) {
        self.ui
            .shortcut_edit_reveal
            .sync_active(self.ui.shortcut_record.as_ref(), Instant::now());
    }

    /// 当前是否处于任一快捷键按键捕获态（行内编辑录制或录制按键反查）。
    pub fn is_capturing_shortcut(&self) -> bool {
        self.ui.shortcut_record.is_some() || self.ui.shortcut_key_search_recording
    }

    /// 窗口失焦时安全退出按键捕获态，避免用户 `Alt+Tab` 切回后残留拦截。
    pub fn cancel_shortcut_capture_on_blur(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        if self.ui.shortcut_record.take().is_some() {
            self.sync_shortcut_edit_reveal();
            changed = true;
        }
        if self.ui.shortcut_key_search_recording {
            self.ui.shortcut_key_search_recording = false;
            self.ui.shortcut_key_search_preview = None;
            changed = true;
        }
        if self.ui.shortcut_context_menu.take().is_some() {
            changed = true;
        }
        if self.ui.hovered_shortcut.take().is_some() {
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    /// 实时更新修饰键预览文案（仅按住 `Ctrl`/`Alt`/`Shift` 尚未按主键时反馈给用户）。
    pub fn handle_modifiers_changed(&mut self, modifiers: &Modifiers, cx: &mut Context<Self>) {
        let preview = if modifiers.platform || modifiers.function {
            None
        } else {
            format_modifiers_preview(modifiers.control, modifiers.alt, modifiers.shift)
        };
        if let Some(rec) = &mut self.ui.shortcut_record {
            if rec.draft_keys.len() < MAX_KEYS_PER_COMMAND && rec.modifiers_preview != preview {
                rec.modifiers_preview = preview;
                self.sync_shortcut_edit_reveal();
                cx.notify();
            }
            return;
        }
        if self.ui.shortcut_key_search_recording && self.ui.shortcut_key_search_preview != preview {
            self.ui.shortcut_key_search_preview = preview;
            cx.notify();
        }
    }

    /// 处理由 `SettingsWindow` 全局按键拦截器转发来的原始 `Keystroke`。
    /// 返回 `true` 表示事件已被录制/反查消费。
    pub fn handle_recorded_keystroke(
        &mut self,
        keystroke: &Keystroke,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.ui.shortcut_record.is_some() {
            // 单独按下或释放修饰键的合成事件直接吃掉，等待主键。
            if is_modifier_only_key(&keystroke.key) {
                return true;
            }
            let plain_esc = keystroke.key.eq_ignore_ascii_case("escape")
                && !keystroke.modifiers.control
                && !keystroke.modifiers.alt
                && !keystroke.modifiers.shift
                && !keystroke.modifiers.platform;
            if plain_esc {
                self.cancel_shortcut_record(cx);
                return true;
            }

            let Some(rec) = self.ui.shortcut_record.as_mut() else {
                return true;
            };
            rec.modifiers_preview = None;

            match normalize_keystroke(
                keystroke.modifiers.control,
                keystroke.modifiers.alt,
                keystroke.modifiers.shift,
                keystroke.modifiers.platform,
                keystroke.modifiers.function,
                &keystroke.key,
            ) {
                Err(err) => {
                    rec.candidate = None;
                    rec.conflict_owner = None;
                    rec.error = Some(err.message().to_owned());
                }
                Ok(canonical) => {
                    match self.resolved_shortcuts.preview_candidate_for_draft(
                        rec.command,
                        &rec.draft_keys,
                        &canonical,
                    ) {
                        Err(err) => {
                            rec.candidate = None;
                            rec.conflict_owner = None;
                            rec.error = Some(err.message().to_owned());
                        }
                        Ok(owner) => {
                            rec.candidate = Some(canonical);
                            rec.conflict_owner = owner;
                            rec.error = None;
                        }
                    }
                }
            }
            self.sync_shortcut_edit_reveal();
            cx.notify();
            return true;
        }

        if self.ui.shortcut_key_search_recording {
            if is_modifier_only_key(&keystroke.key) {
                return true;
            }
            let plain_esc = keystroke.key.eq_ignore_ascii_case("escape")
                && !keystroke.modifiers.control
                && !keystroke.modifiers.alt
                && !keystroke.modifiers.shift
                && !keystroke.modifiers.platform;
            if plain_esc {
                self.ui.shortcut_key_search_recording = false;
                self.ui.shortcut_key_search_preview = None;
                self.ui.shortcut_key_search_filter = None;
                self.ui.scroll.reset();
                cx.notify();
                return true;
            }

            self.ui.shortcut_key_search_preview = None;
            match normalize_keystroke(
                keystroke.modifiers.control,
                keystroke.modifiers.alt,
                keystroke.modifiers.shift,
                keystroke.modifiers.platform,
                keystroke.modifiers.function,
                &keystroke.key,
            ) {
                Ok(canonical) => {
                    if !self.shortcut_search_field.read(cx).text().is_empty() {
                        self.shortcut_search_field
                            .update(cx, |f, cx| f.set("", cx));
                        self.ui.last_shortcut_search_version =
                            self.shortcut_search_field.read(cx).content_version();
                    }
                    self.ui.shortcut_key_search_filter = Some(canonical);
                    self.ui.scroll.reset();
                }
                Err(err) => {
                    cx.emit(SettingsEvent::Notice(err.message().to_owned()));
                }
            }
            cx.notify();
            return true;
        }

        false
    }

    pub(super) fn start_shortcut_edit(
        &mut self,
        command: ShortcutCommandId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ui.shortcut_context_menu = None;
        self.ui.dropdown_open = None;
        self.ui.shortcut_key_search_recording = false;
        self.ui.shortcut_key_search_preview = None;
        let draft_keys = self.resolved_shortcuts.keys_for(command).to_vec();
        self.ui.shortcut_record = Some(ShortcutRecordState {
            command,
            draft_keys,
            candidate: None,
            conflict_owner: None,
            error: None,
            modifiers_preview: None,
        });
        self.sync_shortcut_edit_reveal();
        // 将焦点移出所有单行输入框，防止录制按键同时向搜索框输入字符。
        self.record_focus.focus(window);
        cx.notify();
    }

    pub(super) fn remove_draft_shortcut_key(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(rec) = self.ui.shortcut_record.as_mut() else {
            return;
        };
        if index < rec.draft_keys.len() {
            rec.draft_keys.remove(index);
            rec.error = None;
            self.sync_shortcut_edit_reveal();
            cx.notify();
        }
    }

    pub(super) fn clear_record_candidate(&mut self, cx: &mut Context<Self>) {
        let Some(rec) = self.ui.shortcut_record.as_mut() else {
            return;
        };
        if rec.candidate.take().is_some()
            || rec.conflict_owner.take().is_some()
            || rec.error.take().is_some()
        {
            self.sync_shortcut_edit_reveal();
            cx.notify();
        }
    }

    pub(super) fn cancel_shortcut_record(&mut self, cx: &mut Context<Self>) {
        if self.ui.shortcut_record.take().is_some() {
            self.sync_shortcut_edit_reveal();
            cx.notify();
        }
    }

    pub(super) fn save_shortcut_record(&mut self, cx: &mut Context<Self>) {
        let Some(rec) = self.ui.shortcut_record.clone() else {
            return;
        };
        let mut final_keys = rec.draft_keys;
        if let Some(candidate) = rec.candidate {
            final_keys.push(candidate);
        }
        match self.resolved_shortcuts.replace_keys(rec.command, &final_keys) {
            Ok(migrated) => {
                self.ui.shortcut_record = None;
                self.sync_shortcut_edit_reveal();
                self.emit_shortcuts_updated(cx);
                if !migrated.is_empty() {
                    let details = migrated
                        .iter()
                        .map(|(k, owner)| {
                            format!(
                                "{}（原「{}」）",
                                format_shortcut_display(k),
                                owner.meta().title
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("、");
                    cx.emit(SettingsEvent::Notice(format!(
                        "已将 {details} 改给「{}」",
                        rec.command.meta().title
                    )));
                }
                cx.notify();
            }
            Err(err) => {
                if let Some(active) = &mut self.ui.shortcut_record {
                    active.error = Some(err.message().to_owned());
                    self.sync_shortcut_edit_reveal();
                }
                cx.notify();
            }
        }
    }

    pub(super) fn remove_shortcut_slot(
        &mut self,
        command: ShortcutCommandId,
        slot: usize,
        cx: &mut Context<Self>,
    ) {
        self.ui.shortcut_context_menu = None;
        if self
            .ui
            .shortcut_record
            .as_ref()
            .is_some_and(|r| r.command == command)
        {
            self.ui.shortcut_record = None;
            self.sync_shortcut_edit_reveal();
        }
        if self.resolved_shortcuts.remove_key(command, slot) {
            self.emit_shortcuts_updated(cx);
            cx.notify();
        }
    }

    pub(super) fn reset_single_shortcut(
        &mut self,
        command: ShortcutCommandId,
        cx: &mut Context<Self>,
    ) {
        self.ui.shortcut_context_menu = None;
        if self
            .ui
            .shortcut_record
            .as_ref()
            .is_some_and(|r| r.command == command)
        {
            self.ui.shortcut_record = None;
            self.sync_shortcut_edit_reveal();
        }
        let migrated = self.resolved_shortcuts.reset_command(command);
        self.emit_shortcuts_updated(cx);
        if migrated.is_empty() {
            cx.emit(SettingsEvent::Notice(format!(
                "已恢复「{}」的默认快捷键",
                command.meta().title
            )));
        } else {
            let names = format_command_names(&migrated);
            cx.emit(SettingsEvent::Notice(format!(
                "已恢复「{}」默认快捷键，并移除了{names}的冲突绑定",
                command.meta().title
            )));
        }
        cx.notify();
    }

    pub(super) fn toggle_key_search_recording(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ui.shortcut_record.take().is_some() {
            self.sync_shortcut_edit_reveal();
        }
        self.ui.shortcut_context_menu = None;
        if self.ui.shortcut_key_search_recording {
            self.ui.shortcut_key_search_recording = false;
            self.ui.shortcut_key_search_preview = None;
        } else {
            self.ui.shortcut_key_search_recording = true;
            self.ui.shortcut_key_search_preview = None;
            self.record_focus.focus(window);
        }
        cx.notify();
    }

    pub(super) fn clear_shortcut_search(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        if !self.shortcut_search_field.read(cx).text().is_empty() {
            self.shortcut_search_field
                .update(cx, |f, cx| f.set("", cx));
            self.ui.last_shortcut_search_version =
                self.shortcut_search_field.read(cx).content_version();
            changed = true;
        }
        if self.ui.shortcut_key_search_filter.take().is_some() {
            changed = true;
        }
        if self.ui.shortcut_key_search_recording {
            self.ui.shortcut_key_search_recording = false;
            self.ui.shortcut_key_search_preview = None;
            changed = true;
        }
        if changed {
            self.ui.scroll.reset();
            cx.notify();
        }
    }

    pub(super) fn jump_to_shortcuts_with_query(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.search_field.update(cx, |f, cx| f.set("", cx));
        self.ui.last_search_version = self.search_field.read(cx).content_version();
        self.ui.active_section = SettingsSection::Shortcuts;
        self.ui.dropdown_open = None;
        self.ui.shortcut_record = None;
        self.ui.shortcut_edit_reveal.clear();
        self.ui.shortcut_context_menu = None;
        self.ui.hovered_shortcut = None;
        self.ui.shortcut_key_search_recording = false;
        self.ui.shortcut_key_search_filter = None;
        self.ui.shortcut_key_search_preview = None;
        self.shortcut_search_field
            .update(cx, |f, cx| f.set(&query, cx));
        self.ui.last_shortcut_search_version =
            self.shortcut_search_field.read(cx).content_version();
        self.ui.scroll.reset();
        self.shortcut_search_field.read(cx).focus().focus(window);
        cx.notify();
    }

    pub(super) fn open_shortcut_context_menu(
        &mut self,
        position: Point<Pixels>,
        command: ShortcutCommandId,
        slot: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.ui.dropdown_open = None;
        self.ui.shortcut_context_menu = Some(ShortcutContextMenuState {
            position,
            command,
            slot,
        });
        cx.notify();
    }

    pub(super) fn close_shortcut_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.ui.shortcut_context_menu.take().is_some() {
            cx.notify();
        }
    }

    fn emit_shortcuts_updated(&mut self, cx: &mut Context<Self>) {
        self.shortcuts = self.resolved_shortcuts.to_settings();
        cx.emit(SettingsEvent::ShortcutsChanged(self.shortcuts.clone()));
    }

    /// 渲染全局「搜索设置」命中快捷键时的摘要聚合卡片（仿照 Winc `settings-key-matches`）。
    pub(super) fn render_global_shortcut_matches_card(
        &self,
        query: &str,
        match_count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity();
        let query_owned = query.to_owned();
        SettingCard::new()
            .heading("快捷键 · 命令的快捷键")
            .rows([ActionRow::new(
                "settings-global-shortcut-matches",
                "命令的快捷键",
                "名称或按键与搜索内容相符的命令",
                format!("查看 {match_count} 个"),
                move |_, window, cx| {
                    let q = query_owned.clone();
                    entity.update(cx, |this, cx| {
                        this.jump_to_shortcuts_with_query(q, window, cx);
                    });
                },
            )
            .into_any_element()])
            .into_any_element()
    }

    /// 渲染嵌入顶部标题栏右侧（窗口控制按钮左侧）的 Winc 风格命令搜索框（含右侧键盘反查图标）。
    pub(super) fn render_shortcuts_header_search(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = *cx.theme();
        let entity = cx.entity();
        let raw_query = self.shortcut_search_field.read(cx).text();
        let text_focused = self.shortcut_search_field.read(cx).focus().is_focused(window);
        let key_recording = self.ui.shortcut_key_search_recording;
        let key_filter = self.ui.shortcut_key_search_filter.as_deref();
        let key_preview = self.ui.shortcut_key_search_preview.as_deref();
        let has_any_filter = !raw_query.is_empty() || key_filter.is_some();
        let focused_ring = key_recording || text_focused;

        let input_bg = mix(
            theme.surfaces.panel_bg,
            theme.text.primary,
            if theme.dark { 0.06 } else { 0.045 },
        );
        let input_border = if focused_ring {
            fade(theme.accent.primary, 1.0)
        } else {
            transparent_black()
        };

        let clear_entity = entity.clone();
        let toggle_rec_entity = entity.clone();

        let search_inner: AnyElement = if key_recording || key_filter.is_some() {
            let mut row = div()
                .flex_1()
                .min_w(px(0.))
                .pl(px(8.))
                .pr(px(4.))
                .overflow_hidden()
                .flex()
                .items_center()
                .gap(px(6.));
            if let Some(preview) = key_preview {
                row = row.child(render_keycap_pill(preview.to_owned(), true, true, cx));
            } else if let Some(canon) = key_filter {
                row = row.child(render_keycap_pill(
                    format_shortcut_display(canon),
                    true,
                    true,
                    cx,
                ));
            } else {
                row = row.child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.text.muted)
                        .truncate()
                        .child("按下快捷键查找…"),
                );
            }
            row.into_any_element()
        } else {
            div()
                .flex_1()
                .min_w(px(0.))
                .child(self.shortcut_search_field.clone())
                .into_any_element()
        };

        let record_icon_btn = {
            let active_bg = fade(theme.accent.primary, if theme.dark { 0.22 } else { 0.14 });
            div()
                .id("shortcuts-record-search-btn")
                .w(px(22.))
                .h(px(22.))
                .rounded(px(5.))
                .flex_shrink_0()
                .cursor(CursorStyle::PointingHand)
                .flex()
                .items_center()
                .justify_center()
                .when(key_recording, |el| {
                    el.bg(active_bg).text_color(theme.accent.primary)
                })
                .when(!key_recording, |el| {
                    el.text_color(theme.text.muted)
                        .hover(move |s| s.bg(theme.states.hover).text_color(theme.text.primary))
                })
                .tooltip(tooltip_text(if key_recording {
                    "退出按键反查 (Esc)"
                } else {
                    "录制按键查找命令"
                }))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    toggle_rec_entity.update(cx, |this, cx| {
                        this.toggle_key_search_recording(window, cx);
                    });
                })
                .child(icons::inherit(icons::KEYBOARD, 14.))
        };

        div()
            .w(px(244.))
            .min_w(px(160.))
            .flex_shrink()
            .h(px(30.))
            .pl(px(if focused_ring { 8.5 } else { 9. }))
            .pr(px(if focused_ring { 4.5 } else { 5. }))
            .rounded(px(8.))
            .bg(input_bg)
            .when(focused_ring, |el| el.border(px(1.5)))
            .when(!focused_ring, |el| el.border_1())
            .border_color(input_border)
            .occlude()
            .flex()
            .items_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(icons::icon(
                icons::SEARCH,
                13.,
                if key_recording {
                    theme.accent.primary
                } else {
                    theme.text.muted
                },
            ))
            .child(search_inner)
            .when(has_any_filter, |el| {
                el.child(
                    div().mr(px(2.)).child(
                        IconButton::new("shortcuts-search-clear", icons::CLOSE)
                            .size(IconButtonSize::Xs)
                            .icon_size(10.)
                            .tooltip("清空搜索 (Esc)")
                            .on_click(move |_, _, cx| {
                                clear_entity.update(cx, |this, cx| this.clear_shortcut_search(cx));
                            }),
                    ),
                )
            })
            .child(record_icon_btn)
            .into_any_element()
    }

    /// 渲染快捷键页主体（6 张分组卡片复用 SettingCard 统一样式与 `Divider::horizontal().mx(16.)`，底部放全量重置卡片）。
    pub(super) fn render_shortcuts_content(&self, cx: &mut Context<Self>) -> AnyElement {
        let key_filter = self.ui.shortcut_key_search_filter.as_deref();
        let text_query = self.shortcut_search_field.read(cx).text();
        let trimmed_text = text_query.trim();

        let matched_ids: Vec<ShortcutCommandId> = if let Some(canon) = key_filter {
            self.resolved_shortcuts.commands_using_key(canon)
        } else if !trimmed_text.is_empty() {
            self.resolved_shortcuts.search_commands(trimmed_text)
        } else {
            Vec::new()
        };

        let filtering = key_filter.is_some() || !trimmed_text.is_empty();
        if filtering && matched_ids.is_empty() {
            return self.render_shortcuts_empty(key_filter, trimmed_text, cx);
        }

        let mut page = SettingPage::new();
        for group in ShortcutGroup::ALL {
            let items: Vec<ShortcutCommandId> = commands_in_group(group)
                .map(|m| m.id)
                .filter(|id| !filtering || matched_ids.contains(id))
                .collect();
            if items.is_empty() {
                continue;
            }
            let rows: Vec<AnyElement> = items
                .into_iter()
                .map(|id| self.render_shortcut_command_row(id, cx))
                .collect();
            page = page.section(SettingCard::new().heading(group.label()).rows(rows));
        }

        if !filtering {
            page = page.section(self.render_reset_all_card(cx));
        }

        page.into_any_element()
    }

    fn render_reset_all_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let customized_count = self.resolved_shortcuts.customized_count();
        let has_custom = customized_count > 0;
        let detail = if has_custom {
            format!("当前已自定义 {customized_count} 项快捷键，点击将清除全部自定义并还原默认")
        } else {
            "所有快捷键当前均为默认配置".to_owned()
        };

        SettingCard::new()
            .heading("重置")
            .rows([ActionRow::new(
                "shortcuts-reset-all",
                "恢复全部默认快捷键",
                detail,
                "恢复全部默认",
                move |_, _, cx| {
                    entity.update(cx, |this, cx| {
                        this.cancel_shortcut_record(cx);
                        this.close_shortcut_context_menu(cx);
                        cx.emit(SettingsEvent::RequestResetAllShortcuts);
                    });
                },
            )
            .disabled(!has_custom)
            .into_any_element()])
            .into_any_element()
    }

    fn render_shortcuts_empty(
        &self,
        key_filter: Option<&str>,
        text_query: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = *cx.theme();
        let entity = cx.entity();
        let (title, detail) = if let Some(canon) = key_filter {
            (
                format!("无命令使用快捷键 {}", format_shortcut_display(canon)),
                "可继续按下其他组合键查询，或清空筛选查看全部命令".to_owned(),
            )
        } else {
            (
                format!("未找到与「{text_query}」匹配的命令"),
                "可尝试搜索中文命令名、英文别名或按键文本（如 粗体、bold、Ctrl+Shift+K）"
                    .to_owned(),
            )
        };

        div()
            .w_full()
            .pt(px(80.))
            .px(px(24.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.))
            .child(icons::icon(icons::KEYBOARD, 26., fade(theme.text.muted, 0.7)))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text.primary)
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(theme.text.muted)
                    .child(detail),
            )
            .child(
                div().pt(px(4.)).occlude().child(
                    Button::new("shortcuts-empty-clear", "清空筛选")
                        .variant(ButtonVariant::Secondary)
                        .size(ButtonSize::Sm)
                        .on_click(move |_, _, cx| {
                            entity.update(cx, |this, cx| this.clear_shortcut_search(cx));
                        }),
                ),
            )
            .into_any_element()
    }

    fn render_shortcut_command_row(
        &self,
        command: ShortcutCommandId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = *cx.theme();
        let entity = cx.entity();
        let keys = self.resolved_shortcuts.keys_for(command);
        let is_custom = self.resolved_shortcuts.is_customized(command);

        let is_editing = self
            .ui
            .shortcut_record
            .as_ref()
            .is_some_and(|rec| rec.command == command);
        let reveal_entry = self.ui.shortcut_edit_reveal.entry(command);
        let is_hovered = !is_editing && self.ui.hovered_shortcut == Some(command);

        let mut trailing = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .flex_shrink_0();

        if !is_editing {
            if is_hovered {
                let mut actions = div()
                    .mr(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .flex_shrink_0();

                if is_custom {
                    let reset_entity = entity.clone();
                    actions = actions.child(
                        IconButton::new(("sc-hover-reset", command as usize), icons::REFRESH)
                            .size(IconButtonSize::Sm)
                            .icon_size(13.)
                            .tooltip("恢复默认")
                            .stop_propagation()
                            .on_click(move |_, _, cx| {
                                reset_entity.update(cx, |this, cx| {
                                    this.reset_single_shortcut(command, cx);
                                });
                            }),
                    );
                }

                let edit_entity = entity.clone();
                actions = actions.child(
                    IconButton::new(("sc-hover-edit", command as usize), icons::RENAME)
                        .size(IconButtonSize::Sm)
                        .icon_size(13.)
                        .tooltip("编辑快捷键")
                        .stop_propagation()
                        .on_click(move |_, window, cx| {
                            edit_entity.update(cx, |this, cx| {
                                this.start_shortcut_edit(command, window, cx);
                            });
                        }),
                );

                trailing = trailing.child(actions);
            }

            if keys.is_empty() {
                let edit_entity = entity.clone();
                trailing = trailing.child(
                    div()
                        .id(("sc-unset", command as usize))
                        .h(px(24.))
                        .px(px(4.))
                        .flex()
                        .items_center()
                        .cursor(CursorStyle::PointingHand)
                        .text_size(px(12.))
                        .text_color(if is_hovered {
                            theme.text.secondary
                        } else {
                            theme.text.muted
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            edit_entity.update(cx, |this, cx| {
                                this.start_shortcut_edit(command, window, cx);
                            });
                        })
                        .child("未设置"),
                );
            } else {
                for (slot, canon) in keys.iter().enumerate() {
                    let edit_entity = entity.clone();
                    let ctx_entity = entity.clone();
                    let display = format_shortcut_display(canon);

                    trailing = trailing.child(
                        div()
                            .id(("sc-cap", (command as usize) * 8 + slot))
                            .cursor(CursorStyle::PointingHand)
                            .rounded(px(6.))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_mouse_down(
                                MouseButton::Right,
                                move |event: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    ctx_entity.update(cx, |this, cx| {
                                        this.open_shortcut_context_menu(
                                            event.position,
                                            command,
                                            Some(slot),
                                            cx,
                                        );
                                    });
                                },
                            )
                            .on_click(move |_, window, cx| {
                                edit_entity.update(cx, |this, cx| {
                                    this.start_shortcut_edit(command, window, cx);
                                });
                            })
                            .child(render_keycap_pill(display, false, is_hovered, cx)),
                    );
                }
            }
        }

        let hover_entity = entity.clone();
        let row_ctx_entity = entity.clone();
        let default_slot = (!keys.is_empty()).then_some(0);
        let header_row = div()
            .id(("sc-row", command as usize))
            .w_full()
            .min_h(px(44.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .px(px(16.))
            .py(px(10.))
            .on_hover(move |&hovered, _, cx| {
                hover_entity.update(cx, |this, cx| {
                    if hovered {
                        if this.ui.hovered_shortcut != Some(command) {
                            this.ui.hovered_shortcut = Some(command);
                            cx.notify();
                        }
                    } else if this.ui.hovered_shortcut == Some(command) {
                        this.ui.hovered_shortcut = None;
                        cx.notify();
                    }
                });
            })
            .on_mouse_down(MouseButton::Right, move |event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                row_ctx_entity.update(cx, |this, cx| {
                    this.open_shortcut_context_menu(event.position, command, default_slot, cx);
                });
            })
            .child(render_command_title(command, is_custom, is_editing, cx))
            .child(trailing);

        let Some(entry) = reveal_entry else {
            return header_row.into_any_element();
        };

        let progress = entry.tween.value();
        let running = entry.tween.is_running() || progress < 0.999;
        let active_snapshot = self
            .ui
            .shortcut_record
            .as_ref()
            .filter(|rec| rec.command == command)
            .unwrap_or(&entry.snapshot);
        let interactive = is_editing && entry.tween.target() > 0.5;
        let body = self.render_inline_edit_body(active_snapshot, interactive, cx);

        let animated_body: AnyElement = if running {
            let full_h = self
                .ui
                .shortcut_edit_reveal
                .measured_height(command)
                .unwrap_or(EDIT_BODY_FALLBACK_H);
            let visible_h = (full_h * progress).max(0.0);
            div()
                .w_full()
                .h(px(visible_h))
                .overflow_hidden()
                .opacity(progress)
                .child(body)
                .into_any_element()
        } else {
            body
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .child(header_row)
            .child(animated_body)
            .into_any_element()
    }

    /// Winc 风格行内编辑展开区（芯片、录制框、`取消`、`保存` 严格等高对齐，已有与新录快捷键均带清晰无描边背景胶囊）。
    fn render_inline_edit_body(
        &self,
        rec: &ShortcutRecordState,
        interactive: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = *cx.theme();
        let entity = cx.entity();
        let command = rec.command;
        let original_keys = self.resolved_shortcuts.keys_for(command);

        let mut final_keys = rec.draft_keys.clone();
        if let Some(cand) = &rec.candidate {
            final_keys.push(cand.clone());
        }
        let has_changes = final_keys.as_slice() != original_keys;
        let can_save = interactive && rec.error.is_none() && has_changes;
        let can_add_more = rec.draft_keys.len() < MAX_KEYS_PER_COMMAND;

        let card_bg = if theme.dark {
            theme.surfaces.panel_bg
        } else {
            mix(theme.surfaces.window_bg, theme.text.primary, 0.042)
        };
        // 编辑区快捷键芯片背景：与卡片底色保持清晰对比，无描边。
        let chip_bg = if theme.dark {
            mix(card_bg, theme.text.primary, 0.145)
        } else {
            mix(card_bg, theme.text.primary, 0.105)
        };
        let input_bg = if theme.dark {
            mix(theme.surfaces.window_bg, theme.text.primary, 0.03)
        } else {
            theme.surfaces.window_bg
        };
        let slot_border = if rec.error.is_some() {
            theme.accent.danger
        } else {
            theme.accent.primary
        };

        let mut left_strip = div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(6.));

        for (idx, canon) in rec.draft_keys.iter().enumerate() {
            let rm_entity = entity.clone();
            let display = format_shortcut_display(canon);
            left_strip = left_strip.child(
                div()
                    .id(("sc-draft-chip", (command as usize) * 8 + idx))
                    .h(px(EDIT_CONTROL_H))
                    .pl(px(10.))
                    .pr(px(5.))
                    .rounded(px(EDIT_CONTROL_RADIUS))
                    .bg(chip_bg)
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(
                        div()
                            .font_family(theme.mono())
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text.primary)
                            .child(display),
                    )
                    .child(
                        div()
                            .id(("sc-draft-rm", (command as usize) * 8 + idx))
                            .w(px(20.))
                            .h(px(20.))
                            .rounded(px(5.))
                            .cursor(CursorStyle::PointingHand)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(theme.text.muted)
                            .hover(move |s| {
                                s.bg(theme.states.hover).text_color(theme.text.primary)
                            })
                            .tooltip(tooltip_text("移除此快捷键"))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, _, cx| {
                                if !interactive {
                                    return;
                                }
                                cx.stop_propagation();
                                rm_entity.update(cx, |this, cx| {
                                    this.remove_draft_shortcut_key(idx, cx);
                                });
                            })
                            .child(icons::inherit(icons::CLOSE, 10.)),
                    ),
            );
        }

        if can_add_more {
            let clear_cand_entity = entity.clone();
            let cand_pill_bg = if theme.dark {
                mix(input_bg, theme.text.primary, 0.16)
            } else {
                mix(input_bg, theme.text.primary, 0.095)
            };
            let slot_inner: AnyElement = if let Some(preview) = &rec.modifiers_preview {
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .h(px(22.))
                            .px(px(8.))
                            .rounded(px(5.))
                            .bg(fade(
                                theme.accent.primary,
                                if theme.dark { 0.22 } else { 0.14 },
                            ))
                            .flex()
                            .items_center()
                            .font_family(theme.mono())
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.accent.primary)
                            .child(preview.clone()),
                    )
                    .into_any_element()
            } else if let Some(canon) = &rec.candidate {
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        div()
                            .h(px(22.))
                            .px(px(8.))
                            .rounded(px(5.))
                            .bg(cand_pill_bg)
                            .flex()
                            .items_center()
                            .font_family(theme.mono())
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text.primary)
                            .child(format_shortcut_display(canon)),
                    )
                    .child(
                        div()
                            .id("sc-cand-clear")
                            .w(px(20.))
                            .h(px(20.))
                            .rounded(px(5.))
                            .flex_shrink_0()
                            .cursor(CursorStyle::PointingHand)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(theme.text.muted)
                            .hover(move |s| {
                                s.bg(theme.states.hover).text_color(theme.text.primary)
                            })
                            .tooltip(tooltip_text("清除已录制的按键"))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, _, cx| {
                                if !interactive {
                                    return;
                                }
                                cx.stop_propagation();
                                clear_cand_entity.update(cx, |this, cx| {
                                    this.clear_record_candidate(cx);
                                });
                            })
                            .child(icons::inherit(icons::CLOSE, 10.)),
                    )
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(12.5))
                    .text_color(theme.text.muted)
                    .truncate()
                    .child("按下快捷键")
                    .into_any_element()
            };

            left_strip = left_strip.child(
                div()
                    .flex_1()
                    .min_w(px(164.))
                    .max_w(px(248.))
                    .h(px(EDIT_CONTROL_H))
                    .pl(px(8.))
                    .pr(px(5.))
                    .rounded(px(EDIT_CONTROL_RADIUS))
                    .bg(input_bg)
                    .border_1()
                    .border_color(slot_border)
                    .when(rec.error.is_none(), |el| {
                        el.shadow(theme.shadow_focus_ring())
                    })
                    .flex()
                    .items_center()
                    .child(slot_inner),
            );
        }

        let cancel_bg = mix(
            card_bg,
            theme.text.primary,
            if theme.dark { 0.12 } else { 0.085 },
        );
        let cancel_hover_bg = mix(
            card_bg,
            theme.text.primary,
            if theme.dark { 0.18 } else { 0.135 },
        );
        let cancel_entity = entity.clone();
        let cancel_btn = div()
            .id("sc-rec-cancel")
            .h(px(EDIT_CONTROL_H))
            .px(px(14.))
            .rounded(px(EDIT_CONTROL_RADIUS))
            .bg(cancel_bg)
            .flex_shrink_0()
            .cursor(CursorStyle::PointingHand)
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text.primary)
            .hover(move |s| s.bg(cancel_hover_bg))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| {
                if !interactive {
                    return;
                }
                cancel_entity.update(cx, |this, cx| {
                    this.cancel_shortcut_record(cx);
                });
            })
            .child("取消");

        let save_entity = entity;
        let mut save_btn = div()
            .id("sc-rec-save")
            .h(px(EDIT_CONTROL_H))
            .px(px(14.))
            .rounded(px(EDIT_CONTROL_RADIUS))
            .bg(theme.accent.primary)
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.text.on_accent)
            .child("保存");

        if can_save {
            save_btn = save_btn
                .cursor(CursorStyle::PointingHand)
                .hover(|s| s.opacity(0.9))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    save_entity.update(cx, |this, cx| {
                        this.save_shortcut_record(cx);
                    });
                });
        } else {
            save_btn = save_btn.opacity(0.38).cursor_default();
        }

        let (hint_color, hint_text): (gpui::Rgba, String) = if let Some(err) = &rec.error {
            (theme.accent.danger, err.clone())
        } else if let (Some(canon), Some(owner)) = (&rec.candidate, rec.conflict_owner) {
            (
                theme.accent.primary,
                format!(
                    "保存后 {} 将从「{}」改给此命令",
                    format_shortcut_display(canon),
                    owner.meta().title
                ),
            )
        } else if !can_add_more {
            (
                theme.text.muted,
                "每条命令最多绑定 3 个快捷键，可点击 × 移除已有按键".to_owned(),
            )
        } else if !rec.draft_keys.is_empty() {
            (theme.text.muted, "新的快捷键会加在已有的键之后".to_owned())
        } else if original_keys.is_empty() {
            (theme.text.muted, "按下快捷键以绑定此命令".to_owned())
        } else {
            (
                theme.text.muted,
                "按下新快捷键重新绑定，或直接点击保存设为无快捷键".to_owned(),
            )
        };

        let height_sink = self.ui.shortcut_edit_reveal.height_sink();
        div()
            .relative()
            .w_full()
            .px(px(16.))
            .pb(px(12.))
            .flex()
            .flex_col()
            .gap(px(9.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                canvas(
                    move |bounds, _, _| {
                        let h = f32::from(bounds.size.height);
                        if h.is_finite() && h > 1.0 {
                            height_sink.borrow_mut().insert(command, h);
                        }
                    },
                    |_, (), _, _| (),
                )
                .absolute()
                .inset_0(),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(left_strip)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .flex_shrink_0()
                            .child(cancel_btn)
                            .child(save_btn),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(hint_color)
                    .child(hint_text),
            )
            .into_any_element()
    }

    /// 渲染快捷键行右键上下文菜单（编辑 / 移除 / 恢复默认）。
    pub(super) fn render_shortcut_context_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu_state = self.ui.shortcut_context_menu.clone()?;
        let viewport = window.viewport_size();
        let menu_w = 176.0_f32;
        let menu_h = 124.0_f32;
        let left = f32::from(menu_state.position.x)
            .clamp(8.0, (f32::from(viewport.width) - menu_w - 8.0).max(8.0));
        let top = f32::from(menu_state.position.y)
            .clamp(8.0, (f32::from(viewport.height) - menu_h - 8.0).max(8.0));

        let command = menu_state.command;
        let keys = self.resolved_shortcuts.keys_for(command);
        let slot = menu_state.slot.filter(|&i| i < keys.len());
        let is_custom = self.resolved_shortcuts.is_customized(command);

        let dismiss_entity = cx.entity();
        let e_edit = cx.entity();
        let mut surface = MenuSurface::new("shortcut-ctx-menu").width(menu_w).child(
            MenuItem::new("sc-ctx-edit", "编辑快捷键…").on_click(move |_, window, cx| {
                e_edit.update(cx, |this, cx| {
                    this.start_shortcut_edit(command, window, cx);
                });
            }),
        );

        if let Some(slot_idx) = slot {
            let e_rm = cx.entity();
            surface = surface.child(
                MenuItem::new("sc-ctx-remove", "移除此快捷键")
                    .danger(true)
                    .on_click(move |_, _, cx| {
                        e_rm.update(cx, |this, cx| {
                            this.remove_shortcut_slot(command, slot_idx, cx);
                        });
                    }),
            );
        }

        let e_reset = cx.entity();
        surface = surface
            .child(Divider::horizontal().snap_ceil().my(4.))
            .child(
                MenuItem::new("sc-ctx-reset", "恢复默认")
                    .disabled(!is_custom)
                    .on_click(move |_, _, cx| {
                        e_reset.update(cx, |this, cx| {
                            this.reset_single_shortcut(command, cx);
                        });
                    }),
            );

        Some(
            Backdrop::transparent("shortcut-ctx-backdrop", move |_, cx| {
                dismiss_entity.update(cx, |this, cx| this.close_shortcut_context_menu(cx));
            })
            .child(
                div()
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .child(surface),
            )
            .into_any_element(),
        )
    }
}

fn render_command_title(
    command: ShortcutCommandId,
    is_custom: bool,
    editing: bool,
    cx: &Context<SettingsView>,
) -> AnyElement {
    let theme = *cx.theme();
    let meta = command.meta();
    div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .text_size(px(13.5))
                .line_height(px(19.))
                .when(editing, |el| el.font_weight(FontWeight::MEDIUM))
                .text_color(theme.text.primary)
                .truncate()
                .child(meta.title),
        )
        .when(meta.scope == ShortcutScope::Editor, |el| {
            el.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(12.))
                    .text_color(fade(theme.text.muted, 0.78))
                    .child("编辑区"),
            )
        })
        .when(is_custom, |el| {
            el.child(
                div()
                    .id(("sc-modified-dot", command as usize))
                    .w(px(5.5))
                    .h(px(5.5))
                    .rounded_full()
                    .flex_shrink_0()
                    .bg(theme.accent.primary)
                    .tooltip(tooltip_text("已自定义")),
            )
        })
        .into_any_element()
}

/// 纯平无描边键帽胶囊（柔和中性底色呈现层次，悬停略提亮，录制态高亮主题柔底）。
fn render_keycap_pill(
    label: String,
    accent: bool,
    hovered: bool,
    cx: &Context<SettingsView>,
) -> AnyElement {
    let theme = *cx.theme();
    let card_bg = if theme.dark {
        theme.surfaces.panel_bg
    } else {
        mix(theme.surfaces.window_bg, theme.text.primary, 0.042)
    };
    let bg = if accent {
        fade(theme.accent.primary, if theme.dark { 0.22 } else { 0.14 })
    } else if theme.dark {
        fade(
            mix(
                card_bg,
                theme.text.primary,
                if hovered { 0.16 } else { 0.11 },
            ),
            1.0,
        )
    } else {
        fade(
            mix(
                card_bg,
                theme.text.primary,
                if hovered { 0.125 } else { 0.085 },
            ),
            1.0,
        )
    };
    let text_color = if accent {
        theme.accent.primary
    } else if hovered {
        theme.text.primary
    } else {
        theme.text.secondary
    };

    div()
        .h(px(24.))
        .min_w(px(28.))
        .px(px(9.))
        .rounded(px(6.))
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .font_family(theme.mono())
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(text_color)
        .child(label)
        .into_any_element()
}

fn format_command_names(commands: &[ShortcutCommandId]) -> String {
    commands
        .iter()
        .map(|id| format!("「{}」", id.meta().title))
        .collect::<Vec<_>>()
        .join("、")
}
