//! 设置页局部交互与开关动画状态。

use std::{
    cell::RefCell,
    collections::{HashMap, hash_map::Entry},
    rc::Rc,
    time::Instant,
};

use gpui::{Entity, Pixels, Point};
use pumice_storage::ShortcutCommandId;

use crate::ui::{
    Field, SmoothScrollHandle,
    anim::{self, Tween},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingsSection {
    #[default]
    Appearance,
    File,
    Editor,
    Image,
    Markdown,
    Shortcuts,
}

impl SettingsSection {
    pub const ALL: [Self; 6] = [
        Self::Appearance,
        Self::File,
        Self::Editor,
        Self::Image,
        Self::Markdown,
        Self::Shortcuts,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Appearance => "外观",
            Self::File => "文件",
            Self::Editor => "编辑器",
            Self::Image => "图像",
            Self::Markdown => "Markdown",
            Self::Shortcuts => "快捷键",
        }
    }
}

/// 单行快捷键行内编辑态（统一管理已有键位草稿与新录制按键，保存时一次性提交）。
#[derive(Clone, Debug)]
pub struct ShortcutRecordState {
    pub command: ShortcutCommandId,
    /// 当前草稿中保留的已有规范键位（点击芯片上的 `×` 即从草稿移除）。
    pub draft_keys: Vec<String>,
    /// 在「按下快捷键」录制槽中录到的待追加规范键位。
    pub candidate: Option<String>,
    /// 若候选键与另一条命令冲突，记录冲突占用命令。
    pub conflict_owner: Option<ShortcutCommandId>,
    /// 行内错误提示（非法按键、保留键或草稿内重复）。
    pub error: Option<String>,
    /// 仅按住修饰键时的实时预览文本（例如 `"Ctrl + Shift + …"`）。
    pub modifiers_preview: Option<String>,
}

/// 快捷键行内编辑区的双向展开/收起补间条目（收起期间保留最后快照，避免高度骤降跳变）。
#[derive(Clone, Debug)]
pub struct ShortcutEditRevealEntry {
    pub tween: Tween,
    pub snapshot: ShortcutRecordState,
}

/// 快捷键行内编辑区展开/收起状态机（复用 `anim::FOLD` 220ms `ease_out_quint`，支持中断与跨行并发）。
#[derive(Clone, Debug, Default)]
pub struct ShortcutEditAnimator {
    entries: HashMap<ShortcutCommandId, ShortcutEditRevealEntry>,
    /// 经由 `canvas` prepaint 回写的编辑区自然高度，使用内部可变性避免渲染阶段重入实体更新。
    measured_heights: Rc<RefCell<HashMap<ShortcutCommandId, f32>>>,
}

impl ShortcutEditAnimator {
    /// 将当前激活的编辑状态同步到展开/收起补间。
    pub fn sync_active(&mut self, active: Option<&ShortcutRecordState>, now: Instant) {
        let active_cmd = active.map(|rec| rec.command);
        for (&cmd, entry) in &mut self.entries {
            if active_cmd == Some(cmd) {
                if let Some(rec) = active {
                    entry.snapshot = rec.clone();
                }
                entry.tween.set_target(1.0, now, false);
            } else {
                entry.tween.set_target(0.0, now, false);
            }
        }
        if let Some(rec) = active
            && !self.entries.contains_key(&rec.command)
        {
            let mut tween = Tween::settled(0.0, anim::FOLD);
            tween.set_target(1.0, now, false);
            self.entries.insert(
                rec.command,
                ShortcutEditRevealEntry {
                    tween,
                    snapshot: rec.clone(),
                },
            );
        }
    }

    /// 推进所有运行中的展开/收起补间并清理已完全收起的条目。
    pub fn advance(&mut self, now: Instant) -> bool {
        let mut running = false;
        for entry in self.entries.values_mut() {
            running |= entry.tween.advance(now);
        }
        self.entries.retain(|_, entry| !entry.tween.is_idle_zero());
        running
    }

    /// 立即清空所有展开/收起状态（切分组、全量同步或失焦强退时调用）。
    pub fn clear(&mut self) {
        self.entries.clear();
        self.measured_heights.borrow_mut().clear();
    }

    /// 读取指定命令的编辑区动画条目（展开中、已展开或收起中均有值）。
    pub fn entry(&self, command: ShortcutCommandId) -> Option<&ShortcutEditRevealEntry> {
        self.entries.get(&command)
    }

    /// 读取最近一次实测的自然高度。
    pub fn measured_height(&self, command: ShortcutCommandId) -> Option<f32> {
        self.measured_heights.borrow().get(&command).copied()
    }

    /// 供 `canvas` 闭包克隆并回写自然高度。
    pub fn height_sink(&self) -> Rc<RefCell<HashMap<ShortcutCommandId, f32>>> {
        self.measured_heights.clone()
    }
}

/// 快捷键行右键上下文菜单状态。
#[derive(Clone, Debug)]
pub struct ShortcutContextMenuState {
    pub position: Point<Pixels>,
    pub command: ShortcutCommandId,
    pub slot: Option<usize>,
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
    IndentSize,
    TreeFilter,
    LibraryFilter,
    ImageMode,
    MdHeadingStyle,
    MdUlStyle,
    MdOlStyle,
    MdCodeIndentSize,
    MdDefaultCodeLang,
    MdDefaultCodeLangTrigger,
    MdMathAutoNumbering,
    MdMathCopyFormat,
    MdWhitespaceMode,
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
    pub last_shortcut_search_version: u64,
    pub last_code_lang_version: u64,
    pub code_lang_dirty: bool,
    pub shortcut_record: Option<ShortcutRecordState>,
    pub shortcut_key_search_recording: bool,
    pub shortcut_key_search_filter: Option<String>,
    pub shortcut_key_search_preview: Option<String>,
    pub shortcut_context_menu: Option<ShortcutContextMenuState>,
    pub hovered_shortcut: Option<ShortcutCommandId>,
    pub shortcut_edit_reveal: ShortcutEditAnimator,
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

    /// 推进开关与快捷键编辑展开/收起缓动，返回是否仍有动画在跑。
    pub fn advance_animations(&mut self, now: Instant) -> bool {
        let mut running = false;
        for tween in self.switch_tweens.values_mut() {
            running |= tween.advance(now);
        }
        running |= self.shortcut_edit_reveal.advance(now);
        running
    }

    #[cfg(test)]
    pub fn advance_switches(&mut self, now: Instant) -> bool {
        self.advance_animations(now)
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

    #[test]
    fn shortcut_edit_animator_expands_collapses_and_switches_rows() {
        let mut anim = ShortcutEditAnimator::default();
        let t0 = Instant::now();
        let bold = ShortcutRecordState {
            command: ShortcutCommandId::FormatBold,
            draft_keys: vec!["ctrl-b".into()],
            candidate: None,
            conflict_owner: None,
            error: None,
            modifiers_preview: None,
        };
        let save = ShortcutRecordState {
            command: ShortcutCommandId::FileSave,
            draft_keys: vec!["ctrl-s".into()],
            candidate: None,
            conflict_owner: None,
            error: None,
            modifiers_preview: None,
        };

        // 展开粗体编辑区。
        anim.sync_active(Some(&bold), t0);
        assert!(anim.advance(t0 + Duration::from_millis(100)));
        let mid_open = anim.entry(ShortcutCommandId::FormatBold).unwrap().tween.value();
        assert!(mid_open > 0. && mid_open < 1.);
        assert!(!anim.advance(t0 + Duration::from_millis(260)));
        assert_eq!(
            anim.entry(ShortcutCommandId::FormatBold).unwrap().tween.value(),
            1.
        );

        // 切换至保存行：粗体收起、保存展开并发执行。
        let t1 = t0 + Duration::from_millis(300);
        anim.sync_active(Some(&save), t1);
        assert!(anim.advance(t1 + Duration::from_millis(90)));
        let bold_closing = anim.entry(ShortcutCommandId::FormatBold).unwrap().tween.value();
        let save_opening = anim.entry(ShortcutCommandId::FileSave).unwrap().tween.value();
        assert!(bold_closing > 0. && bold_closing < 1.);
        assert!(save_opening > 0. && save_opening < 1.);

        // 收敛后旧行被自动回收，新行保持展开。
        assert!(!anim.advance(t1 + Duration::from_millis(260)));
        assert!(anim.entry(ShortcutCommandId::FormatBold).is_none());
        assert_eq!(
            anim.entry(ShortcutCommandId::FileSave).unwrap().tween.value(),
            1.
        );

        // 取消后平滑收起并清理。
        let t2 = t1 + Duration::from_millis(300);
        anim.sync_active(None, t2);
        assert!(anim.advance(t2 + Duration::from_millis(90)));
        assert!(anim.entry(ShortcutCommandId::FileSave).is_some());
        assert!(!anim.advance(t2 + Duration::from_millis(260)));
        assert!(anim.entry(ShortcutCommandId::FileSave).is_none());
    }
}
