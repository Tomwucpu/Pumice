//! 表格状态模型：选区、行列指标、重排拖拽补间与落位过渡。

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use gpui::*;

use crate::ui::{Field, anim};

pub const SETTLE_DURATION: Duration = Duration::from_millis(160);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragAxis {
    Row,
    Column,
}

#[derive(Clone)]
pub struct SlotAnim {
    pub from: f32,
    pub to: f32,
    pub epoch: u64,
    tween: anim::Tween,
}

impl SlotAnim {
    pub fn at_rest(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            epoch: 0,
            tween: anim::Tween::settled(value, anim::REORDER),
        }
    }

    pub fn current(&mut self, now: Instant) -> f32 {
        self.tween.advance(now);
        self.tween.value()
    }

    pub fn redirect(&mut self, next_to: f32, now: Instant) {
        if (self.to - next_to).abs() < 0.5 {
            return;
        }
        let cur = self.current(now);
        self.from = cur;
        self.to = next_to;
        self.epoch += 1;
        self.tween.set_target(next_to, now, false);
    }
}

pub struct ReorderDrag {
    pub table: usize,
    pub axis: DragAxis,
    pub from: usize,
    pub target: usize,
    pub start_pos: Point<Pixels>,
    pub current_pos: Point<Pixels>,
    pub slots: Vec<(f32, f32)>,
    pub row_heights: Vec<f32>,
    pub anims: Vec<SlotAnim>,
    pub table_width: f32,
}

impl ReorderDrag {
    pub fn delta_along_axis(&self) -> f32 {
        match self.axis {
            DragAxis::Row => f32::from(self.current_pos.y - self.start_pos.y),
            DragAxis::Column => f32::from(self.current_pos.x - self.start_pos.x),
        }
    }

    pub fn compute_target(&self) -> usize {
        let delta = self.delta_along_axis();
        let (orig_start, orig_size) = self.slots[self.from];
        let dragged_center = orig_start + delta + orig_size * 0.5;
        let mut target = self.from;
        for (i, &(start, size)) in self.slots.iter().enumerate() {
            let center = start + size * 0.5;
            if self.from < i && dragged_center > center {
                target = i;
            } else if self.from > i && dragged_center < center {
                target = target.min(i);
            }
        }
        target
    }

    pub fn update_position(&mut self, position: Point<Pixels>) {
        self.current_pos = position;
        let next_target = self.compute_target();
        if next_target != self.target {
            self.target = next_target;
            let now = Instant::now();
            let dragged_size = self.slots[self.from].1;
            for i in 0..self.slots.len() {
                if i == self.from {
                    continue;
                }
                let shift = if self.from < self.target && i > self.from && i <= self.target {
                    -dragged_size
                } else if self.from > self.target && i >= self.target && i < self.from {
                    dragged_size
                } else {
                    0.0
                };
                self.anims[i].redirect(shift, now);
            }
        }
    }

    pub fn residual_settle(&self) -> f32 {
        let orig_start = self.slots[self.from].0;
        let dragged_visual_start = orig_start + self.delta_along_axis();
        let mut target_start = self.slots[self.target].0;
        if self.from < self.target {
            target_start += self.slots[self.target].1 - self.slots[self.from].1;
        }
        dragged_visual_start - target_start
    }

    /// 计算松手瞬间（包括未跨位取消、拖动项落位与尚未完成让位的相邻项）各新下标的残余像素偏移。
    pub fn settle_offsets(&mut self, now: Instant) -> HashMap<usize, f32> {
        let mut offsets = HashMap::new();
        let residual = self.residual_settle();
        if residual.abs() > 0.5 {
            offsets.insert(self.target, residual);
        }
        if self.from == self.target {
            return offsets;
        }
        let dragged_size = self.slots[self.from].1;
        for i in 0..self.slots.len() {
            if i == self.from {
                continue;
            }
            let cur = self.anims[i].current(now);
            let (new_i, delta) = if self.from < self.target && i > self.from && i <= self.target {
                (i - 1, cur + dragged_size)
            } else if self.from > self.target && i >= self.target && i < self.from {
                (i + 1, cur - dragged_size)
            } else {
                (i, cur)
            };
            if delta.abs() > 0.5 {
                offsets.insert(new_i, delta);
            }
        }
        offsets
    }
}

pub struct SettleAnim {
    pub table: usize,
    pub axis: DragAxis,
    pub offsets: HashMap<usize, f32>,
    pub epoch: u64,
}

#[derive(Clone, Default)]
pub struct TableMetrics {
    pub table_bounds: Option<Bounds<Pixels>>,
    pub rows: Vec<Bounds<Pixels>>,
    pub cols: Vec<Bounds<Pixels>>,
}

/// 渲染阶段同步记录的兜底几何参数，确保 `metrics` 尚未采样时仍可稳定计算拖拽槽位。
#[derive(Clone, Default)]
pub struct TableLayoutFallback {
    pub table_width: f32,
    pub scroll_x: f32,
    pub default_row_h: f32,
    pub row_count: usize,
    pub col_widths: Vec<f32>,
}

impl TableLayoutFallback {
    pub fn row_slots(&self) -> Vec<(f32, f32)> {
        let h = self.default_row_h.max(24.0);
        (0..self.row_count).map(|r| (r as f32 * h, h)).collect()
    }

    pub fn col_slots(&self) -> Vec<(f32, f32)> {
        let mut x = self.scroll_x;
        self.col_widths
            .iter()
            .map(|&w| {
                let slot = (x, w.max(24.0));
                x += w.max(24.0);
                slot
            })
            .collect()
    }

    pub fn row_heights(&self) -> Vec<f32> {
        vec![self.default_row_h.max(24.0); self.row_count]
    }
}

pub type Cell = (usize, usize);

#[derive(Clone, Copy)]
pub struct GridSelection {
    pub start: usize,
    pub end: usize,
    pub anchor: Cell,
    pub head: Cell,
}

#[derive(Default)]
pub struct TableState {
    pub selected: Option<GridSelection>,
    pub dragging: bool,
    pub focus: Option<FocusHandle>,
    pub edit: Option<Entity<Field>>,
    pub edit_cell: Option<Cell>,
    pub source_tables: HashSet<usize>,
    pub scrolls: RefCell<HashMap<usize, ScrollHandle>>,
    pub metrics: RefCell<HashMap<usize, TableMetrics>>,
    pub layouts: RefCell<HashMap<usize, TableLayoutFallback>>,
    pub reorder: Option<ReorderDrag>,
    pub settle: Option<SettleAnim>,
    pub settle_epoch: u64,
    pub hover_cell: Option<(usize, usize, usize)>,
    pub hover_row_handle: Option<(usize, usize)>,
    pub hover_col_handle: Option<(usize, usize)>,
    pub toolbar_gen: u64,
}

impl TableState {
    pub fn is_active(&self) -> bool {
        self.selected.is_some()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{px, point};

    use super::{DragAxis, ReorderDrag, SlotAnim};

    #[test]
    fn reorder_drag_computes_target_and_residual() {
        let mut drag = ReorderDrag {
            table: 0,
            axis: DragAxis::Row,
            from: 0,
            target: 0,
            start_pos: point(px(10.), px(20.)),
            current_pos: point(px(10.), px(20.)),
            slots: vec![(0., 30.), (30., 30.), (60., 30.)],
            row_heights: vec![30., 30., 30.],
            anims: vec![SlotAnim::at_rest(0.); 3],
            table_width: 200.,
        };
        // 未跨过中点时松手，原位也应得到回弹残余偏移。
        drag.update_position(point(px(10.), px(30.)));
        assert_eq!(drag.target, 0);
        let cancel_offsets = drag.settle_offsets(std::time::Instant::now());
        assert!((cancel_offsets[&0] - 10.).abs() < 0.01);

        // 跨过第 1 行中点后，target=1 且第 1 行开始让位动画。
        drag.update_position(point(px(10.), px(65.)));
        assert_eq!(drag.target, 1);
        assert!(drag.anims[1].to < 0.);
        assert!((drag.residual_settle() - 15.).abs() < 0.01);
        let offsets = drag.settle_offsets(std::time::Instant::now());
        assert!((offsets[&1] - 15.).abs() < 0.01);
        // 刚刚重定向让位、尚未到达目标的相邻行（新下标 0）也应被纳入平滑落位。
        assert!(offsets.contains_key(&0));
    }

    #[test]
    fn layout_fallback_builds_valid_row_and_col_slots() {
        let fb = super::TableLayoutFallback {
            table_width: 300.,
            scroll_x: -20.,
            default_row_h: 36.,
            row_count: 3,
            col_widths: vec![100., 120., 140.],
        };
        assert_eq!(fb.row_slots(), vec![(0., 36.), (36., 36.), (72., 36.)]);
        assert_eq!(fb.col_slots(), vec![(-20., 100.), (80., 120.), (200., 140.)]);
        assert_eq!(fb.row_heights(), vec![36., 36., 36.]);
    }
}
