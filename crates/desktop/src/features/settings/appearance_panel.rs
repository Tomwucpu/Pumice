//! 外观主题设置项渲染（支持跟随系统、浅色与深色实时切换）。

use gpui::{AnyElement, Context, IntoElement};
use pumice_storage::Appearance;

use super::{SettingsEvent, SettingsView, state::SettingsDropdown};
use crate::ui::{DropdownOption, SelectRow};

pub(super) fn render_theme_appearance(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let current = view.appearance;
    let entity = cx.entity();

    let options = [
        (Appearance::System, "跟随系统"),
        (Appearance::Light, "浅色"),
        (Appearance::Dark, "深色"),
    ]
    .into_iter()
    .map(|(choice, label)| {
        let opt_entity = entity.clone();
        DropdownOption::new(label, current == choice, move |_, _, cx| {
            opt_entity.update(cx, |this, cx| {
                this.appearance = choice;
                this.ui.dropdown_open = None;
                cx.emit(SettingsEvent::AppearanceChanged(choice));
                cx.notify();
            });
        })
    });

    let toggle_entity = entity.clone();
    SelectRow::new(
        "主题模式",
        "appearance-mode-trigger",
        "appearance-mode-dropdown",
        appearance_label(current),
        view.ui.dropdown_open == Some(SettingsDropdown::Appearance),
        move |_, _, cx| {
            toggle_entity.update(cx, |this, cx| {
                this.commit_pending_inputs_silent(cx);
                this.ui.dropdown_open = (this.ui.dropdown_open
                    != Some(SettingsDropdown::Appearance))
                .then_some(SettingsDropdown::Appearance);
                cx.notify();
            });
        },
    )
    .detail("选择跟随系统外观，或手动固定为浅色、深色主题")
    .options(options)
    .into_any_element()
}

fn appearance_label(appearance: Appearance) -> &'static str {
    match appearance {
        Appearance::System => "跟随系统",
        Appearance::Light => "浅色",
        Appearance::Dark => "深色",
    }
}
