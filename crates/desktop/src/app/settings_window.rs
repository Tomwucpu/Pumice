//! 独立单例设置窗口根视图 `SettingsWindow`：负责设置持久化、跨窗口广播、主题联动与窗口快捷键。

use std::time::Duration;

use gpui::{
    AppContext, Context, Entity, FocusHandle, InteractiveElement, IntoElement, KeystrokeEvent,
    ModifiersChangedEvent, MouseButton, ParentElement, PromptLevel, Render, Styled, Subscription,
    Task, Window, canvas, div,
};
use pumice_storage::{Appearance, FileSettings, Settings, ShortcutSettings, Store, open_folder_in_explorer};

use super::{AppHub, bindings, toast};
use crate::{
    features::settings::{SettingsEvent, SettingsView},
    ui::{
        actions::{CloseWindow, Dismiss, Find, OpenSettings, PageDown, PageUp},
        theme::{self, ActiveTheme, UI_FONT},
    },
};

const TOAST_MS: u64 = 2200;

pub struct SettingsWindow {
    focus: FocusHandle,
    view: Entity<SettingsView>,
    store: Option<Store>,
    settings: Settings,
    modal_open: bool,
    toast_message: Option<String>,
    toast_generation: usize,
    _toast_timer: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl SettingsWindow {
    pub fn new(initial: Settings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = Store::local().ok();
        let focus = cx.focus_handle();
        let view = cx.new(|cx| SettingsView::new(&initial, cx));

        let mut subscriptions = vec![
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                SettingsEvent::Close => {
                    AppHub::unregister_settings_window(cx);
                    window.remove_window();
                }
                SettingsEvent::AppearanceChanged(appearance) => {
                    this.save_settings(|settings| settings.appearance = *appearance, cx);
                    let next = theme::resolve_theme(*appearance, window);
                    AppHub::broadcast_theme(None, next, cx);
                }
                SettingsEvent::DisplayChanged(display) => {
                    this.save_settings(|settings| settings.display = *display, cx);
                }
                SettingsEvent::EditorChanged(editor_cfg) => {
                    this.save_settings(|settings| settings.editor = *editor_cfg, cx);
                }
                SettingsEvent::DisableTypewriterAndFocusMode => {
                    this.save_settings(
                        |settings| {
                            settings.editor.typewriter_mode = false;
                            settings.editor.focus_mode = false;
                        },
                        cx,
                    );
                    let snapshot = this.settings.clone();
                    this.view.update(cx, |sv, cx| sv.sync_all(&snapshot, cx));
                    this.show_toast("打字机模式 / 专注模式 已被关闭。", cx);
                }
                SettingsEvent::SidebarChanged(sidebar_cfg) => {
                    // 设置面板只编辑侧栏过滤与悬停显示偏好，窗口各自提交显隐、页签和布局变更。
                    this.save_settings(
                        |settings| {
                            let sidebar = &mut settings.sidebar;
                            sidebar.show_hidden_files = sidebar_cfg.show_hidden_files;
                            sidebar.tree_filter_mode = sidebar_cfg.tree_filter_mode;
                            sidebar.tree_filter_patterns.clone_from(&sidebar_cfg.tree_filter_patterns);
                            sidebar.library_filter_mode = sidebar_cfg.library_filter_mode;
                            sidebar.library_filter_patterns.clone_from(&sidebar_cfg.library_filter_patterns);
                            sidebar.hover_reveal = sidebar_cfg.hover_reveal;
                        },
                        cx,
                    );
                }
                SettingsEvent::ImagesChanged(images_cfg) => {
                    this.save_settings(|settings| settings.images = images_cfg.clone(), cx);
                }
                SettingsEvent::MarkdownChanged(md_cfg) => {
                    this.save_settings(|settings| settings.markdown = md_cfg.clone(), cx);
                }
                SettingsEvent::FileChanged(file_cfg) => {
                    // 保留文档窗口更新的启动标记和最近文件，面板只修改文件偏好。
                    this.save_settings(
                        |settings| {
                            settings.file = FileSettings {
                                last_opened_file: settings.file.last_opened_file.take(),
                                has_launched: settings.file.has_launched,
                                ..file_cfg.clone()
                            };
                        },
                        cx,
                    );
                }
                SettingsEvent::ShortcutsChanged(shortcuts_cfg) => {
                    bindings::apply(shortcuts_cfg, cx);
                    this.save_settings(|settings| settings.shortcuts = shortcuts_cfg.clone(), cx);
                }
                SettingsEvent::OpenDraftsFolder => {
                    this.open_drafts_folder(cx);
                }
                SettingsEvent::RequestClearHistory => {
                    this.confirm_clear_history(window, cx);
                }
                SettingsEvent::RequestResetAllShortcuts => {
                    this.confirm_reset_all_shortcuts(window, cx);
                }
                SettingsEvent::Notice(msg) => {
                    this.show_toast(msg.clone(), cx);
                }
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    crate::ui::dismiss_tooltip(cx);
                    this.view
                        .update(cx, |sv, cx| sv.cancel_shortcut_capture_on_blur(cx));
                }
            }),
            cx.observe_window_appearance(window, |this, window, cx| {
                if this.settings.appearance == Appearance::System {
                    let next = theme::resolve_theme(Appearance::System, window);
                    AppHub::broadcast_theme(None, next, cx);
                }
            }),
        ];

        // 快捷键录制 / 按键反查态下在设置窗口内全局拦截按键，避免误触 Ctrl+W / Ctrl+F / Ctrl+, 等窗口动作。
        let settings_handle = window.window_handle();
        let view_for_intercept = view.downgrade();
        subscriptions.push(cx.intercept_keystrokes(
            move |event: &KeystrokeEvent, window, cx| {
                if window.window_handle() != settings_handle {
                    return;
                }
                let Some(view_entity) = view_for_intercept.upgrade() else {
                    return;
                };
                if !view_entity.read(cx).is_capturing_shortcut() {
                    return;
                }
                let consumed = view_entity.update(cx, |sv, cx| {
                    sv.handle_recorded_keystroke(&event.keystroke, window, cx)
                });
                if consumed {
                    cx.stop_propagation();
                }
            },
        ));

        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            let allow = weak
                .update(cx, |this, cx| {
                    this.view.update(cx, |sv, cx| sv.validate_before_close(cx))
                })
                .unwrap_or(true);
            if allow {
                AppHub::unregister_settings_window(cx);
            }
            allow
        });

        subscriptions.push(cx.on_release(|_, cx| {
            AppHub::unregister_settings_window(cx);
        }));

        window.set_window_title("设置 — Pumice");
        focus.focus(window);

        Self {
            focus,
            view,
            store,
            settings: initial,
            modal_open: false,
            toast_message: None,
            toast_generation: 0,
            _toast_timer: None,
            _subscriptions: subscriptions,
        }
    }

    /// 接收来自主文档窗口的配置变更广播，保持设置窗口状态实时同步。
    pub fn sync_external_settings(&mut self, settings: Settings, cx: &mut Context<Self>) {
        self.settings = settings.clone();
        self.view.update(cx, |sv, cx| sv.sync_all(&settings, cx));
        cx.notify();
    }

    fn save_settings(&mut self, update: impl FnOnce(&mut Settings), cx: &mut Context<Self>) {
        self.settings = AppHub::update_settings(None, update, cx);
        if let Err(err) = AppHub::flush_settings(cx) {
            self.show_toast(format!("无法保存设置：{err:#}"), cx);
        }
    }

    fn show_toast(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.toast_generation += 1;
        let current = self.toast_generation;
        self.toast_message = Some(message.into());
        self._toast_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(TOAST_MS))
                .await;
            _ = weak.update(cx, |this, cx| {
                if this.toast_generation == current {
                    this.toast_message = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn open_drafts_folder(&mut self, cx: &mut Context<Self>) {
        let Some(store) = &self.store else {
            self.show_toast("本地草稿目录不可用", cx);
            return;
        };
        if let Err(err) = store
            .ensure_drafts_dir()
            .and_then(|dir| open_folder_in_explorer(&dir))
        {
            self.show_toast(format!("无法打开草稿目录：{err:#}"), cx);
        }
    }

    fn confirm_clear_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open {
            return;
        }
        self.modal_open = true;
        let reply = window.prompt(
            PromptLevel::Warning,
            "清除历史文件记录",
            Some("选择是否一并清除在侧边栏中固定的文件夹。"),
            &[
                "只清除历史文件和文件夹",
                "清除历史和固定的文件和文件夹",
                "取消",
            ],
            cx,
        );
        cx.spawn_in(window, async move |weak, cx| {
            let answer = reply.await.ok();
            _ = weak.update_in(cx, |this, _, cx| {
                this.modal_open = false;
                match answer {
                    Some(0) => this.clear_history(false, cx),
                    Some(1) => this.clear_history(true, cx),
                    _ => {}
                }
            });
        })
        .detach();
    }

    fn clear_history(&mut self, include_pinned: bool, cx: &mut Context<Self>) {
        self.save_settings(
            |settings| {
                settings.recent.clear();
                settings.sidebar.recent_folders.clear();
                settings.file.last_opened_file = None;
                if include_pinned {
                    settings.sidebar.pinned_folders.clear();
                }
            },
            cx,
        );
        let snapshot = self.settings.clone();
        self.view.update(cx, |sv, cx| sv.sync_all(&snapshot, cx));
        self.show_toast(
            if include_pinned {
                "已清除历史和固定记录"
            } else {
                "已清除历史文件和文件夹记录"
            },
            cx,
        );
    }

    fn confirm_reset_all_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open {
            return;
        }
        self.modal_open = true;
        let reply = window.prompt(
            PromptLevel::Warning,
            "恢复全部默认快捷键",
            Some("将清除所有自定义快捷键并还原为默认配置。"),
            &["恢复全部默认", "取消"],
            cx,
        );
        cx.spawn_in(window, async move |weak, cx| {
            let answer = reply.await.ok();
            _ = weak.update_in(cx, |this, _, cx| {
                this.modal_open = false;
                if answer == Some(0) {
                    let shortcuts = ShortcutSettings::default();
                    bindings::apply(&shortcuts, cx);
                    this.save_settings(|settings| settings.shortcuts = shortcuts, cx);
                    let snapshot = this.settings.clone();
                    this.view.update(cx, |sv, cx| sv.sync_all(&snapshot, cx));
                    this.show_toast("已恢复全部默认快捷键", cx);
                }
            });
        })
        .detach();
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.theme();
        let focus_handle = self.focus.clone();
        let mut root = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.surfaces.window_bg)
            .text_color(theme.text.primary)
            .font_family(UI_FONT)
            // 不在根容器使用 track_focus（其内置 MouseDown 会调用 prevent_default，导致 Windows 吞掉 HTCAPTION 拖拽），
            // 改由零尺寸 canvas 在 prepaint 挂载焦点节点，并用不阻断事件的点击监听在空白处收回输入框焦点。
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, _| {
                    if !this.focus.is_focused(window) {
                        this.focus.focus(window);
                    }
                }),
            )
            .on_modifiers_changed(cx.listener(
                |this, event: &ModifiersChangedEvent, _, cx| {
                    this.view
                        .update(cx, |sv, cx| sv.handle_modifiers_changed(&event.modifiers, cx));
                },
            ))
            .child(
                canvas(
                    move |_, window, cx| {
                        window.set_focus_handle(&focus_handle, cx);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_0(),
            )
            .on_action(cx.listener(|this, _: &Find, window, cx| {
                this.view.update(cx, |sv, cx| sv.focus_search(window, cx));
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.view.update(cx, |sv, cx| sv.focus_search(window, cx));
            }))
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| {
                this.view.update(cx, |sv, cx| {
                    let _ = sv.dismiss_overlay_or_close(cx);
                });
            }))
            .on_action(cx.listener(|this, _: &CloseWindow, window, cx| {
                if this.view.update(cx, |sv, cx| sv.validate_before_close(cx)) {
                    AppHub::unregister_settings_window(cx);
                    window.remove_window();
                }
            }))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| {
                this.view.update(cx, |sv, cx| sv.page_scroll(-1.0, cx));
            }))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| {
                this.view.update(cx, |sv, cx| sv.page_scroll(1.0, cx));
            }))
            .child(self.view.clone());

        if let Some(message) = &self.toast_message {
            root = root.child(toast::render_toast_pill(
                message,
                self.toast_generation,
                16.,
                cx,
            ));
        }
        if window.is_window_active()
            && let Some(tooltip_el) = crate::ui::render_active_tooltip(window, cx)
        {
            root = root.child(tooltip_el);
        }

        root
    }
}
