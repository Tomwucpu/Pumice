//! 文件与过滤设置面板（复用 `SettingPage` / `SettingCard` / `SwitchRow` / `SelectRow`）。

use std::time::Instant;

use gpui::{AnyElement, Context, IntoElement};
use pumice_storage::{LibraryFilterMode, TreeFilterMode};

use super::{SettingsEvent, SettingsView, state::FilterTarget};
use crate::ui::{Divider, DropdownOption, SelectRow, SettingCard, SettingPage, SwitchRow};

pub(super) fn render_file_panel(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let show_hidden = view.sidebar.show_hidden_files;
    let tree_mode = view.sidebar.tree_filter_mode;
    let lib_mode = view.sidebar.library_filter_mode;
    let entity = cx.entity();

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
        view.ui.dropdown_open == Some(FilterTarget::Tree),
        move |_, _, cx| {
            tree_toggle_entity.update(cx, |this, cx| {
                this.ui.dropdown_open =
                    (this.ui.dropdown_open != Some(FilterTarget::Tree)).then_some(FilterTarget::Tree);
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
        view.ui.dropdown_open == Some(FilterTarget::Library),
        move |_, _, cx| {
            lib_toggle_entity.update(cx, |this, cx| {
                this.ui.dropdown_open = (this.ui.dropdown_open != Some(FilterTarget::Library))
                    .then_some(FilterTarget::Library);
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
        .child(hidden_switch)
        .child(Divider::horizontal().mx(8.))
        .child(tree_row)
        .child(Divider::horizontal().mx(8.))
        .child(lib_row);

    SettingPage::new()
        .title("文件树 / 文件库")
        .intro("选择文件树和文件库中显示哪些文件。")
        .section(filter_card)
        .into_any_element()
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
