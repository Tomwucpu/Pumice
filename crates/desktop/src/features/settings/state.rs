//! 设置页局部交互与开关动画状态。

use std::{
    collections::{HashMap, hash_map::Entry},
    time::Instant,
};

use gpui::Entity;

use crate::ui::{
    Field, SmoothScrollHandle,
    anim::{self, Tween},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingsSection {
    #[default]
    Appearance,
    File,
    Image,
    Markdown,
}

impl SettingsSection {
    pub const ALL: [Self; 4] = [Self::Appearance, Self::File, Self::Image, Self::Markdown];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Appearance => "外观",
            Self::File => "文件",
            Self::Image => "图像",
            Self::Markdown => "Markdown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterTarget {
    Tree,
    Library,
}

/// 设置页内所有下拉菜单的互斥标识，确保同一时刻最多展开一个浮层。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsDropdown {
    Appearance,
    Zoom,
    ReadingSpeedPresets,
    Startup,
    DefaultExt,
    DropFolder,
    DropMarkdown,
    DropOther,
    TreeFilter,
    LibraryFilter,
    ImageMode,
}

pub struct GlobModalState {
    pub target: FilterTarget,
    pub fields: Vec<Entity<Field>>,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct SettingsUiState {
    pub active_section: SettingsSection,
    pub dropdown_open: Option<SettingsDropdown>,
    pub custom_ext_editing: bool,
    pub glob_modal: Option<GlobModalState>,
    pub picking_startup_folder: bool,
    pub picking_image_folder: bool,
    pub last_search_version: u64,
    pub scroll: SmoothScrollHandle,
    pub glob_scroll: SmoothScrollHandle,
    /// 开关的缓动进度；随 SettingsView 存活，切分组与重开设置页都不重置。
    switch_tweens: HashMap<&'static str, Tween>,
}

impl SettingsUiState {
    /// 读取当前进度；没有记录时直接落位到目标值，避免首次渲染回放动画。
    pub fn switch_progress(&self, id: &'static str, on: bool) -> f32 {
        self.switch_tweens
            .get(id)
            .map_or(if on { 1. } else { 0. }, Tween::value)
    }

    pub fn set_switch(&mut self, id: &'static str, on: bool, now: Instant, instant: bool) {
        let target = if on { 0. } else { 1. };
        match self.switch_tweens.entry(id) {
            Entry::Occupied(mut entry) => entry.get_mut().set_target(target, now, instant),
            Entry::Vacant(entry) => {
                let mut tween = Tween::settled(if on { 1. } else { 0. }, anim::HOVER);
                tween.set_target(target, now, instant);
                entry.insert(tween);
            }
        }
    }

    /// 跨窗口配置同步时清空缓存缓动，避免开关停留在旧窗口的中间态。
    pub fn reset_switches(&mut self) {
        self.switch_tweens.clear();
    }

    /// 推进全部开关缓动，返回是否仍有动画在跑。
    pub fn advance_switches(&mut self, now: Instant) -> bool {
        let mut running = false;
        for tween in self.switch_tweens.values_mut() {
            running |= tween.advance(now);
        }
        running
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn switch_first_render_settles_without_animation() {
        let mut ui = SettingsUiState::default();
        assert_eq!(ui.switch_progress("x", false), 0.);
        assert_eq!(ui.switch_progress("x", true), 1.);
        assert!(!ui.advance_switches(Instant::now()));
        assert_eq!(ui.switch_progress("x", true), 1.);
    }

    #[test]
    fn switch_toggles_and_reverses_from_current_progress() {
        let mut ui = SettingsUiState::default();
        let t0 = Instant::now();

        ui.set_switch("x", false, t0, false);
        assert_eq!(ui.switch_progress("x", false), 0.);
        assert!(ui.advance_switches(t0 + Duration::from_millis(80)));
        let opening = ui.switch_progress("x", false);
        assert!(opening > 0. && opening < 1.);
        assert!(!ui.advance_switches(t0 + Duration::from_millis(200)));
        assert_eq!(ui.switch_progress("x", false), 1.);

        ui.set_switch("x", true, t0 + Duration::from_millis(210), false);
        assert_eq!(ui.switch_progress("x", true), 1.);
        assert!(ui.advance_switches(t0 + Duration::from_millis(290)));
        let closing = ui.switch_progress("x", true);
        assert!(closing > 0. && closing < 1.);
        assert!(!ui.advance_switches(t0 + Duration::from_millis(420)));
        assert_eq!(ui.switch_progress("x", true), 0.);
    }
}
