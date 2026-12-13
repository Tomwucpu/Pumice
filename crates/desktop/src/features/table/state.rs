//! 表格状态模型：选区、行列指标、列宽、重排拖拽补间与落位过渡。

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use gpui::*;

use crate::ui::{Field, anim};

pub const GRID_FONT_SIZE: f32 = 14.;
pub const ROW_LINE_H: f32 = 22.4;
pub const CELL_PAD_Y: f32 = 8.;
pub const CELL_PAD_X: f32 = 12.;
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
}

pub struct SettleAnim {
    pub table: usize,
    pub axis: DragAxis,
    pub index: usize,
    pub from_offset: f32,
    pub epoch: u64,
}

#[derive(Clone, Default)]
pub struct TableMetrics {
    pub table_bounds: Option<Bounds<Pixels>>,
    pub rows: Vec<Bounds<Pixels>>,
    pub cols: Vec<Bounds<Pixels>>,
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
    pub widths: HashMap<usize, Vec<Pixels>>,
    pub resize: Option<(usize, usize, Pixels, Pixels)>,
    pub hover_resize: Option<(usize, usize)>,
    pub scrolls: RefCell<HashMap<usize, ScrollHandle>>,
    pub metrics: RefCell<HashMap<usize, TableMetrics>>,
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
            anims: vec![SlotAnim::at_rest(0.); 3],
            table_width: 200.,
        };
        drag.update_position(point(px(10.), px(65.)));
        assert_eq!(drag.target, 1);
        assert!(drag.anims[1].to < 0.);
        assert!((drag.residual_settle() - 15.).abs() < 0.01);
    }
}
