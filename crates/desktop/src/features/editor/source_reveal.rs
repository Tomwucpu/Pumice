//! 块级公式与 Mermaid 源码块的展开/收起过渡状态机。
//!
//! 统一复用 `anim::FOLD`（220ms `ease_out_quint`）的可中断 `Tween`，支持：
//! - 点击/键盘/失焦平滑展开与收起；
//! - 动画中途反向打断无缝衔接；
//! - 跨块切换时旧块收起与新块展开并发执行；
//! - 回写源码区真实自然高度以消除起止跳变；
//! - 文档编辑时同步平移块起始字节偏移。

use std::{
    collections::HashMap,
    ops::Range,
    time::Instant,
};

use super::offset::{ShiftRule, shift_offset};
use crate::ui::anim::{self, Tween};

/// 展开源码区与下方渲染预览之间的稳态垂直间距（px）。
pub(super) const PREVIEW_GAP: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum RevealKind {
    Math,
    Mermaid,
    Html,
    Picture,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RevealSnapshot {
    pub progress: f32,
    pub target_open: bool,
    pub running: bool,
    pub measured_height: Option<f32>,
}

/// 单帧补间推进产生的块高度变化量，供视口锚点补偿使用。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RevealDelta {
    pub kind: RevealKind,
    pub start: usize,
    pub delta_h: f32,
    pub collapsing: bool,
    pub finished: bool,
}

/// 展开块（尤其是图片）收起时的视口锚定意图。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RevealAnchorIntent {
    /// 点击展开块下方正文触发收起：同步回退视口滚位，保持被点击正文在屏幕上不动。
    KeepBelowContentStable { clicked_item: usize },
    /// `Esc` / 点击图片留白 / 方向键离开 / 失焦触发收起：锚定图片本身原位归位，不跳屏。
    AnchorPicture {
        picture_item: usize,
        span_end_item: usize,
    },
}

/// 单帧收起锚点补偿结果。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ScrollCompensation {
    /// 直接调整顶层 `ListOffset`。
    ListOffset { item_ix: usize, offset_in_item: f32 },
    /// 按估算文档纵坐标平滑平移（用于被点正文位于图片下方、图片本身处于视口内时抵消收起上移）。
    EstimatedY(f32),
}

/// 纯函数计算单帧块高度变化对视口滚动位置的补偿方案，杜绝收起越界跳屏与点下方正文上蹿。
#[allow(clippy::too_many_arguments)]
pub(super) fn compensate_scroll_for_reveal(
    prev_scroll_item: usize,
    prev_offset_in_item: f32,
    prev_est_y: f32,
    collapsing_item: usize,
    span_end_item: usize,
    delta_h: f32,
    new_top_item_h: f32,
    max_scroll: f32,
    intent: Option<RevealAnchorIntent>,
) -> Option<ScrollCompensation> {
    let collapsing = delta_h < -0.05;
    // 1. 多页行内/超长图收起时，若视口停在续页（`collapsing_item < top <= span_end_item`），
    //    续页将归零且预览回到首页 `collapsing_item`，直接把视口锚回首页避免图片飞出屏外。
    if prev_scroll_item > collapsing_item && prev_scroll_item <= span_end_item {
        let should_reanchor = match intent {
            Some(RevealAnchorIntent::KeepBelowContentStable { clicked_item }) => {
                clicked_item <= span_end_item
            }
            _ => true,
        };
        if should_reanchor {
            return Some(ScrollCompensation::ListOffset {
                item_ix: collapsing_item,
                offset_in_item: 0.0,
            });
        }
    }

    // 2. 点击图片下方正文触发收起：保持被点正文在屏幕上的视觉纵坐标不动。
    if collapsing
        && let Some(RevealAnchorIntent::KeepBelowContentStable { clicked_item }) = intent
        && collapsing_item < clicked_item
    {
        if collapsing_item == prev_scroll_item {
            let max_off = (new_top_item_h - 1.0).max(0.0);
            let next_off = (prev_offset_in_item + delta_h).clamp(0.0, max_off);
            return Some(ScrollCompensation::ListOffset {
                item_ix: prev_scroll_item,
                offset_in_item: next_off,
            });
        }
        if collapsing_item > prev_scroll_item {
            let next_y = (prev_est_y + delta_h).clamp(0.0, max_scroll.max(0.0));
            return Some(ScrollCompensation::EstimatedY(next_y));
        }
        // `collapsing_item < prev_scroll_item` 时 GPUI 列表本就锚定在 `prev_scroll_item`，无需改动。
        return None;
    }

    // 3. `AnchorPicture` 或兜底：若视口首项正是正在收起/重排的块，按 `delta_h` 同步扣减 `offset_in_item`
    //    并严格钳制在 `< new_top_item_h` 以内，彻底防止 `offset_in_item > H_img` 引发的跨块瞬移。
    if collapsing_item == prev_scroll_item {
        let max_off = (new_top_item_h - 1.0).max(0.0);
        if collapsing {
            let next_off = (prev_offset_in_item + delta_h).clamp(0.0, max_off);
            return Some(ScrollCompensation::ListOffset {
                item_ix: prev_scroll_item,
                offset_in_item: next_off,
            });
        }
        if prev_offset_in_item > max_off {
            return Some(ScrollCompensation::ListOffset {
                item_ix: prev_scroll_item,
                offset_in_item: max_off,
            });
        }
    }
    None
}

#[derive(Clone, Debug)]
struct RevealEntry {
    tween: Tween,
    /// 最近一次实测的源码列自然高度（不含外层裁切与下方预览间距）。
    measured_height: Option<f32>,
    /// 上一次步进时记录的可见高度，用于逐帧计算精确 `delta_h`。
    last_visible_height: f32,
}

#[derive(Clone, Debug, Default)]
pub(super) struct SourceRevealAnimator {
    entries: HashMap<(RevealKind, usize), RevealEntry>,
}

impl SourceRevealAnimator {
    /// 将某类块的逻辑激活目标同步到动画状态机，返回目标发生变化的块起始偏移。
    pub fn sync_active(
        &mut self,
        kind: RevealKind,
        active: Option<usize>,
        now: Instant,
    ) -> Vec<usize> {
        let mut changed = Vec::new();
        for (&(entry_kind, start), entry) in &mut self.entries {
            if entry_kind != kind {
                continue;
            }
            if active == Some(start) {
                if entry.tween.target() < 0.5 {
                    entry.tween.set_target(1.0, now, false);
                    changed.push(start);
                }
            } else if entry.tween.target() > 0.5 {
                entry.tween.set_target(0.0, now, false);
                changed.push(start);
            }
        }
        if let Some(start) = active
            && !self.entries.contains_key(&(kind, start))
        {
            let mut tween = Tween::settled(0.0, anim::FOLD);
            tween.set_target(1.0, now, false);
            self.entries.insert(
                (kind, start),
                RevealEntry {
                    tween,
                    measured_height: None,
                    last_visible_height: 0.0,
                },
            );
            changed.push(start);
        }
        changed
    }

    /// 推进所有运行中的展开/收起补间；返回 `(是否仍有动画运行, 本帧需要重排的块偏移)`。
    #[allow(dead_code)]
    pub fn advance(&mut self, now: Instant) -> (bool, Vec<usize>) {
        let (running, deltas) = self.advance_with_deltas(now);
        (running, deltas.into_iter().map(|d| d.start).collect())
    }

    /// 推进所有运行中的展开/收起补间，并附带每条目的帧级可见高度变化量 `delta_h`。
    pub fn advance_with_deltas(&mut self, now: Instant) -> (bool, Vec<RevealDelta>) {
        let mut running = false;
        let mut deltas = Vec::new();
        for (&(kind, start), entry) in &mut self.entries {
            let was_running = entry.tween.is_running();
            let still_running = entry.tween.advance(now);
            if was_running || still_running {
                let prev_h = entry.last_visible_height;
                let cur_h = entry
                    .measured_height
                    .map_or(prev_h, |full| full * entry.tween.value());
                let delta_h = cur_h - prev_h;
                entry.last_visible_height = cur_h;
                deltas.push(RevealDelta {
                    kind,
                    start,
                    delta_h,
                    collapsing: entry.tween.target() < 0.5,
                    finished: !still_running,
                });
            }
            running |= still_running;
        }
        self.entries.retain(|_, entry| !entry.tween.is_idle_zero());
        (running, deltas)
    }

    /// 判断某类块当前是否仍有运行中的收起/展开动画。
    pub fn is_running_kind(&self, kind: RevealKind) -> bool {
        self.entries
            .iter()
            .any(|(&(k, _), entry)| k == kind && entry.tween.is_running())
    }

    /// 查询指定块的当前动画快照；返回 `None` 表示已彻底收起且不在动画中。
    pub fn snapshot(&self, kind: RevealKind, start: usize) -> Option<RevealSnapshot> {
        let entry = self.entries.get(&(kind, start))?;
        Some(RevealSnapshot {
            progress: entry.tween.value(),
            target_open: entry.tween.target() > 0.5,
            running: entry.tween.is_running(),
            measured_height: entry.measured_height,
        })
    }

    /// 回写源码列真实布局高度，供收起动画与展开后段帧精准收敛。
    pub fn record_height(&mut self, kind: RevealKind, start: usize, height: f32) -> bool {
        if !height.is_finite() || height <= 1.0 {
            return false;
        }
        let Some(entry) = self.entries.get_mut(&(kind, start)) else {
            return false;
        };
        if entry
            .measured_height
            .is_some_and(|prev| (prev - height).abs() <= 0.5)
        {
            return false;
        }
        entry.measured_height = Some(height);
        if entry.last_visible_height <= 0.0 {
            entry.last_visible_height = height * entry.tween.value();
        }
        true
    }

    /// 文档发生替换编辑后同步平移各动画条目的块起始字节偏移。
    pub fn shift_edit(&mut self, range: Range<usize>, inserted_len: usize) {
        if self.entries.is_empty() {
            return;
        }
        let old = std::mem::take(&mut self.entries);
        for ((kind, start), entry) in old {
            if let Some(next) = shift_offset(start, &range, inserted_len, ShiftRule::StickyLeft) {
                self.entries.insert((kind, next), entry);
            }
        }
    }

    /// 切换文档或切换源码模式时立即清空全部过渡态。
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn expand_reverse_and_collapse_prunes_cleanly() {
        let t0 = Instant::now();
        let mut anim = SourceRevealAnimator::default();

        // 触发展开
        assert_eq!(anim.sync_active(RevealKind::Math, Some(100), t0), vec![100]);
        let s0 = anim.snapshot(RevealKind::Math, 100).unwrap();
        assert!(s0.running && s0.target_open);
        assert_eq!(s0.progress, 0.0);

        // 中途推进并记录真实自然高度
        let t1 = t0 + Duration::from_millis(60);
        let (running, dirty) = anim.advance(t1);
        assert!(running);
        assert_eq!(dirty, vec![100]);
        let mid = anim.snapshot(RevealKind::Math, 100).unwrap().progress;
        assert!(mid > 0.0 && mid < 1.0);
        assert!(anim.record_height(RevealKind::Math, 100, 96.0));
        assert!(!anim.record_height(RevealKind::Math, 100, 96.2));

        // 展开中途点击外部收起：应从 mid 平滑反向而非跳变到 1.0
        assert_eq!(anim.sync_active(RevealKind::Math, None, t1), vec![100]);
        let rev = anim.snapshot(RevealKind::Math, 100).unwrap();
        assert!(rev.running && !rev.target_open);
        assert!((rev.progress - mid).abs() < 1e-5);
        assert_eq!(rev.measured_height, Some(96.0));

        // 走完收起周期后自动回收，但最后一帧仍报告 dirty 以完成终态重排
        let t2 = t1 + anim::FOLD + Duration::from_millis(20);
        let (running, dirty) = anim.advance(t2);
        assert!(!running);
        assert_eq!(dirty, vec![100]);
        assert!(anim.snapshot(RevealKind::Math, 100).is_none());
    }

    #[test]
    fn switching_blocks_runs_collapse_and_expand_concurrently() {
        let t0 = Instant::now();
        let mut anim = SourceRevealAnimator::default();

        anim.sync_active(RevealKind::Mermaid, Some(10), t0);
        let t1 = t0 + anim::FOLD + Duration::from_millis(10);
        let (running, _) = anim.advance(t1);
        assert!(!running);
        assert_eq!(
            anim.snapshot(RevealKind::Mermaid, 10).unwrap().progress,
            1.0
        );

        // 从块 10 直接切换到块 80：10 收起、80 展开同时进行
        let mut changed = anim.sync_active(RevealKind::Mermaid, Some(80), t1);
        changed.sort_unstable();
        assert_eq!(changed, vec![10, 80]);

        let t2 = t1 + Duration::from_millis(50);
        let (running, mut dirty) = anim.advance(t2);
        dirty.sort_unstable();
        assert!(running);
        assert_eq!(dirty, vec![10, 80]);
        let s10 = anim.snapshot(RevealKind::Mermaid, 10).unwrap();
        let s80 = anim.snapshot(RevealKind::Mermaid, 80).unwrap();
        assert!(!s10.target_open && s10.progress > 0.0 && s10.progress < 1.0);
        assert!(s80.target_open && s80.progress > 0.0 && s80.progress < 1.0);
    }

    #[test]
    fn shift_edit_updates_offsets_and_drops_deleted_blocks() {
        let t0 = Instant::now();
        let mut anim = SourceRevealAnimator::default();
        anim.sync_active(RevealKind::Math, Some(20), t0);
        anim.sync_active(RevealKind::Mermaid, Some(50), t0);
        anim.sync_active(RevealKind::Mermaid, Some(120), t0);

        // 在 40..60 替换成 5 字节（净减少 15 字节）：20 不变，50 被覆盖删除，120 平移为 105
        anim.shift_edit(40..60, 5);
        assert!(anim.snapshot(RevealKind::Math, 20).is_some());
        assert!(anim.snapshot(RevealKind::Mermaid, 50).is_none());
        assert!(anim.snapshot(RevealKind::Mermaid, 105).is_some());

        anim.clear();
        assert!(anim.snapshot(RevealKind::Math, 20).is_none());
    }

    #[test]
    fn html_reveal_expands_and_collapses_like_math_and_mermaid() {
        let t0 = Instant::now();
        let mut anim = SourceRevealAnimator::default();
        assert_eq!(anim.sync_active(RevealKind::Html, Some(12), t0), vec![12]);
        let (running, dirty) = anim.advance(t0 + Duration::from_millis(80));
        assert!(running);
        assert_eq!(dirty, vec![12]);
        assert!(anim.record_height(RevealKind::Html, 12, 72.0));
        assert_eq!(anim.sync_active(RevealKind::Html, None, t0 + Duration::from_millis(80)), vec![12]);
        let (running_done, _) = anim.advance(t0 + Duration::from_millis(80) + anim::FOLD + Duration::from_millis(20));
        assert!(!running_done);
        assert!(anim.snapshot(RevealKind::Html, 12).is_none());
    }

    #[test]
    fn picture_reveal_reports_accurate_collapse_delta_h() {
        let t0 = Instant::now();
        let mut anim = SourceRevealAnimator::default();
        assert_eq!(
            anim.sync_active(RevealKind::Picture, Some(40), t0),
            vec![40]
        );
        // 完成展开并记录 120px 源码区高度
        let t1 = t0 + anim::FOLD + Duration::from_millis(10);
        let (running, _) = anim.advance_with_deltas(t1);
        assert!(!running);
        assert!(anim.record_height(RevealKind::Picture, 40, 120.0));

        // 触发收起：逐帧 delta_h 之和应精确等于 -120.0
        assert_eq!(anim.sync_active(RevealKind::Picture, None, t1), vec![40]);
        let mut total_delta = 0.0f32;
        for step in 1..=10 {
            let ts = t1 + Duration::from_millis(step * 25);
            let (_, deltas) = anim.advance_with_deltas(ts);
            for d in deltas {
                assert_eq!(d.kind, RevealKind::Picture);
                assert!(d.collapsing);
                assert!(d.delta_h <= 0.0);
                total_delta += d.delta_h;
            }
        }
        assert!((total_delta + 120.0).abs() < 0.5, "total_delta={total_delta}");
        assert!(anim.snapshot(RevealKind::Picture, 40).is_none());
    }

    #[test]
    fn collapse_scroll_compensation_prevents_overshoot_and_anchors_below_click() {
        // 1. 滚入长图源码内部（offset=1500）后按 Esc 收起，每次扣减 delta_h 且严禁超过 H_img=300
        let comp = compensate_scroll_for_reveal(
            5,
            1500.0,
            2500.0,
            5,
            5,
            -1600.0,
            300.0,
            5000.0,
            Some(RevealAnchorIntent::AnchorPicture {
                picture_item: 5,
                span_end_item: 5,
            }),
        );
        assert_eq!(
            comp,
            Some(ScrollCompensation::ListOffset {
                item_ix: 5,
                offset_in_item: 0.0,
            })
        );

        // 2. 即使单帧骤缩导致 offset 仍大于剩余 H_img，也会被安全钳制到 < H_img
        let clamped = compensate_scroll_for_reveal(
            5,
            600.0,
            1600.0,
            5,
            5,
            -100.0,
            300.0,
            5000.0,
            Some(RevealAnchorIntent::AnchorPicture {
                picture_item: 5,
                span_end_item: 5,
            }),
        );
        assert_eq!(
            clamped,
            Some(ScrollCompensation::ListOffset {
                item_ix: 5,
                offset_in_item: 299.0,
            })
        );

        // 3. 点击图片下方正文（clicked=8 > picture=5，且视口首项=3 < 5）：估算 scroll_y 回退 |delta_h| 钉住下方正文
        let below = compensate_scroll_for_reveal(
            3,
            20.0,
            800.0,
            5,
            5,
            -48.0,
            40.0,
            5000.0,
            Some(RevealAnchorIntent::KeepBelowContentStable { clicked_item: 8 }),
        );
        assert_eq!(below, Some(ScrollCompensation::EstimatedY(752.0)));

        // 4. 多页行内/Base64 图（5..=9），视口停在续页 7 时收起：重锚回首页 5 防止图片飞出屏外
        let multipage = compensate_scroll_for_reveal(
            7,
            120.0,
            3000.0,
            5,
            9,
            -400.0,
            0.0,
            5000.0,
            Some(RevealAnchorIntent::AnchorPicture {
                picture_item: 5,
                span_end_item: 9,
            }),
        );
        assert_eq!(
            multipage,
            Some(ScrollCompensation::ListOffset {
                item_ix: 5,
                offset_in_item: 0.0,
            })
        );
    }
}
