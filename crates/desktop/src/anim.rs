use std::time::Duration;

use gpui::{Animation, ease_out_quint};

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

/// 统一使用缓出曲线，避免回弹带来的廉价感。
pub fn eased(duration: Duration) -> Animation {
    Animation::new(duration).with_easing(ease_out_quint())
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
