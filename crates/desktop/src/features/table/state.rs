//! 表格状态模型：选区、行列指标、重排拖拽补间与落位过渡。

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::*;

use crate::ui::anim;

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
    /// 拖拽预览与捕获画布锚定到的逻辑行号，保证分片表格下仅由对应可见分片挂载一次。
    pub anchor_row: usize,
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
    pub viewport_bounds: Option<Bounds<Pixels>>,
    pub table_bounds: Option<Bounds<Pixels>>,
    /// 各 `TableChunk` 实测外框（键为分片起始逻辑行 `row_start`），供行拖拽手柄计算局部坐标。
    pub chunk_bounds: HashMap<usize, Bounds<Pixels>>,
    pub rows: Vec<Bounds<Pixels>>,
    pub cols: Vec<Bounds<Pixels>>,
    pub render_epoch: u64,
}

impl TableMetrics {
    /// 切入新渲染帧时先重置旧帧聚合边界，同一帧内允许多分片并发合并边界。
    pub fn ensure_epoch(&mut self, epoch: u64, row_count: usize, columns: usize) {
        if self.render_epoch != epoch {
            self.viewport_bounds = None;
            self.table_bounds = None;
            self.chunk_bounds.clear();
            self.rows.clear();
            self.rows.resize(row_count, Bounds::default());
            self.cols.clear();
            self.cols.resize(columns, Bounds::default());
            self.render_epoch = epoch;
        } else {
            if self.rows.len() < row_count {
                self.rows.resize(row_count, Bounds::default());
            }
            if self.cols.len() < columns {
                self.cols.resize(columns, Bounds::default());
            }
        }
    }

    pub fn merge_table_bounds(&mut self, bounds: Bounds<Pixels>, chunk_row_start: usize) {
        self.chunk_bounds.insert(chunk_row_start, bounds);
        self.table_bounds = Some(match self.table_bounds {
            Some(prev) => prev.union(&bounds),
            None => bounds,
        });
    }

    pub fn merge_viewport_bounds(&mut self, bounds: Bounds<Pixels>) {
        self.viewport_bounds = Some(match self.viewport_bounds {
            Some(prev) => prev.union(&bounds),
            None => bounds,
        });
    }

    pub fn row_drag_slots(
        &self,
        fallback: Option<&TableLayoutFallback>,
    ) -> Option<Vec<(f32, f32)>> {
        if fallback.is_some_and(|layout| layout.row_count != self.rows.len()) {
            return None;
        }
        let mut measured = self.rows.iter().enumerate().filter_map(|(row, bounds)| {
            let height = f32::from(bounds.size.height);
            (height > 0.5).then(|| (row, f32::from(bounds.top()), height))
        });
        let (first_row, first_top, first_height) = measured.next()?;
        let default_height = fallback.map_or(first_height, |layout| layout.default_row_h.max(24.0));
        let mut slots = Vec::with_capacity(self.rows.len());
        // 屏外行沿用可见行的窗口坐标。两段实测区间之间的缺口由缺测行均分。
        slots.extend((0..first_row).map(|row| {
            let offset = (first_row - row) as f32 * default_height;
            (first_top - offset, default_height)
        }));
        slots.push((first_top, first_height));
        let mut bottom = first_top + first_height;
        for (row, top, height) in measured {
            let missing = row - slots.len();
            if missing > 0 {
                let estimated_height = (top - bottom).max(0.0) / missing as f32;
                slots.extend(
                    (0..missing).map(|i| (bottom + i as f32 * estimated_height, estimated_height)),
                );
            }
            slots.push((top, height));
            bottom = top + height;
        }
        slots.extend(
            (0..self.rows.len() - slots.len())
                .map(|i| (bottom + i as f32 * default_height, default_height)),
        );
        Some(slots)
    }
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
    pub head: Cell,
}

#[derive(Clone, Debug)]
pub struct LockedColWidths {
    pub table_start: usize,
    pub available_width: f32,
    pub col_count: usize,
    pub widths: Vec<Pixels>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TableParseCacheKey {
    pub source_hash: u64,
    pub source_len: usize,
    pub inline_math: bool,
}

#[derive(Clone)]
pub struct CachedTableParse {
    pub key: TableParseCacheKey,
    pub table: Rc<pumice_core::Table>,
    pub raw_spans: Rc<Vec<Vec<Range<usize>>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TableWidthCacheKey {
    pub source_hash: u64,
    pub source_len: usize,
    pub inline_math: bool,
    pub min_table_w_bits: u32,
    pub dark: bool,
    pub text_scale_bits: u32,
    pub zoom_scale_bits: u32,
}

#[derive(Clone)]
pub struct CachedTableWidths {
    pub key: TableWidthCacheKey,
    pub widths: Vec<Pixels>,
}

pub(crate) const MAX_TABLE_FRAME_CACHE: usize = 16;

#[derive(Default)]
pub struct TableState {
    pub selected: Option<GridSelection>,
    /// 单格聚焦编辑时当前单元格在文档中的精确 UTF-8 字节区间（保留编辑期前导/尾随空格）。
    pub active_span: Option<Range<usize>>,
    /// 编辑期锁定的列宽快照，避免局部定界符展开或增删字符触发整表重排。
    pub locked_widths: RefCell<Option<LockedColWidths>>,
    /// 格内上下移动与跨行移动时保持的期望 X 坐标（屏幕逻辑像素）。
    pub preferred_x: Option<f32>,
    pub source_tables: HashSet<usize>,
    /// 各表格（含分片）共享的规范横向滚动偏移，保证超长宽表的所有可见 `TableChunk` 同步滚屏。
    pub table_scroll_x: RefCell<HashMap<usize, Pixels>>,
    /// 每个表格分片 `(table_start, row_start)` 对应的独立 `ScrollHandle` 及其上次同步的 `scroll_x`。
    pub chunk_scrolls: RefCell<HashMap<(usize, usize), (ScrollHandle, Pixels)>>,
    /// 各宽表底部圆角横向滑动条的悬停/拖拽状态。
    pub h_scrollbars: RefCell<HashMap<usize, Rc<RefCell<crate::ui::HorizontalScrollbarState>>>>,
    pub metrics: Rc<RefCell<HashMap<usize, TableMetrics>>>,
    pub layouts: RefCell<HashMap<usize, TableLayoutFallback>>,
    /// 帧间解析与列宽缓存（按源码内容哈希与布局参数校验，上限 16 张表）。
    pub parsed_cache: RefCell<HashMap<usize, CachedTableParse>>,
    pub width_cache: RefCell<HashMap<usize, CachedTableWidths>>,
    pub render_epoch: u64,
    pub reorder: Option<ReorderDrag>,
    pub settle: Option<SettleAnim>,
    pub settle_epoch: u64,
    pub hover_cell: Option<(usize, usize, usize)>,
    pub hover_row_handle: Option<(usize, usize)>,
    pub hover_col_handle: Option<(usize, usize)>,
    pub toolbar_gen: u64,
}

impl TableState {
    pub fn selection_for(range: Range<usize>, cell: Cell) -> GridSelection {
        GridSelection {
            start: range.start,
            end: range.end,
            head: cell,
        }
    }

    pub fn is_active(&self) -> bool {
        self.selected.is_some()
    }

    pub fn unlock_widths(&mut self) {
        *self.locked_widths.borrow_mut() = None;
    }

    /// 切换文档、模式或缩放时清理所有与视口几何相关的表格布局缓存。
    pub fn clear_layout_caches(&mut self) {
        self.metrics.borrow_mut().clear();
        self.layouts.borrow_mut().clear();
        self.parsed_cache.borrow_mut().clear();
        self.width_cache.borrow_mut().clear();
        self.table_scroll_x.borrow_mut().clear();
        self.chunk_scrolls.borrow_mut().clear();
        self.h_scrollbars.borrow_mut().clear();
        *self.locked_widths.borrow_mut() = None;
    }

    pub fn horizontal_scrollbar_state(
        &self,
        table_start: usize,
    ) -> Rc<RefCell<crate::ui::HorizontalScrollbarState>> {
        self.h_scrollbars
            .borrow_mut()
            .entry(table_start)
            .or_default()
            .clone()
    }

    /// 同步获取指定分片的横向滚动句柄：若同表任意分片已被用户横向滚动，自动将其新偏移同步到全部分片。
    pub fn sync_chunk_scroll(
        &self,
        table_start: usize,
        chunk_row_start: usize,
    ) -> (ScrollHandle, Pixels) {
        let mut scrolls = self.chunk_scrolls.borrow_mut();
        let mut shared_map = self.table_scroll_x.borrow_mut();
        let mut shared_x = shared_map.get(&table_start).copied().unwrap_or(px(0.));
        let mut changed = false;
        for (&(t, _), (handle, last_x)) in scrolls.iter() {
            if t == table_start {
                let cur_x = handle.offset().x;
                if (cur_x - *last_x).abs() > px(0.25) {
                    shared_x = cur_x;
                    changed = true;
                    break;
                }
            }
        }
        if changed {
            shared_map.insert(table_start, shared_x);
            for (&(t, _), (handle, last_x)) in scrolls.iter_mut() {
                if t == table_start {
                    let cur = handle.offset();
                    if (cur.x - shared_x).abs() > px(0.25) {
                        handle.set_offset(point(shared_x, cur.y));
                    }
                    *last_x = shared_x;
                }
            }
        }
        let entry = scrolls
            .entry((table_start, chunk_row_start))
            .or_insert_with(|| {
                let h = ScrollHandle::new();
                if shared_x.abs() > px(0.25) {
                    h.set_offset(point(shared_x, px(0.)));
                }
                (h, shared_x)
            });
        let cur = entry.0.offset();
        if (cur.x - shared_x).abs() > px(0.25) {
            entry.0.set_offset(point(shared_x, cur.y));
        }
        entry.1 = shared_x;
        (entry.0.clone(), shared_x)
    }

    /// 读取指定表格当前的规范横向滚动偏移。
    pub fn current_table_scroll_x(&self, table_start: usize) -> Pixels {
        self.table_scroll_x
            .borrow()
            .get(&table_start)
            .copied()
            .unwrap_or(px(0.))
    }

    /// 读取指定表格当前可用的最大横向可滚动宽度。
    pub fn table_max_scroll_x(&self, table_start: usize) -> Option<Pixels> {
        let scrolls = self.chunk_scrolls.borrow();
        scrolls
            .iter()
            .filter_map(|(&(t, _), (handle, _))| (t == table_start).then(|| handle.max_offset().width))
            .reduce(Pixels::max)
    }

    /// 将新的横向滚动偏移广播到该表格的全部活动分片，若产生实际位移返回 `true`。
    pub fn set_table_scroll_x(&self, table_start: usize, next_x: Pixels) -> bool {
        let mut scrolls = self.chunk_scrolls.borrow_mut();
        let mut shared_map = self.table_scroll_x.borrow_mut();
        let prev_x = shared_map.get(&table_start).copied().unwrap_or(px(0.));
        if (next_x - prev_x).abs() <= px(0.5) {
            return false;
        }
        shared_map.insert(table_start, next_x);
        for (&(t, _), (handle, last_x)) in scrolls.iter_mut() {
            if t == table_start {
                let cur = handle.offset();
                handle.set_offset(point(next_x, cur.y));
                *last_x = next_x;
            }
        }
        true
    }

    pub fn matched_locked_widths(
        &self,
        table_start: usize,
        available_width: f32,
        col_count: usize,
    ) -> Option<Vec<Pixels>> {
        let borrow = self.locked_widths.borrow();
        let locked = borrow.as_ref()?;
        (locked.table_start == table_start
            && locked.col_count == col_count
            && (locked.available_width - available_width).abs() <= 1.0
            && locked.widths.len() == col_count)
            .then(|| locked.widths.clone())
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px, size};

    use super::{DragAxis, ReorderDrag, SlotAnim, TableLayoutFallback, TableMetrics};

    #[test]
    fn row_drag_slots_keep_measured_rows_and_fill_offscreen_gaps() {
        let measured =
            |top, height| Bounds::new(point(px(0.), px(top)), size(px(200.), px(height)));
        let metrics = TableMetrics {
            rows: vec![
                Bounds::default(),
                measured(180., 80.),
                measured(260., 32.),
                Bounds::default(),
                Bounds::default(),
                measured(372., 36.),
                Bounds::default(),
            ],
            ..Default::default()
        };
        let fallback = TableLayoutFallback {
            row_count: metrics.rows.len(),
            default_row_h: 32.,
            ..Default::default()
        };
        let slots = metrics.row_drag_slots(Some(&fallback)).unwrap();
        assert_eq!(
            slots,
            vec![
                (148., 32.),
                (180., 80.),
                (260., 32.),
                (292., 40.),
                (332., 40.),
                (372., 36.),
                (408., 32.)
            ]
        );

        // 可见行的实测中心决定跨位阈值，拖动高行时也按实测高度让位。
        let mut drag = ReorderDrag {
            table: 0,
            axis: DragAxis::Row,
            from: 1,
            target: 1,
            anchor_row: 1,
            start_pos: point(px(0.), px(220.)),
            current_pos: point(px(0.), px(220.)),
            row_heights: slots.iter().map(|&(_, height)| height).collect(),
            anims: vec![SlotAnim::at_rest(0.); slots.len()],
            slots,
            table_width: 200.,
        };
        drag.update_position(point(px(0.), px(260.)));
        assert_eq!(drag.target, 1);
        drag.update_position(point(px(0.), px(277.)));
        assert_eq!(drag.target, 2);
        assert_eq!(drag.anims[2].to, -80.);
    }

    #[test]
    fn reorder_drag_computes_target_and_residual() {
        let mut drag = ReorderDrag {
            table: 0,
            axis: DragAxis::Row,
            from: 0,
            target: 0,
            anchor_row: 0,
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

    #[test]
    fn locked_widths_match_within_tolerance_and_invalidate_on_change() {
        let mut state = super::TableState::default();
        *state.locked_widths.borrow_mut() = Some(super::LockedColWidths {
            table_start: 42,
            available_width: 600.0,
            col_count: 3,
            widths: vec![px(150.), px(200.), px(250.)],
        });
        assert!(state.matched_locked_widths(42, 600.5, 3).is_some());
        assert!(state.matched_locked_widths(42, 602.0, 3).is_none());
        assert!(state.matched_locked_widths(42, 600.0, 4).is_none());
        assert!(state.matched_locked_widths(99, 600.0, 3).is_none());
        state.unlock_widths();
        assert!(state.matched_locked_widths(42, 600.0, 3).is_none());
    }

    #[test]
    fn table_metrics_merges_multiple_chunks_in_same_epoch_and_resets_next_epoch() {
        let mut metrics = super::TableMetrics::default();
        let b0 = gpui::Bounds::new(point(px(10.), px(20.)), gpui::size(px(400.), px(300.)));
        let b1 = gpui::Bounds::new(point(px(10.), px(320.)), gpui::size(px(400.), px(300.)));
        metrics.ensure_epoch(1, 65, 4);
        metrics.merge_table_bounds(b0, 0);
        metrics.merge_viewport_bounds(b0);
        metrics.ensure_epoch(1, 65, 4);
        metrics.merge_table_bounds(b1, 33);
        metrics.merge_viewport_bounds(b1);

        assert_eq!(metrics.chunk_bounds.len(), 2);
        let union = metrics.table_bounds.unwrap();
        assert_eq!(union.top(), px(20.));
        assert_eq!(union.bottom(), px(620.));

        // 切入下一帧时自动重置旧分片边界。
        metrics.ensure_epoch(2, 65, 4);
        assert!(metrics.table_bounds.is_none());
        assert!(metrics.chunk_bounds.is_empty());
    }

    #[test]
    fn chunk_scroll_syncs_horizontal_offset_across_table_chunks() {
        let state = super::TableState::default();
        let (h0, x0) = state.sync_chunk_scroll(100, 0);
        let (h1, x1) = state.sync_chunk_scroll(100, 33);
        assert_eq!(x0, px(0.));
        assert_eq!(x1, px(0.));

        // 模拟用户在第 2 分片横向滚动，第 1 分片应自动对齐到相同 scroll_x。
        h1.set_offset(point(px(-120.), px(0.)));
        let (_, synced_x) = state.sync_chunk_scroll(100, 0);
        assert_eq!(synced_x, px(-120.));
        assert_eq!(h0.offset().x, px(-120.));

        // 通过广播接口更新后，两片均同步至新偏移。
        assert!(state.set_table_scroll_x(100, px(-45.)));
        assert_eq!(h0.offset().x, px(-45.));
        assert_eq!(h1.offset().x, px(-45.));
    }
}
