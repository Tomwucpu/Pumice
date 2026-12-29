//! 统一动画时长、缓动函数、可中断 `Tween`、`HoverAnimator`、`ActiveAnimator` 与入场辅助。

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use gpui::{Animation, AnimationExt, ElementId, IntoElement, SharedString, Styled, ease_in_out, ease_out_quint, px};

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
/// 激活胶囊的平移和伸缩。
pub const TAB_PILL: Duration = Duration::from_millis(260);
/// 同栏拖拽时的胶囊让位。
pub const TAB_REORDER: Duration = Duration::from_millis(220);
/// 分屏放置区滑移及分隔线复位。
pub const SPLIT_DROP: Duration = Duration::from_millis(250);
/// 标签轨道溢出时的横向滚动。
pub const TAB_SCROLL: Duration = Duration::from_millis(200);
/// 大纲分组折叠。
pub const FOLD: Duration = Duration::from_millis(220);
/// 任务勾选框缩放。
pub const CHECK: Duration = Duration::from_millis(180);
/// 表格悬浮工具栏出入。
pub const TOOLBAR: Duration = Duration::from_millis(160);
/// 编辑器底部胶囊工具栏宽度伸缩与提示态变形。
pub const TOOLBAR_MORPH: Duration = Duration::from_millis(220);
/// 表格行列拖拽让位与松手归位。
pub const REORDER: Duration = Duration::from_millis(200);
/// 保存状态点呼吸周期。
pub const PULSE: Duration = Duration::from_secs(1);
/// 大纲与锚点平滑跳转滚动。
pub const SCROLL_JUMP: Duration = Duration::from_millis(240);
/// 滚动条轨道点击平滑定位。
pub const SCROLL_TRACK: Duration = Duration::from_millis(140);
/// 编辑器浮动滚动条淡入。
pub const SCROLLBAR_IN: Duration = Duration::from_millis(120);
/// 编辑器浮动滚动条淡出。
pub const SCROLLBAR_OUT: Duration = Duration::from_millis(240);
/// 侧栏底栏收起：比悬停略长，让向下滑出与淡出清晰可感知。
pub const FOOTER_HIDE: Duration = Duration::from_millis(220);

const SETTLED_EPSILON: f32 = 1e-4;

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

/// 通用入场淡入 + 垂直位移辅助。
pub fn fade_slide_in<E: Styled + AnimationExt + IntoElement + 'static>(
    el: E,
    id: impl Into<ElementId>,
    axis_offset: f32,
    duration: Duration,
) -> impl IntoElement {
    el.with_animation(id, eased(duration), move |el, delta| {
        el.mt(px(axis_offset * (1. - delta))).opacity(delta)
    })
}

/// 通用入场淡入辅助。
pub fn fade_in<E: Styled + AnimationExt + IntoElement + 'static>(
    el: E,
    id: impl Into<ElementId>,
    duration: Duration,
) -> impl IntoElement {
    el.with_animation(id, eased(duration), move |el, delta| el.opacity(delta))
}

/// 单个可中断缓动值：目标变更时从当前插值平滑转向，避免闪烁与跳变。
#[derive(Clone, Debug)]
pub struct Tween {
    from: f32,
    to: f32,
    value: f32,
    started: Option<Instant>,
    duration: Duration,
}

impl Tween {
    pub fn settled(value: f32, duration: Duration) -> Self {
        Self {
            from: value,
            to: value,
            value,
            started: None,
            duration,
        }
    }

    pub fn set_target(&mut self, target: f32, now: Instant, instant: bool) {
        if instant {
            self.from = target;
            self.to = target;
            self.value = target;
            self.started = None;
            return;
        }
        if (self.to - target).abs() <= SETTLED_EPSILON {
            return;
        }
        self.advance(now);
        self.from = self.value;
        self.to = target;
        self.started = Some(now);
    }

    pub fn advance(&mut self, now: Instant) -> bool {
        let Some(started) = self.started else {
            return false;
        };
        let total = self.duration.as_secs_f32();
        let progress = if total <= f32::EPSILON {
            1.0
        } else {
            (now.saturating_duration_since(started).as_secs_f32() / total).clamp(0.0, 1.0)
        };
        self.value = lerp(self.from, self.to, ease_out(progress));
        if progress >= 1.0 {
            self.value = self.to;
            self.started = None;
            false
        } else {
            true
        }
    }

    pub fn value(&self) -> f32 {
        self.value
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    pub fn is_running(&self) -> bool {
        self.started.is_some()
    }

    pub fn is_idle_zero(&self) -> bool {
        self.started.is_none() && self.value <= SETTLED_EPSILON
    }
}

/// 按 key 独立管理的悬停动画器，旧项离开不会误清已进入的新项，并支持同组多成员引用计数。
#[derive(Clone, Debug, Default)]
pub struct HoverAnimator {
    current: Option<SharedString>,
    current_members: HashSet<usize>,
    tweens: HashMap<SharedString, Tween>,
}

impl HoverAnimator {
    pub fn set_hover(&mut self, key: SharedString, hovered: bool, now: Instant) -> bool {
        self.set_hover_member(key, 0, hovered, now)
    }

    /// 按 `(分组键, 成员)` 更新悬停态；同组仍有其他成员处于悬停时，旧成员离开不会清空或触发重绘。
    pub fn set_hover_member(
        &mut self,
        key: SharedString,
        member: usize,
        hovered: bool,
        now: Instant,
    ) -> bool {
        let prev = self.current.clone();
        if hovered {
            if self.current.as_ref() == Some(&key) {
                self.current_members.insert(member);
                return false;
            }
            self.current_members.clear();
            self.current_members.insert(member);
            self.current = Some(key);
        } else if self.current.as_ref() == Some(&key) {
            self.current_members.remove(&member);
            if !self.current_members.is_empty() {
                return false;
            }
            self.current = None;
        } else {
            return false;
        }

        if let Some(old) = prev
            && self.current.as_ref() != Some(&old)
            && let Some(tween) = self.tweens.get_mut(&old)
        {
            tween.set_target(0.0, now, false);
        }
        if let Some(active) = &self.current {
            self.tweens
                .entry(active.clone())
                .or_insert_with(|| Tween::settled(0.0, HOVER))
                .set_target(1.0, now, false);
        }
        true
    }

    pub fn clear(&mut self, instant: bool, now: Instant) -> bool {
        self.current_members.clear();
        let mut changed = self.current.take().is_some();
        if instant {
            if !self.tweens.is_empty() {
                self.tweens.clear();
                changed = true;
            }
            return changed;
        }
        for tween in self.tweens.values_mut() {
            if tween.target() > SETTLED_EPSILON || tween.value() > SETTLED_EPSILON {
                tween.set_target(0.0, now, false);
                changed = true;
            }
        }
        changed
    }

    pub fn is_hovered(&self, key: &str) -> bool {
        self.current.as_ref().is_some_and(|cur| cur.as_ref() == key)
    }

    pub fn progress(&self, key: &str) -> f32 {
        self.tweens.get(key).map_or(0.0, Tween::value)
    }

    pub fn advance(&mut self, now: Instant) -> bool {
        let mut running = false;
        for tween in self.tweens.values_mut() {
            running |= tween.advance(now);
        }
        self.tweens
            .retain(|key, tween| self.current.as_ref() == Some(key) || !tween.is_idle_zero());
        running
    }
}

/// 激活项高亮平滑过渡状态：首次加载静默落位，切换目标时平滑过渡。
#[derive(Clone, Debug)]
pub struct ActiveAnimator {
    current: Option<PathBuf>,
    tweens: HashMap<PathBuf, Tween>,
    pending: bool,
}

impl Default for ActiveAnimator {
    fn default() -> Self {
        Self {
            current: None,
            tweens: HashMap::new(),
            pending: true,
        }
    }
}

impl ActiveAnimator {
    pub fn reset(&mut self) {
        self.current = None;
        self.tweens.clear();
        self.pending = true;
    }

    pub fn sync(&mut self, active: Option<&Path>, now: Instant) {
        let instant = std::mem::take(&mut self.pending);
        if self.current.as_deref() == active {
            if instant
                && let Some(path) = active
                && !self.tweens.contains_key(path)
            {
                self.tweens
                    .insert(path.to_path_buf(), Tween::settled(1.0, HOVER));
            }
            return;
        }
        if let Some(old) = self.current.take()
            && let Some(tween) = self.tweens.get_mut(&old)
        {
            tween.set_target(0.0, now, instant);
        }
        if let Some(path) = active {
            let owned = path.to_path_buf();
            self.tweens
                .entry(owned.clone())
                .or_insert_with(|| Tween::settled(if instant { 1.0 } else { 0.0 }, HOVER))
                .set_target(1.0, now, instant);
            self.current = Some(owned);
        }
    }

    pub fn progress(&self, path: &Path) -> f32 {
        self.tweens.get(path).map_or(0.0, Tween::value)
    }

    pub fn advance(&mut self, now: Instant) -> bool {
        let mut running = false;
        for tween in self.tweens.values_mut() {
            running |= tween.advance(now);
        }
        self.tweens
            .retain(|path, tween| self.current.as_ref() == Some(path) || !tween.is_idle_zero());
        running
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tween_reverses_from_current_interpolated_value() {
        let t0 = Instant::now();
        let mut tween = Tween::settled(0.0, Duration::from_millis(160));
        tween.set_target(1.0, t0, false);
        assert!(tween.is_running());

        assert!(tween.advance(t0 + Duration::from_millis(40)));
        let mid = tween.value();
        assert!(mid > 0.0 && mid < 1.0);

        // 中途反向，应从 mid 继续而非从 1.0 跳回。
        tween.set_target(0.0, t0 + Duration::from_millis(40), false);
        assert!((tween.value() - mid).abs() < 1e-5);
        assert!(!tween.advance(t0 + Duration::from_millis(220)));
        assert_eq!(tween.value(), 0.0);
        assert!(tween.is_idle_zero());
    }

    #[test]
    fn hover_and_active_animators_advance_and_prune() {
        let t0 = Instant::now();
        let mut hover = HoverAnimator::default();
        assert!(hover.set_hover("a".into(), true, t0));
        assert!(hover.is_hovered("a"));
        assert!(hover.set_hover("b".into(), true, t0 + Duration::from_millis(20)));
        assert!(!hover.is_hovered("a"));
        assert!(hover.is_hovered("b"));
        assert!(hover.advance(t0 + Duration::from_millis(40)));
        assert!(!hover.advance(t0 + Duration::from_millis(300)));
        assert_eq!(hover.progress("a"), 0.0);
        assert_eq!(hover.progress("b"), 1.0);

        let mut active = ActiveAnimator::default();
        let p1 = PathBuf::from("a.md");
        let p2 = PathBuf::from("b.md");
        // 首次同步应静默落位。
        active.sync(Some(&p1), t0);
        assert_eq!(active.progress(&p1), 1.0);
        assert!(!active.advance(t0));

        // 切换文件触发动画。
        active.sync(Some(&p2), t0 + Duration::from_millis(10));
        assert!(active.advance(t0 + Duration::from_millis(50)));
        assert!(!active.advance(t0 + Duration::from_millis(300)));
        assert_eq!(active.progress(&p1), 0.0);
        assert_eq!(active.progress(&p2), 1.0);
    }

    #[test]
    fn footer_hide_easing_spreads_movement_across_duration() {
        let hide = (footer_hide().easing)(0.25);
        let enter = (eased(HOVER).easing)(0.25);
        assert!(hide < enter * 0.5, "hide={hide}, enter={enter}");
        assert!(hide > 0.05, "hide={hide}");
    }

    #[test]
    fn grouped_hover_keeps_active_while_any_member_remains_hovered() {
        let t0 = Instant::now();
        let mut hover = HoverAnimator::default();
        assert!(hover.set_hover_member("code:10".into(), 1, true, t0));
        assert!(hover.is_hovered("code:10"));

        // 向上跨行：第 0 行先进入，第 1 行后离开，不应清空分组悬停态。
        assert!(!hover.set_hover_member("code:10".into(), 0, true, t0));
        assert!(!hover.set_hover_member("code:10".into(), 1, false, t0));
        assert!(hover.is_hovered("code:10"));

        // 最后一个成员离开后才清空。
        assert!(hover.set_hover_member("code:10".into(), 0, false, t0));
        assert!(!hover.is_hovered("code:10"));
    }
}
