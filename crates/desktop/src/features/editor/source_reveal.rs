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

use crate::ui::anim::{self, Tween};

/// 展开源码区与下方渲染预览之间的稳态垂直间距（px）。
pub(super) const PREVIEW_GAP: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum RevealKind {
    Math,
    Mermaid,
    Html,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RevealSnapshot {
    pub progress: f32,
    pub target_open: bool,
    pub running: bool,
    pub measured_height: Option<f32>,
}

#[derive(Clone, Debug)]
struct RevealEntry {
    tween: Tween,
    /// 最近一次实测的源码列自然高度（不含外层裁切与下方预览间距）。
    measured_height: Option<f32>,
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
                },
            );
            changed.push(start);
        }
        changed
    }

    /// 推进所有运行中的展开/收起补间；返回 `(是否仍有动画运行, 本帧需要重排的块偏移)`。
    pub fn advance(&mut self, now: Instant) -> (bool, Vec<usize>) {
        let mut running = false;
        let mut dirty = Vec::new();
        for (&(_, start), entry) in &mut self.entries {
            let was_running = entry.tween.is_running();
            let still_running = entry.tween.advance(now);
            if was_running || still_running {
                dirty.push(start);
            }
            running |= still_running;
        }
        self.entries.retain(|_, entry| !entry.tween.is_idle_zero());
        (running, dirty)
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
        true
    }

    /// 枚举当前仍可见源码（展开中、已展开或收起中）的所有同类型块偏移。
    pub fn visible_starts(&self, kind: RevealKind) -> impl Iterator<Item = usize> + '_ {
        self.entries
            .keys()
            .filter_map(move |&(k, start)| (k == kind).then_some(start))
    }

    /// 文档发生替换编辑后同步平移各动画条目的块起始字节偏移。
    pub fn shift_edit(&mut self, range: Range<usize>, inserted_len: usize) {
        if self.entries.is_empty() {
            return;
        }
        let old = std::mem::take(&mut self.entries);
        for ((kind, start), entry) in old {
            if start <= range.start {
                self.entries.insert((kind, start), entry);
            } else if start >= range.end {
                self.entries
                    .insert((kind, start - range.len() + inserted_len), entry);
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
}
