//! 文件管理与过滤设置面板（对齐 Typora 1.14.9「文件」分组全部配置项）。

use std::time::Instant;

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    Styled, div, px,
};
use pumice_storage::{
    DefaultExtensionPreset, DropFolderAction, DropMarkdownAction, DropOtherAction,
    LibraryFilterMode, SUPPORTED_EXTENSIONS, StartupAction, TreeFilterMode,
};

use super::{
    SettingsEvent, SettingsView,
    state::{FilterTarget, SettingsDropdown},
};
use crate::ui::{
    ActionRow, Divider, DropdownOption, PathPickRow, SelectRow, SettingCard, SettingPage,
    SwitchRow, bind_submit_cancel, theme::ActiveTheme,
};

pub(super) fn render_file_panel(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let theme = *cx.theme();
    let entity = cx.entity();

    // 1. 启动选项卡片
    let startup_action = view.file.startup_action;
    let startup_options = [
        (StartupAction::NewFile, "打开新文件"),
        (
            StartupAction::RestoreLastFolders,
            "重新打开上次使用的目录",
        ),
        (
            StartupAction::RestoreLastFilesAndFolders,
            "重新打开上次使用的文件和目录",
        ),
        (StartupAction::OpenCustomFolder, "打开指定目录"),
    ]
    .into_iter()
    .map(|(action, label)| {
        let opt_entity = entity.clone();
        DropdownOption::new(label, startup_action == action, move |_, _, cx| {
            opt_entity.update(cx, |this, cx| {
                this.file.startup_action = action;
                this.ui.dropdown_open = None;
                cx.emit(SettingsEvent::FileChanged(this.file.clone()));
                cx.notify();
            });
        })
    });

    let startup_toggle = entity.clone();
    let startup_row = SelectRow::new(
        "启动时",
        "startup-action-trigger",
        "startup-action-dropdown",
        startup_action_label(startup_action),
        view.ui.dropdown_open == Some(SettingsDropdown::Startup),
        move |_, _, cx| {
            startup_toggle.update(cx, |this, cx| {
                this.commit_custom_extension(cx);
                this.ui.dropdown_open = (this.ui.dropdown_open != Some(SettingsDropdown::Startup))
                    .then_some(SettingsDropdown::Startup);
                cx.notify();
            });
        },
    )
    .label_width(116.)
    .options(startup_options);

    let mut startup_card = SettingCard::new().heading("启动选项").child(startup_row);
    if startup_action == StartupAction::OpenCustomFolder {
        let folder_text = view
            .file
            .startup_folder
            .as_ref()
            .map(|p| SharedString::from(p.display().to_string()));
        let pick_entity = entity.clone();
        startup_card = startup_card.child(PathPickRow::new(
            "startup-folder-pick",
            folder_text,
            "尚未选择启动目录",
            "选择文件夹…",
            move |_, _, cx| {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    pick_entity.update(cx, |this, cx| {
                        this.file.startup_folder = Some(dir);
                        cx.emit(SettingsEvent::FileChanged(this.file.clone()));
                        cx.notify();
                    });
                }
            },
        ));
    }

    // 2. 大纲与默认文件类型卡片
    let outline_collapsible = view.file.outline_collapsible;
    let outline_entity = entity.clone();
    let outline_switch = SwitchRow::new(
        "outline-collapsible-switch",
        "允许折叠和展开侧边栏的大纲视图",
        "关闭后将立即展开全部大纲节点，并隐藏侧边栏大纲的折叠箭头。",
        view.ui
            .switch_progress("outline-collapsible-switch", outline_collapsible),
        move |_, _, cx| {
            outline_entity.update(cx, |this, cx| {
                this.ui.set_switch(
                    "outline-collapsible-switch",
                    outline_collapsible,
                    Instant::now(),
                    false,
                );
                this.file.outline_collapsible = !this.file.outline_collapsible;
                cx.emit(SettingsEvent::FileChanged(this.file.clone()));
                cx.notify();
            });
        },
    );

    let preset = view.file.extension_preset();
    let show_custom_ext = view.ui.custom_ext_editing || preset == DefaultExtensionPreset::Custom;
    let ext_options = [
        (DefaultExtensionPreset::Md, "Markdown (.md)"),
        (DefaultExtensionPreset::Markdown, "Markdown (.markdown)"),
        (DefaultExtensionPreset::Text, "Text File (.text)"),
        (DefaultExtensionPreset::Custom, "自定义"),
    ]
    .into_iter()
    .map(|(choice, label)| {
        let opt_entity = entity.clone();
        let selected = if choice == DefaultExtensionPreset::Custom {
            show_custom_ext
        } else {
            !view.ui.custom_ext_editing && preset == choice
        };
        DropdownOption::new(label, selected, move |_, window, cx| {
            opt_entity.update(cx, |this, cx| {
                this.ui.dropdown_open = None;
                match choice {
                    DefaultExtensionPreset::Md => {
                        this.ui.custom_ext_editing = false;
                        this.file.default_extension = "md".into();
                        this.ext_field.update(cx, |f, cx| f.set("md", cx));
                        cx.emit(SettingsEvent::FileChanged(this.file.clone()));
                    }
                    DefaultExtensionPreset::Markdown => {
                        this.ui.custom_ext_editing = false;
                        this.file.default_extension = "markdown".into();
                        this.ext_field.update(cx, |f, cx| f.set("markdown", cx));
                        cx.emit(SettingsEvent::FileChanged(this.file.clone()));
                    }
                    DefaultExtensionPreset::Text => {
                        this.ui.custom_ext_editing = false;
                        this.file.default_extension = "text".into();
                        this.ext_field.update(cx, |f, cx| f.set("text", cx));
                        cx.emit(SettingsEvent::FileChanged(this.file.clone()));
                    }
                    DefaultExtensionPreset::Custom => {
                        this.ui.custom_ext_editing = true;
                        let current = this.file.effective_extension().to_owned();
                        this.ext_field.update(cx, |f, cx| {
                            f.set(&current, cx);
                            f.select_all(cx);
                        });
                        this.ext_field.read(cx).focus().focus(window);
                    }
                }
                cx.notify();
            });
        })
    });

    let ext_toggle = entity.clone();
    let ext_current_label = if show_custom_ext {
        format!("自定义 (.{})", view.file.effective_extension())
    } else {
        default_ext_label(preset).to_owned()
    };
    let ext_row = SelectRow::new(
        "默认文件类型",
        "default-ext-trigger",
        "default-ext-dropdown",
        ext_current_label,
        view.ui.dropdown_open == Some(SettingsDropdown::DefaultExt),
        move |_, _, cx| {
            ext_toggle.update(cx, |this, cx| {
                this.commit_custom_extension(cx);
                this.ui.dropdown_open = (this.ui.dropdown_open
                    != Some(SettingsDropdown::DefaultExt))
                .then_some(SettingsDropdown::DefaultExt);
                cx.notify();
            });
        },
    )
    .label_width(116.)
    .options(ext_options);

    let mut outline_ext_card = SettingCard::new()
        .heading("大纲与默认文件类型")
        .child(outline_switch)
        .child(Divider::horizontal().mx(8.))
        .child(ext_row);

    if show_custom_ext {
        let submit_entity = entity.clone();
        let cancel_entity = entity.clone();
        let ext_input = bind_submit_cancel(
            div()
                .flex_1()
                .min_w(px(0.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(view.ext_field.clone()),
            move |_, cx| {
                submit_entity.update(cx, |this, cx| this.commit_custom_extension(cx));
            },
            move |_, cx| {
                cancel_entity.update(cx, |this, cx| {
                    let current = this.file.effective_extension().to_owned();
                    this.ext_field.update(cx, |f, cx| f.set(&current, cx));
                    cx.notify();
                });
            },
        );
        let supported_list = SUPPORTED_EXTENSIONS.join(", ");
        outline_ext_card = outline_ext_card.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .px(px(12.))
                .pb(px(12.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            div()
                                .w(px(116.))
                                .flex_shrink_0()
                                .text_size(px(12.5))
                                .text_color(theme.text.secondary)
                                .child("请输入扩展名："),
                        )
                        .child(ext_input),
                )
                .child(
                    div()
                        .pl(px(128.))
                        .text_size(px(11.5))
                        .line_height(px(17.))
                        .text_color(theme.text.muted)
                        .child(format!(
                            "按 Enter 或移出焦点自动规范化。全部支持扩展名：{supported_list}"
                        )),
                ),
        );
    }

    // 3. 保存 & 恢复卡片
    let auto_save = view.file.auto_save;
    let auto_save_on_switch = view.file.auto_save_on_switch;
    let auto_save_entity = entity.clone();
    let auto_save_switch = SwitchRow::new(
        "auto-save-switch",
        "自动保存",
        "对已绑定磁盘路径且无外部冲突的文档，停止编辑 1.5 秒后静默写盘，绝不覆盖外部修改。",
        view.ui.switch_progress("auto-save-switch", auto_save),
        move |_, _, cx| {
            auto_save_entity.update(cx, |this, cx| {
                this.ui
                    .set_switch("auto-save-switch", auto_save, Instant::now(), false);
                this.file.auto_save = !this.file.auto_save;
                cx.emit(SettingsEvent::FileChanged(this.file.clone()));
                cx.notify();
            });
        },
    );

    let switch_save_entity = entity.clone();
    let switch_save_progress = if auto_save {
        1.0
    } else {
        view.ui
            .switch_progress("auto-save-on-switch", auto_save_on_switch)
    };
    let auto_save_switch_row = SwitchRow::new(
        "auto-save-on-switch",
        "切换文件时自动保存对上个文件的更改",
        "开启「自动保存」时自动联动启用此项；未命名或外部冲突文档切换时仍会弹窗确认。",
        switch_save_progress,
        move |_, _, cx| {
            switch_save_entity.update(cx, |this, cx| {
                if this.file.auto_save {
                    return;
                }
                this.ui.set_switch(
                    "auto-save-on-switch",
                    auto_save_on_switch,
                    Instant::now(),
                    false,
                );
                this.file.auto_save_on_switch = !this.file.auto_save_on_switch;
                cx.emit(SettingsEvent::FileChanged(this.file.clone()));
                cx.notify();
            });
        },
    )
    .disabled(auto_save);

    let drafts_entity = entity.clone();
    let recover_row = ActionRow::new(
        "open-drafts-folder",
        "恢复未保存的草稿",
        "自动保存多窗口恢复元数据与可读草稿归档（最多保留 30 份）。",
        "打开草稿目录",
        move |_, _, cx| {
            drafts_entity.update(cx, |_, cx| {
                cx.emit(SettingsEvent::OpenDraftsFolder);
            });
        },
    );

    let save_card = SettingCard::new()
        .heading("保存 & 恢复")
        .child(auto_save_switch)
        .child(Divider::horizontal().mx(8.))
        .child(auto_save_switch_row)
        .child(Divider::horizontal().mx(8.))
        .child(recover_row);

    // 4. 最近使用的目录卡片
    let remember_recent = view.file.remember_recent;
    let remember_entity = entity.clone();
    let remember_switch = SwitchRow::new(
        "remember-recent-switch",
        "记录历史文件和文件夹",
        "关闭后不再新增最近文件（最多保留 8 条）与最近文件夹记录。",
        view.ui
            .switch_progress("remember-recent-switch", remember_recent),
        move |_, _, cx| {
            remember_entity.update(cx, |this, cx| {
                this.ui.set_switch(
                    "remember-recent-switch",
                    remember_recent,
                    Instant::now(),
                    false,
                );
                this.file.remember_recent = !this.file.remember_recent;
                cx.emit(SettingsEvent::FileChanged(this.file.clone()));
                cx.notify();
            });
        },
    );

    let clear_entity = entity.clone();
    let clear_history_row = ActionRow::new(
        "clear-history-action",
        "清除历史文件记录",
        "清空最近打开的文件与目录，并可选择是否一并移除固定的文件夹。",
        "清除历史记录",
        move |_, _, cx| {
            clear_entity.update(cx, |_, cx| {
                cx.emit(SettingsEvent::RequestClearHistory);
            });
        },
    )
    .disabled(!view.has_history);

    let recent_card = SettingCard::new()
        .heading("最近使用的目录")
        .child(remember_switch)
        .child(Divider::horizontal().mx(8.))
        .child(clear_history_row);

    // 5. 当拖入文件 / 文件夹至窗口时卡片
    let drop_folder = view.file.drop_folder_action;
    let drop_folder_options = [
        (DropFolderAction::OpenInApp, "在 Pumice 中打开"),
        (DropFolderAction::InsertFolderLink, "插入文件夹链接"),
    ]
    .into_iter()
    .map(|(action, label)| {
        let opt_entity = entity.clone();
        DropdownOption::new(label, drop_folder == action, move |_, _, cx| {
            opt_entity.update(cx, |this, cx| {
                this.file.drop_folder_action = action;
                this.ui.dropdown_open = None;
                cx.emit(SettingsEvent::FileChanged(this.file.clone()));
                cx.notify();
            });
        })
    });
    let drop_folder_toggle = entity.clone();
    let drop_folder_row = SelectRow::new(
        "当拖入文件夹时",
        "drop-folder-trigger",
        "drop-folder-dropdown",
        drop_folder_label(drop_folder),
        view.ui.dropdown_open == Some(SettingsDropdown::DropFolder),
        move |_, _, cx| {
            drop_folder_toggle.update(cx, |this, cx| {
                this.commit_custom_extension(cx);
                this.ui.dropdown_open = (this.ui.dropdown_open
                    != Some(SettingsDropdown::DropFolder))
                .then_some(SettingsDropdown::DropFolder);
                cx.notify();
            });
        },
    )
    .label_width(176.)
    .options(drop_folder_options);

    let drop_md = view.file.drop_markdown_action;
    let drop_md_options = [
        (DropMarkdownAction::OpenInApp, "在 Pumice 中打开"),
        (DropMarkdownAction::InsertFileLink, "插入文件链接"),
    ]
    .into_iter()
    .map(|(action, label)| {
        let opt_entity = entity.clone();
        DropdownOption::new(label, drop_md == action, move |_, _, cx| {
            opt_entity.update(cx, |this, cx| {
                this.file.drop_markdown_action = action;
                this.ui.dropdown_open = None;
                cx.emit(SettingsEvent::FileChanged(this.file.clone()));
                cx.notify();
            });
        })
    });
    let drop_md_toggle = entity.clone();
    let drop_md_row = SelectRow::new(
        "当拖入 Markdown 文件时",
        "drop-md-trigger",
        "drop-md-dropdown",
        drop_markdown_label(drop_md),
        view.ui.dropdown_open == Some(SettingsDropdown::DropMarkdown),
        move |_, _, cx| {
            drop_md_toggle.update(cx, |this, cx| {
                this.commit_custom_extension(cx);
                this.ui.dropdown_open = (this.ui.dropdown_open
                    != Some(SettingsDropdown::DropMarkdown))
                .then_some(SettingsDropdown::DropMarkdown);
                cx.notify();
            });
        },
    )
    .label_width(176.)
    .options(drop_md_options);

    let drop_other = view.file.drop_other_action;
    let drop_other_options = [
        (DropOtherAction::InsertMediaOrLink, "插入图片或文件链接"),
        (DropOtherAction::InsertFileLink, "插入文件链接"),
    ]
    .into_iter()
    .map(|(action, label)| {
        let opt_entity = entity.clone();
        DropdownOption::new(label, drop_other == action, move |_, _, cx| {
            opt_entity.update(cx, |this, cx| {
                this.file.drop_other_action = action;
                this.ui.dropdown_open = None;
                cx.emit(SettingsEvent::FileChanged(this.file.clone()));
                cx.notify();
            });
        })
    });
    let drop_other_toggle = entity.clone();
    let drop_other_row = SelectRow::new(
        "当拖入图片 / 其他文件时",
        "drop-other-trigger",
        "drop-other-dropdown",
        drop_other_label(drop_other),
        view.ui.dropdown_open == Some(SettingsDropdown::DropOther),
        move |_, _, cx| {
            drop_other_toggle.update(cx, |this, cx| {
                this.commit_custom_extension(cx);
                this.ui.dropdown_open = (this.ui.dropdown_open
                    != Some(SettingsDropdown::DropOther))
                .then_some(SettingsDropdown::DropOther);
                cx.notify();
            });
        },
    )
    .label_width(176.)
    .options(drop_other_options);

    let drop_card = SettingCard::new()
        .heading("当拖入文件 / 文件夹至窗口时")
        .child(drop_folder_row)
        .child(Divider::horizontal().mx(8.))
        .child(drop_md_row)
        .child(Divider::horizontal().mx(8.))
        .child(drop_other_row);

    // 6. 文件树 / 文件库过滤卡片（保留既有全部能力）
    let show_hidden = view.sidebar.show_hidden_files;
    let tree_mode = view.sidebar.tree_filter_mode;
    let lib_mode = view.sidebar.library_filter_mode;

    let hidden_entity = entity.clone();
    let hidden_switch = SwitchRow::new(
        "show-hidden-switch",
        "显示隐藏的文件夹 / 文件",
        "包含名称以 \".\" 开头或带有 Windows 隐藏属性的项目。",
        view.ui.switch_progress("show-hidden-switch", show_hidden),
        move |_, _, cx| {
            hidden_entity.update(cx, |this, cx| {
                this.ui
                    .set_switch("show-hidden-switch", show_hidden, Instant::now(), false);
                this.sidebar.show_hidden_files = !this.sidebar.show_hidden_files;
                cx.emit(SettingsEvent::SidebarChanged(this.sidebar.clone()));
                cx.notify();
            });
        },
    );

    let tree_options = [
        (
            TreeFilterMode::Supported,
            "支持的文件（Markdown 和纯文本）",
        ),
        (TreeFilterMode::Custom, "自定义"),
        (TreeFilterMode::All, "所有文件"),
    ]
    .into_iter()
    .map(|(mode, label)| {
        let opt_entity = entity.clone();
        DropdownOption::new(label, tree_mode == mode, move |_, _, cx| {
            opt_entity.update(cx, |this, cx| {
                this.sidebar.tree_filter_mode = mode;
                this.ui.dropdown_open = None;
                cx.emit(SettingsEvent::SidebarChanged(this.sidebar.clone()));
                cx.notify();
            });
        })
    });

    let tree_toggle_entity = entity.clone();
    let mut tree_row = SelectRow::new(
        "文件树",
        "filter-trigger-tree",
        "tree-filter-dropdown",
        tree_filter_label(tree_mode),
        view.ui.dropdown_open == Some(SettingsDropdown::TreeFilter),
        move |_, _, cx| {
            tree_toggle_entity.update(cx, |this, cx| {
                this.commit_custom_extension(cx);
                this.ui.dropdown_open = (this.ui.dropdown_open
                    != Some(SettingsDropdown::TreeFilter))
                .then_some(SettingsDropdown::TreeFilter);
                cx.notify();
            });
        },
    )
    .options(tree_options);
    if tree_mode == TreeFilterMode::Custom {
        let cfg_entity = entity.clone();
        tree_row = tree_row.trailing_action("filter-cfg-tree", "配置…", move |_, window, cx| {
            cfg_entity.update(cx, |this, cx| {
                this.open_glob_modal(FilterTarget::Tree, window, cx);
            });
        });
    }

    let lib_options = [
        (
            LibraryFilterMode::Supported,
            "支持的文件（Markdown 和纯文本）",
        ),
        (LibraryFilterMode::Custom, "自定义"),
    ]
    .into_iter()
    .map(|(mode, label)| {
        let opt_entity = entity.clone();
        DropdownOption::new(label, lib_mode == mode, move |_, _, cx| {
            opt_entity.update(cx, |this, cx| {
                this.sidebar.library_filter_mode = mode;
                this.ui.dropdown_open = None;
                cx.emit(SettingsEvent::SidebarChanged(this.sidebar.clone()));
                cx.notify();
            });
        })
    });

    let lib_toggle_entity = entity.clone();
    let mut lib_row = SelectRow::new(
        "文件库",
        "filter-trigger-library",
        "lib-filter-dropdown",
        library_filter_label(lib_mode),
        view.ui.dropdown_open == Some(SettingsDropdown::LibraryFilter),
        move |_, _, cx| {
            lib_toggle_entity.update(cx, |this, cx| {
                this.commit_custom_extension(cx);
                this.ui.dropdown_open = (this.ui.dropdown_open
                    != Some(SettingsDropdown::LibraryFilter))
                .then_some(SettingsDropdown::LibraryFilter);
                cx.notify();
            });
        },
    )
    .options(lib_options);
    if lib_mode == LibraryFilterMode::Custom {
        let cfg_entity = entity;
        lib_row = lib_row.trailing_action("filter-cfg-library", "配置…", move |_, window, cx| {
            cfg_entity.update(cx, |this, cx| {
                this.open_glob_modal(FilterTarget::Library, window, cx);
            });
        });
    }

    let filter_card = SettingCard::new()
        .heading("文件树 / 文件库")
        .child(hidden_switch)
        .child(Divider::horizontal().mx(8.))
        .child(tree_row)
        .child(Divider::horizontal().mx(8.))
        .child(lib_row);

    SettingPage::new()
        .title("文件")
        .intro("管理启动恢复、默认扩展名、自动保存与草稿、最近历史、窗口拖放及侧栏文件过滤。")
        .section(startup_card)
        .section(outline_ext_card)
        .section(save_card)
        .section(recent_card)
        .section(drop_card)
        .section(filter_card)
        .into_any_element()
}

fn startup_action_label(action: StartupAction) -> &'static str {
    match action {
        StartupAction::NewFile => "打开新文件",
        StartupAction::RestoreLastFolders => "重新打开上次使用的目录",
        StartupAction::RestoreLastFilesAndFolders => "重新打开上次使用的文件和目录",
        StartupAction::OpenCustomFolder => "打开指定目录",
    }
}

fn default_ext_label(preset: DefaultExtensionPreset) -> &'static str {
    match preset {
        DefaultExtensionPreset::Md => "Markdown (.md)",
        DefaultExtensionPreset::Markdown => "Markdown (.markdown)",
        DefaultExtensionPreset::Text => "Text File (.text)",
        DefaultExtensionPreset::Custom => "自定义",
    }
}

fn drop_folder_label(action: DropFolderAction) -> &'static str {
    match action {
        DropFolderAction::OpenInApp => "在 Pumice 中打开",
        DropFolderAction::InsertFolderLink => "插入文件夹链接",
    }
}

fn drop_markdown_label(action: DropMarkdownAction) -> &'static str {
    match action {
        DropMarkdownAction::OpenInApp => "在 Pumice 中打开",
        DropMarkdownAction::InsertFileLink => "插入文件链接",
    }
}

fn drop_other_label(action: DropOtherAction) -> &'static str {
    match action {
        DropOtherAction::InsertMediaOrLink => "插入图片或文件链接",
        DropOtherAction::InsertFileLink => "插入文件链接",
    }
}

fn tree_filter_label(mode: TreeFilterMode) -> &'static str {
    match mode {
        TreeFilterMode::Supported => "支持的文件（Markdown 和纯文本）",
        TreeFilterMode::Custom => "自定义",
        TreeFilterMode::All => "所有文件",
    }
}

fn library_filter_label(mode: LibraryFilterMode) -> &'static str {
    match mode {
        LibraryFilterMode::Supported => "支持的文件（Markdown 和纯文本）",
        LibraryFilterMode::Custom => "自定义",
    }
}
