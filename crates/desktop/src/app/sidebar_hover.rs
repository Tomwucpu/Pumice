//! 侧边栏收起时的左侧边缘悬停浮层展开状态机（含纯决策函数供单元测试）。

use gpui::Task;

/// 左侧边缘悬停触发热区宽度（逻辑像素，避开非最大化窗口的 Windows 系统调宽边缘）。
pub const SIDEBAR_HOVER_TRIGGER_W: f32 = 14.0;
/// 鼠标停靠左侧边缘后展开浮层的防误触延迟（毫秒）。
pub const SIDEBAR_HOVER_OPEN_MS: u64 = 80;
/// 鼠标移出悬浮侧边栏后自动收起的宽限延迟（毫秒）。
pub const SIDEBAR_HOVER_CLOSE_MS: u64 = 260;
/// 点击浮层外收起时，右边缘留出的拖拽调宽容差（逻辑像素）。
pub const SIDEBAR_HOVER_CLICK_SLOP: f32 = 4.0;

#[derive(Clone, Copy, Debug)]
pub struct HoverEvalInput {
    pub enabled: bool,
    pub sidebar_docked: bool,
    pub floating: bool,
    pub blocked_by_overlay: bool,
    pub interaction_locked: bool,
    pub active_drag: bool,
    pub pointer_pressed: bool,
    pub pointer_x: f32,
    pub pointer_y: f32,
    pub titlebar_height: f32,
    pub sidebar_width: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoverAction {
    ScheduleOpen,
    CancelOpen,
    ScheduleClose,
    CancelClose,
    ForceClose,
}

/// 根据当前工作区与指针状态判定悬停浮层侧边栏下一步动作（纯逻辑）。
pub fn decide_hover_action(input: HoverEvalInput) -> HoverAction {
    if !input.enabled || input.sidebar_docked {
        return if input.floating {
            HoverAction::ForceClose
        } else {
            HoverAction::CancelOpen
        };
    }

    if input.blocked_by_overlay {
        if input.floating && !input.interaction_locked {
            return HoverAction::ForceClose;
        }
        return HoverAction::CancelOpen;
    }

    let below_titlebar = input.pointer_y >= input.titlebar_height;

    if !input.floating {
        if !input.pointer_pressed
            && !input.active_drag
            && below_titlebar
            && input.pointer_x >= 0.0
            && input.pointer_x <= SIDEBAR_HOVER_TRIGGER_W
        {
            HoverAction::ScheduleOpen
        } else {
            HoverAction::CancelOpen
        }
    } else if input.interaction_locked
        || input.active_drag
        || (below_titlebar && input.pointer_x >= 0.0 && input.pointer_x <= input.sidebar_width)
    {
        HoverAction::CancelClose
    } else {
        HoverAction::ScheduleClose
    }
}

/// 判定鼠标按下是否落在浮层侧边栏外部，若是则应立即收起浮层（纯逻辑）。
pub fn should_dismiss_on_mouse_down(
    floating: bool,
    interaction_locked: bool,
    pointer_x: f32,
    pointer_y: f32,
    titlebar_height: f32,
    sidebar_width: f32,
) -> bool {
    if !floating || interaction_locked {
        return false;
    }
    let inside_sidebar = pointer_y >= titlebar_height
        && pointer_x >= 0.0
        && pointer_x <= sidebar_width + SIDEBAR_HOVER_CLICK_SLOP;
    !inside_sidebar
}

#[derive(Default)]
pub struct SidebarHoverState {
    pub open_timer: Option<Task<()>>,
    pub close_timer: Option<Task<()>>,
    pub seq: u64,
}

impl SidebarHoverState {
    pub fn cancel_open(&mut self) {
        if self.open_timer.take().is_some() {
            self.seq = self.seq.wrapping_add(1);
        }
    }

    pub fn cancel_close(&mut self) {
        if self.close_timer.take().is_some() {
            self.seq = self.seq.wrapping_add(1);
        }
    }

    pub fn cancel_all(&mut self) {
        let had = self.open_timer.take().is_some() | self.close_timer.take().is_some();
        if had {
            self.seq = self.seq.wrapping_add(1);
        }
    }

    pub fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_input() -> HoverEvalInput {
        HoverEvalInput {
            enabled: true,
            sidebar_docked: false,
            floating: false,
            blocked_by_overlay: false,
            interaction_locked: false,
            active_drag: false,
            pointer_pressed: false,
            pointer_x: 100.0,
            pointer_y: 120.0,
            titlebar_height: 40.0,
            sidebar_width: 268.0,
        }
    }

    #[test]
    fn edge_hover_triggers_only_when_enabled_collapsed_and_unpressed() {
        let mut input = base_input();
        input.pointer_x = 4.0;
        assert_eq!(decide_hover_action(input), HoverAction::ScheduleOpen);

        // 标题栏区域内不触发。
        input.pointer_y = 20.0;
        assert_eq!(decide_hover_action(input), HoverAction::CancelOpen);

        // 按住鼠标键拖选正文到边缘时不触发。
        input.pointer_y = 120.0;
        input.pointer_pressed = true;
        assert_eq!(decide_hover_action(input), HoverAction::CancelOpen);

        // 设置关闭时不触发。
        input.pointer_pressed = false;
        input.enabled = false;
        assert_eq!(decide_hover_action(input), HoverAction::CancelOpen);

        // 非最大化窗口内避开系统边缘（如 12px）仍应命中 14px 触发区。
        input.enabled = true;
        input.pointer_x = 12.0;
        assert_eq!(decide_hover_action(input), HoverAction::ScheduleOpen);

        // 超出 14px 触发区不再触发。
        input.pointer_x = 16.0;
        assert_eq!(decide_hover_action(input), HoverAction::CancelOpen);
    }

    #[test]
    fn outside_mouse_down_dismisses_floating_sidebar_only_when_unlocked() {
        // 点击编辑区（右侧外部）立即收起。
        assert!(should_dismiss_on_mouse_down(
            true, false, 320.0, 120.0, 40.0, 268.0
        ));
        // 点击标题栏区域立即收起。
        assert!(should_dismiss_on_mouse_down(
            true, false, 120.0, 20.0, 40.0, 268.0
        ));
        // 点击浮层内部（文件/大纲）保持展开。
        assert!(!should_dismiss_on_mouse_down(
            true, false, 120.0, 120.0, 40.0, 268.0
        ));
        // 点击右边缘调宽容差内保持展开。
        assert!(!should_dismiss_on_mouse_down(
            true, false, 271.0, 120.0, 40.0, 268.0
        ));
        // 菜单/重命名/搜索等交互锁激活时不提前收起。
        assert!(!should_dismiss_on_mouse_down(
            true, true, 400.0, 120.0, 40.0, 268.0
        ));
        // 非浮层态不触发。
        assert!(!should_dismiss_on_mouse_down(
            false, false, 400.0, 120.0, 40.0, 268.0
        ));
    }

    #[test]
    fn floating_sidebar_stays_open_inside_bounds_or_while_locked() {
        let mut input = base_input();
        input.floating = true;
        input.pointer_x = 180.0;
        assert_eq!(decide_hover_action(input), HoverAction::CancelClose);

        // 移出侧栏右边界后计划延迟收起。
        input.pointer_x = 300.0;
        assert_eq!(decide_hover_action(input), HoverAction::ScheduleClose);

        // 交互锁激活（菜单/重命名/搜索/调宽）时保持展开。
        input.interaction_locked = true;
        assert_eq!(decide_hover_action(input), HoverAction::CancelClose);

        // 文件拖拽进行中保持展开。
        input.interaction_locked = false;
        input.active_drag = true;
        assert_eq!(decide_hover_action(input), HoverAction::CancelClose);
    }

    #[test]
    fn overlay_or_disabling_forces_close() {
        let mut input = base_input();
        input.floating = true;
        input.blocked_by_overlay = true;
        assert_eq!(decide_hover_action(input), HoverAction::ForceClose);

        input.blocked_by_overlay = false;
        input.enabled = false;
        assert_eq!(decide_hover_action(input), HoverAction::ForceClose);

        input.enabled = true;
        input.sidebar_docked = true;
        assert_eq!(decide_hover_action(input), HoverAction::ForceClose);
    }
}
