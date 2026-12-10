use std::time::Duration;

use gpui::{Animation, ease_in_out, ease_out_quint};

/// 悬停与激活的过渡时长。
pub const HOVER: Duration = Duration::from_millis(160);
/// 浮层出入（查找条、命令面板、设置页、Toast）。
pub const OVERLAY: Duration = Duration::from_millis(200);
/// 设置页整体位移比淡入略慢，保持"抬起"感。
pub const PAGE: Duration = Duration::from_millis(220);
/// 分段控件滑块位移。
pub const THUMB: Duration = Duration::from_millis(240);
/// 侧栏展开与收起。
pub const SIDEBAR: Duration = Duration::from_millis(280);
/// 大纲分组折叠。
pub const FOLD: Duration = Duration::from_millis(220);
/// 任务勾选框缩放。
pub const CHECK: Duration = Duration::from_millis(180);
/// 表格悬浮工具栏出入。
pub const TOOLBAR: Duration = Duration::from_millis(160);
/// 表格行列拖拽让位与松手归位。
pub const REORDER: Duration = Duration::from_millis(200);
/// 保存状态点呼吸周期。
pub const PULSE: Duration = Duration::from_secs(1);
/// 侧栏底栏收起：比悬停略长，让向下滑出与淡出清晰可感知。
pub const FOOTER_HIDE: Duration = Duration::from_millis(220);

/// 统一使用缓出曲线，避免回弹带来的廉价感。
pub fn eased(duration: Duration) -> Animation {
    Animation::new(duration).with_easing(ease_out_quint())
}

/// 底栏收起专用动画：平缓进出，避免五次缓出把位移压缩到前几十毫秒。
pub fn footer_hide() -> Animation {
    Animation::new(FOOTER_HIDE).with_easing(ease_in_out)
}

/// 与 `gpui::ease_out_quint` 相同的五次缓出采样，用于自管插值状态。
pub fn ease_out(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(5)
}

/// 循环呼吸：用于保存状态点。
pub fn pulse() -> Animation {
    eased(PULSE)
        .repeat()
        .with_easing(gpui::pulsating_between(0.35, 1.0))
}

/// 线性插值。
pub fn lerp(from: f32, to: f32, delta: f32) -> f32 {
    from + (to - from) * delta
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::settings_ui::SettingsUiState;

    #[test]
    fn switch_first_render_settles_without_animation() {
        let mut ui = SettingsUiState::default();
        assert_eq!(ui.switch_progress("x", false), 0.);
        assert_eq!(ui.switch_progress("x", true), 1.);
        // 没有记录时不创建 tween，也就没有需要推进的动画。
        assert!(!ui.advance_switches(Instant::now()));
        assert_eq!(ui.switch_progress("x", true), 1.);
    }

    #[test]
    fn switch_toggles_and_reverses_from_current_progress() {
        let mut ui = SettingsUiState::default();
        let t0 = Instant::now();

        // 传入点击前的状态（关），目标取反为开；进度从关开始，不会先跳到开。
        ui.set_switch("x", false, t0, false);
        assert_eq!(ui.switch_progress("x", false), 0.);
        assert!(ui.advance_switches(t0 + Duration::from_millis(80)));
        let opening = ui.switch_progress("x", false);
        assert!(opening > 0. && opening < 1.);
        assert!(!ui.advance_switches(t0 + Duration::from_millis(200)));
        assert_eq!(ui.switch_progress("x", false), 1.);

        // 中途反向必须从当前值继续，而不是重新从关闭态起步。
        ui.set_switch("x", true, t0 + Duration::from_millis(210), false);
        assert_eq!(ui.switch_progress("x", true), 1.);
        assert!(ui.advance_switches(t0 + Duration::from_millis(290)));
        let closing = ui.switch_progress("x", true);
        assert!(closing > 0. && closing < 1.);
        assert!(!ui.advance_switches(t0 + Duration::from_millis(420)));
        assert_eq!(ui.switch_progress("x", true), 0.);
    }

    #[test]
    fn footer_hide_easing_spreads_movement_across_duration() {
        // GPUI 在把 delta 交给动画闭包前已经应用 easing；五次缓出在前 25% 就推进
        // 约 0.76，收起会肉眼近乎瞬间完成。收起缓动必须明显平缓。
        let hide = (footer_hide().easing)(0.25);
        let enter = (eased(HOVER).easing)(0.25);
        assert!(hide < enter * 0.5, "hide={hide}, enter={enter}");
        assert!(hide > 0.05, "hide={hide}");
    }
}

