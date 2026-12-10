use std::{
    cell::RefCell,
    collections::BTreeMap,
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{prelude::*, *};
use pumice_core::{Alignment, Markdown, Selection, Table};

use crate::{
    anim,
    editor::{
        BackTab, Copy, Delete, Down, Enter, Left, Paste, Projection, Right, Tab, Up,
    },
    field::Field,
    icons,
    layout::{self, RenderMode},
    theme::{Theme, metrics},
    workspace::Workspace,
};

type Cell = (usize, usize);

/// GitHub 主题表格继承正文字号与行高。
const GRID_FONT_SIZE: f32 = metrics::BODY_SIZE;
/// 行高按 1.6 倍字号，和正文的行距节奏一致。
const ROW_LINE_H: f32 = metrics::BODY_LINE;
const CELL_PAD_X: f32 = 13.;
const CELL_PAD_Y: f32 = 6.;
const SETTLE_DURATION: Duration = Duration::from_millis(160);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DragAxis {
    Row,
    Column,
}

#[derive(Clone, Copy)]
struct SlotAnim {
    from: f32,
    to: f32,
    started_at: Instant,
    epoch: u64,
}

impl SlotAnim {
    fn at_rest(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            started_at: Instant::now(),
            epoch: 0,
        }
    }

    fn current(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        let progress = (elapsed.as_secs_f32() / anim::REORDER.as_secs_f32()).clamp(0., 1.);
        // 与 anim::eased(anim::REORDER) 一致的 ease_out_quint 采样，用于中途反向衔接。
        let eased = 1. - (1. - progress).powi(5);
        anim::lerp(self.from, self.to, eased)
    }

    fn redirect(&mut self, next_to: f32, now: Instant) {
        if (self.to - next_to).abs() < 0.25 {
            return;
        }
        self.from = self.current(now);
        self.to = next_to;
        self.started_at = now;
        self.epoch += 1;
    }
}

#[derive(Clone)]
struct ReorderDrag {
    table: usize,
    axis: DragAxis,
    from: usize,
    target: usize,
    start_pos: Point<Pixels>,
    current_pos: Point<Pixels>,
    /// 拖拽开始时各槽位（行或列）在屏幕坐标中的 (起始位置, 尺寸)。
    slots: Vec<(f32, f32)>,
    anims: Vec<SlotAnim>,
    /// 捕获整个被拖拽行的元素宽度，用于浮起预览切片。
    table_width: f32,
}

impl ReorderDrag {
    fn delta_along_axis(&self) -> f32 {
        let raw = match self.axis {
            DragAxis::Row => f32::from(self.current_pos.y - self.start_pos.y),
            DragAxis::Column => f32::from(self.current_pos.x - self.start_pos.x),
        };
        let Some(&(first_start, _)) = self.slots.first() else {
            return raw;
        };
        let Some(&(last_start, last_size)) = self.slots.last() else {
            return raw;
        };
        let &(from_start, from_size) = &self.slots[self.from];
        let min_delta = first_start - from_start - from_size * 0.25;
        let max_delta = (last_start + last_size) - (from_start + from_size) + from_size * 0.25;
        raw.clamp(min_delta, max_delta)
    }

    fn compute_target(&self) -> usize {
        let &(from_start, from_size) = &self.slots[self.from];
        let center = from_start + from_size * 0.5 + self.delta_along_axis();
        for (i, &(start, size)) in self.slots.iter().enumerate() {
            if center < start + size * 0.5 {
                return i;
            }
        }
        self.slots.len().saturating_sub(1)
    }

    fn update_position(&mut self, position: Point<Pixels>) {
        self.current_pos = position;
        let next = self.compute_target();
        if next == self.target {
            return;
        }
        let now = Instant::now();
        let dragged_size = self.slots[self.from].1;
        for (i, anim) in self.anims.iter_mut().enumerate() {
            if i == self.from {
                continue;
            }
            let desired = if self.from < next && self.from < i && i <= next {
                -dragged_size
            } else if next < self.from && next <= i && i < self.from {
                dragged_size
            } else {
                0.0
            };
            anim.redirect(desired, now);
        }
        self.target = next;
    }

    fn residual_settle(&self) -> f32 {
        let &(from_start, _) = &self.slots[self.from];
        let &(target_start, _) = &self.slots[self.target];
        self.delta_along_axis() - (target_start - from_start)
    }
}

#[derive(Clone, Copy)]
struct SettleAnim {
    table: usize,
    axis: DragAxis,
    index: usize,
    from_offset: f32,
    epoch: u64,
}

#[derive(Default, Clone)]
struct TableMetrics {
    table_bounds: Option<Bounds<Pixels>>,
    rows: Vec<Bounds<Pixels>>,
    cols: Vec<Bounds<Pixels>>,
}

#[derive(Default)]
pub struct GridState {
    selected: Option<GridSelection>,
    /// 显式要求「显示表格源码」的表格（按表格起点）。默认始终显示网格。
    source_tables: std::collections::BTreeSet<usize>,
    edit: Option<Entity<Field>>,
    edit_cell: Option<Cell>,
    widths: BTreeMap<usize, Vec<Pixels>>,
    scrolls: RefCell<BTreeMap<usize, ScrollHandle>>,
    dragging: bool,
    resize: Option<(usize, usize, Pixels, Pixels)>,
    hover_cell: Option<(usize, usize, usize)>,
    hover_row_handle: Option<(usize, usize)>,
    hover_col_handle: Option<(usize, usize)>,
    hover_resize: Option<(usize, usize)>,
    reorder: Option<ReorderDrag>,
    settle: Option<SettleAnim>,
    settle_epoch: u64,
    toolbar_gen: u64,
    metrics: Rc<RefCell<BTreeMap<usize, TableMetrics>>>,
    focus: Option<FocusHandle>,
}

impl GridState {
    /// 表格是否处于选中或拖拽状态，供 Esc 分层关闭使用。
    pub fn is_active(&self) -> bool {
        self.selected.is_some() || self.reorder.is_some()
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Workspace>) {
        if let Some(field) = &self.edit {
            let override_color = self.edit_cell.map(|(row, col)| {
                if row == 0 || col == 0 {
                    theme.text
                } else {
                    theme.text_2
                }
            });
            field.update(cx, |field, cx| {
                field.set_text_color_override(override_color);
                field.set_theme(theme, cx);
            });
        }
    }
}

#[derive(Clone, Copy)]
struct GridSelection {
    start: usize,
    end: usize,
    anchor: Cell,
    head: Cell,
}

/// 悬浮工具栏锚点元素：使用 GPUI deferred 层脱离列表裁剪，同时避让标题栏与状态栏。
struct FloatingToolbarPin {
    child: Option<AnyElement>,
}

impl FloatingToolbarPin {
    fn new(child: impl IntoElement) -> Self {
        Self {
            child: Some(child.into_any_element()),
        }
    }
}

impl Element for FloatingToolbarPin {
    type RequestLayoutState = LayoutId;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let child_layout = self.child.as_mut().unwrap().request_layout(window, cx);
        let style = Style {
            position: Position::Absolute,
            ..Style::default()
        };
        let layout_id = window.request_layout(style, [child_layout], cx);
        (layout_id, child_layout)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _: &mut App,
    ) {
        let Some(child) = self.child.take() else {
            return;
        };
        let child_bounds = window.layout_bounds(*child_layout);
        let viewport = window.viewport_size();
        let top_limit = px(metrics::TITLEBAR_H + 8.);
        let bottom_limit = (viewport.height - px(metrics::STATUSBAR_H + 8.)).max(top_limit);
        let right_limit = (viewport.width - px(10.)).max(px(10.));

        let mut desired_x = bounds.origin.x;
        let mut desired_y = bounds.origin.y - child_bounds.size.height - px(6.);

        if desired_x + child_bounds.size.width > right_limit {
            desired_x = (right_limit - child_bounds.size.width).max(px(8.));
        }
        if desired_x < px(8.) {
            desired_x = px(8.);
        }
        if desired_y < top_limit {
            desired_y = top_limit;
        }
        if desired_y + child_bounds.size.height > bottom_limit {
            desired_y = (bottom_limit - child_bounds.size.height).max(top_limit);
        }

        let offset = point(desired_x.round(), desired_y.round());
        window.defer_draw(child, offset - child_bounds.origin + window.element_offset(), 2);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

impl IntoElement for FloatingToolbarPin {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// 图片占位：路径无法解析或解码失败时，把 alt 与原始路径都显示出来，
/// 用户至少能判断是路径错了还是文件坏了。
fn picture_placeholder(theme: Theme, alt: &str, target: &str, w: Pixels, h: Pixels) -> AnyElement {
    div()
        .w(w)
        .h(h)
        .rounded(px(6.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.panel_bg)
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(3.))
        .px(px(10.))
        .text_size(px(12.5))
        .text_color(theme.text_3)
        .child(if alt.trim().is_empty() {
            "图片无法显示".to_owned()
        } else {
            alt.to_owned()
        })
        .child(
            div()
                .text_size(px(11.5))
                .text_color(theme.text_3)
                .child(target.to_owned()),
        )
        .into_any_element()
}

impl Workspace {
    pub fn decorations(
        &self,
        mut line: Div,
        span: Range<usize>,
        revealed: &[Range<usize>],
        width: Pixels,
        theme: &Theme,
        syntax: &Markdown,
        entity: &Entity<Self>,
    ) -> Div {
        let pictures = &syntax.pictures[syntax
            .pictures
            .partition_point(|item| item.range.start < span.start)..];
        for picture in pictures
            .iter()
            .take_while(|item| item.range.start < span.end)
        {
            // 揭示态（光标在图片语法里）继续显示源码，避免与编辑冲突。
            if !picture.block && revealed.contains(&picture.range) {
                continue;
            }
            let path = self.picture(&picture.target);
            let size = path.as_deref().and_then(|path| self.picture_size(path));
            let (w, h) = layout::picture_box(
                size,
                f32::from(width),
                layout::PICTURE_MAX_H,
                !picture.block,
            );
            let selected = self.selected_picture == Some(picture.range.start);
            let owner = entity.clone();
            let start = picture.range.start;
            let alt=picture.alt_range(&self.editor.view().0.slice(picture.range.clone()));
            let mut frame = div()
                .id(("picture", start))
                .relative()
                .w(px(w))
                .h(px(h))
                .rounded(px(6.))
                // 加载态占位：解码完成前先占住最终尺寸，避免排版跳动。
                .bg(theme.panel_bg)
                .overflow_hidden()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    // 先选中替代文字，元信息栏与下方图片使用同一源文位置。
                    owner.update(cx, |this, cx| {
                        this.selected_picture = Some(start);
                        if let Some(r)=&alt{this.editor.selection=pumice_core::Selection{anchor:r.start,head:r.end};}
                        this.editor.focus.focus(window);
                        cx.notify();
                    });
                });
            if selected {
                frame = frame
                    .border_2()
                    .border_color(theme.accent);
            }
            let image = match path {
                Some(path) => {
                    let theme = *theme;
                    let alt = picture.alt.clone();
                    let target = picture.target.clone();
                    img(path)
                        .w(px(w))
                        .h(px(h))
                        .object_fit(ObjectFit::Contain)
                        .with_fallback(move || {
                            picture_placeholder(theme, &alt, &target, px(w), px(h))
                        })
                        .into_any_element()
                }
                None => picture_placeholder(*theme, &picture.alt, &picture.target, px(w), px(h)),
            };
            let frame = frame.child(image).into_any_element();
            line = line.child(if picture.block {
                // 块级图片在正文列内居中，前后间距由外层块外边距折叠统一提供。
                div()
                    .w_full()
                    .flex()
                    .justify_center()
                    .child(frame)
            } else {
                // 行内图片跟随文字左对齐，尺寸已被行高上限压住。
                div()
                    .w_full()
                    .flex()
                    .justify_start()
                    .py(px(2.))
                    .child(frame)
            });
        }
        line
    }

    pub(crate) fn hit_table_offset(&self, pos: Point<Pixels>, anchor: usize) -> Option<usize> {
        if self.editor.source {
            return None;
        }
        let (doc, _) = self.editor.view();
        let syntax = self.editor.view_syntax()?;
        let metrics = self.grid.metrics.borrow();
        for (&table_start, entry) in metrics.iter() {
            let Some(tb) = entry.table_bounds else {
                continue;
            };
            if pos.y < tb.top() || pos.y > tb.bottom() || entry.rows.is_empty() {
                continue;
            }
            let table_idx = syntax
                .tables
                .partition_point(|table| table.start < table_start);
            let Some(table_range) = syntax
                .tables
                .get(table_idx)
                .filter(|table| table.start == table_start)
            else {
                continue;
            };
            let row_ix = entry
                .rows
                .iter()
                .position(|bounds| pos.y <= bounds.bottom())
                .unwrap_or_else(|| entry.rows.len() - 1);
            let col_ix = entry
                .cols
                .iter()
                .position(|bounds| pos.x <= bounds.right())
                .unwrap_or_else(|| entry.cols.len().saturating_sub(1));
            let spans = Table::cell_spans(&doc.slice(table_range.clone()));
            let cell_span = spans.get(row_ix).and_then(|row| row.get(col_ix))?;
            let offset = if anchor <= table_range.start {
                table_range.start + cell_span.end
            } else {
                table_range.start + cell_span.start
            };
            return Some(offset.min(table_range.end));
        }
        None
    }

    pub fn grid_for_row(
        &self,
        row: usize,
        line: Range<usize>,
        width: Pixels,
        entity: &Entity<Self>,
    ) -> Option<AnyElement> {
        if self.editor.source {
            return None;
        }
        // 组合态沿用平移后的解析结果，表格在输入法预编辑期间保持网格形态。
        let source = self.editor.view().0;
        let active = self
            .grid
            .selected
            .map(|selection| selection.start..selection.end);
        let range = if let Some(syntax) = self.editor.view_syntax() {
            let tables = &syntax.tables;
            tables.get(tables.partition_point(|table| table.end <= line.start))?
        } else {
            active.as_ref().filter(|range| range.end > line.start)?
        };
        if range.start >= line.end {
            return None;
        }
        // 光标进入表格不再回退源码：网格是默认形态，源码是显式开关。
        if self.grid.source_tables.contains(&range.start) {
            return None;
        }
        let selected = self
            .grid
            .selected
            .filter(|selection| selection.start == range.start);
        let start_line = source.line_at(range.start);
        if let Some(table) = Table::parse(&source.slice(range.clone())) {
            if row == start_line {
                let gap_before =
                    layout::collapsed_gap_before(self.editor.view_syntax(), source, start_line);
                let top_pad = if start_line == 0 {
                    metrics::DOC_PAD_TOP + gap_before
                } else {
                    gap_before
                };
                Some(self.grid_view(range.clone(), table, selected, width, top_pad, entity))
            } else {
                Some(div().h_0().into_any_element())
            }
        } else {
            None
        }
    }

    fn grid_col_widths(&self, start: usize, columns: usize, width: Pixels) -> Vec<Pixels> {
        let default_w =
            ((width - px(2.)) / columns.max(1) as f32).clamp(px(110.), px(230.));
        let saved = self.settings.table_widths.get(&self.table_key(start));
        (0..columns)
            .map(|col| {
                self.grid
                    .widths
                    .get(&start)
                    .and_then(|widths| widths.get(col))
                    .copied()
                    .or_else(|| saved.and_then(|widths| widths.get(col)).map(|w| px(*w)))
                    .unwrap_or(default_w)
            })
            .collect()
    }

    /// 列宽的持久化键：文档路径（未命名文档用空串）+ 表格在文档中的序号。
    fn table_key(&self, start: usize) -> String {
        let index = self
            .editor
            .analysis()
            .and_then(|syntax| syntax.tables.iter().position(|table| table.start == start))
            .unwrap_or(0);
        let path = self
            .path
            .as_deref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        format!("{path}#{index}")
    }

    /// 把当前会话的列宽写回设置，跨会话保留用户拖出来的列宽。
    fn save_table_widths(&mut self, start: usize, cx: &mut Context<Self>) {
        let Some(widths) = self.grid.widths.get(&start) else {
            return;
        };
        let key = self.table_key(start);
        let values: Vec<f32> = widths.iter().map(|w| f32::from(*w)).collect();
        if self.settings.table_widths.get(&key) == Some(&values) {
            return;
        }
        self.settings.table_widths.insert(key, values);
        self.persist_settings(cx);
    }

    fn grid_view(
        &self,
        range: Range<usize>,
        table: Table,
        selected: Option<GridSelection>,
        width: Pixels,
        top_pad: f32,
        entity: &Entity<Self>,
    ) -> AnyElement {
        let start = range.start;
        let theme = self.theme;
        let columns = table.alignment.len();
        let row_count = table.rows.len();
        let col_widths = self.grid_col_widths(start, columns, width);
        let total_inner_w = col_widths.iter().copied().fold(px(0.), |acc, w| acc + w);

        let scroll_handle = self
            .grid
            .scrolls
            .borrow_mut()
            .entry(start)
            .or_default()
            .clone();
        let scroll_x = scroll_handle.offset().x;

        let active_reorder = self
            .grid
            .reorder
            .as_ref()
            .filter(|drag| drag.table == start);
        let active_settle = self
            .grid
            .settle
            .as_ref()
            .filter(|settle| settle.table == start);

        let metrics_ref = self.grid.metrics.clone();
        let mut table_rows_el = div()
            .relative()
            .w(total_inner_w.max(width - px(2.)))
            .flex()
            .flex_col();

        // 记录整张表格与各行列实时包围盒，供拖拽快照与悬浮控制使用。
        table_rows_el = table_rows_el.child(
            canvas(
                move |bounds, _, _| bounds,
                move |bounds, _, _, _| {
                    let mut map = metrics_ref.borrow_mut();
                    let entry = map.entry(start).or_default();
                    entry.table_bounds = Some(bounds);
                    entry.rows.resize(row_count, Bounds::default());
                    entry.cols.resize(columns, Bounds::default());
                },
            )
            .absolute()
            .inset_0(),
        );

        let owner_for_hover_clear = entity.clone();
        let mut scroll_box = div()
            .id(("table", start))
            .w_full()
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.window_bg)
            .overflow_x_scroll()
            .track_scroll(&scroll_handle)
            .text_size(px(GRID_FONT_SIZE))
            .line_height(px(ROW_LINE_H))
            .cursor(CursorStyle::Arrow)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_hover(move |hovered, _, cx| {
                if !hovered {
                    owner_for_hover_clear.update(cx, |this, cx| {
                        if this.grid.hover_cell.is_some_and(|(t, _, _)| t == start) {
                            this.grid.hover_cell = None;
                            cx.notify();
                        }
                    });
                }
            });

        if selected.is_some()
            && let Some(focus) = &self.grid.focus
        {
            scroll_box = scroll_box.track_focus(focus).key_context("Editor");
        }
        if selected.is_some() {
            let owner = entity.clone();
            scroll_box = scroll_box
                .on_action({
                    let owner = owner.clone();
                    move |_: &Enter, window, cx| {
                        owner.update(cx, |this, cx| this.grid_enter(window, cx))
                    }
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &Tab, window, cx| {
                        owner.update(cx, |this, cx| this.grid_tab(false, window, cx))
                    }
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &BackTab, window, cx| {
                        owner.update(cx, |this, cx| this.grid_tab(true, window, cx))
                    }
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &Up, window, cx| {
                        owner.update(cx, |this, cx| this.grid_arrow(-1, 0, window, cx))
                    }
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &Down, window, cx| {
                        owner.update(cx, |this, cx| this.grid_arrow(1, 0, window, cx))
                    }
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &Left, window, cx| {
                        owner.update(cx, |this, cx| this.grid_arrow(0, -1, window, cx))
                    }
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &Right, window, cx| {
                        owner.update(cx, |this, cx| this.grid_arrow(0, 1, window, cx))
                    }
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &Paste, window, cx| {
                        owner.update(cx, |this, cx| this.grid_paste(window, cx))
                    }
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &Copy, _, cx| owner.update(cx, |this, cx| this.grid_copy(cx))
                })
                .on_action({
                    let owner = owner.clone();
                    move |_: &Delete, window, cx| {
                        owner.update(cx, |this, cx| {
                            this.grid_change(window, cx, |table, selection| {
                                for row in selection.anchor.0.min(selection.head.0)
                                    ..=selection.anchor.0.max(selection.head.0)
                                {
                                    for column in selection.anchor.1.min(selection.head.1)
                                        ..=selection.anchor.1.max(selection.head.1)
                                    {
                                        if let Some(cell) =
                                            table.rows.get_mut(row).and_then(|r| r.get_mut(column))
                                        {
                                            cell.clear();
                                        }
                                    }
                                }
                            });
                        })
                    }
                });
        }

        // 计算用于自适应铺满宽度的最后一列扩展量，不改变基础列宽比例。
        let min_table_w = width - px(2.);
        let extra_last_w = (min_table_w - total_inner_w).max(px(0.));
        let (doc_view, doc_selection) = self.editor.view();
        let syntax = self.editor.view_syntax();
        let doc_sel = (!self.editor.source)
            .then(|| doc_selection.range())
            .filter(|sel| !sel.is_empty() && sel.start < range.end && range.start < sel.end);
        let cell_spans = Table::cell_spans(&doc_view.slice(range.clone()));

        for (row_index, cells) in table.rows.iter().enumerate() {
            let is_dragged_row =
                active_reorder.is_some_and(|d| d.axis == DragAxis::Row && d.from == row_index);
            let is_last_row = row_index + 1 == row_count;
            let row_metrics_ref = self.grid.metrics.clone();

            let mut row_el = div()
                .id(("grid-row", row_index))
                .relative()
                .flex()
                .w_full()
                .when(!is_last_row, |el| el.border_b_1().border_color(theme.border))
                .when(row_index == 0, |el| {
                    el.bg(theme.head_bg)
                        .rounded_t(px(7.))
                        .text_color(theme.text)
                        .font_weight(FontWeight::BOLD)
                })
                .when(row_index > 0, |el| {
                    el.bg(if row_index % 2 == 0 {theme.table_stripe}else{theme.window_bg}).when(is_last_row, |el| el.rounded_b(px(7.)))
                })
                .child(
                    canvas(
                        move |bounds, _, _| bounds,
                        move |bounds, _, _, _| {
                            let mut map = row_metrics_ref.borrow_mut();
                            let entry = map.entry(start).or_default();
                            if entry.rows.len() <= row_index {
                                entry.rows.resize(row_index + 1, Bounds::default());
                            }
                            entry.rows[row_index] = bounds;
                        },
                    )
                    .absolute()
                    .inset_0(),
                );

            for (column, cell) in cells.iter().enumerate() {
                let cell_id = (row_index, column);
                let is_last_col = column + 1 == columns;
                let base_w = col_widths[column];
                let cell_width = if is_last_col {
                    base_w + extra_last_w
                } else {
                    base_w
                };
                let alignment = table.alignment.get(column).copied().unwrap_or(Alignment::None);
                let is_dragged_col = active_reorder
                    .is_some_and(|d| d.axis == DragAxis::Column && d.from == column);
                let cell_metrics_ref = self.grid.metrics.clone();

                let cell_span = cell_spans
                    .get(row_index)
                    .and_then(|row| row.get(column))
                    .map(|span| (range.start + span.start)..(range.start + span.end));
                let mut cell_el = self.render_cell(
                    &range,
                    cell_id,
                    cell,
                    cell_span.as_ref(),
                    syntax,
                    doc_sel.as_ref(),
                    cell_width,
                    columns,
                    alignment,
                    selected,
                    is_dragged_col,
                    row_index == 0,
                    is_last_row,
                    is_last_col,
                    entity,
                    row_index == 0,
                );

                if row_index == 0 {
                    cell_el = cell_el.child(
                        canvas(
                            move |bounds, _, _| bounds,
                            move |bounds, _, _, _| {
                                let mut map = cell_metrics_ref.borrow_mut();
                                let entry = map.entry(start).or_default();
                                if entry.cols.len() <= column {
                                    entry.cols.resize(column + 1, Bounds::default());
                                }
                                entry.cols[column] = bounds;
                            },
                        )
                        .absolute()
                        .inset_0(),
                    );
                }

                // 列拖拽期间非被拖列的水平平滑让位动画。
                let rendered_cell: AnyElement = if let Some(drag) = active_reorder
                    && drag.axis == DragAxis::Column
                {
                    if is_dragged_col {
                        div()
                            .w(cell_width)
                            .flex_shrink_0()
                            .min_h(px(ROW_LINE_H + CELL_PAD_Y * 2.))
                            .bg(theme.accent_soft)
                            .when(column > 0, |el| el.border_l_1().border_color(theme.border))
                            .into_any_element()
                    } else if let Some(slot) = drag.anims.get(column).copied() {
                        let anim_id: SharedString =
                            format!("col-shift:{start}:{row_index}:{column}:{}", slot.epoch).into();
                        cell_el
                            .with_animation(
                                anim_id,
                                anim::eased(anim::REORDER),
                                move |el, delta| {
                                    let x = anim::lerp(slot.from, slot.to, delta);
                                    el.left(px(x))
                                },
                            )
                            .into_any_element()
                    } else {
                        cell_el.into_any_element()
                    }
                } else if active_reorder.is_none()
                    && let Some(settle) = active_settle
                    && settle.axis == DragAxis::Column
                    && settle.index == column
                {
                    let from_x = settle.from_offset;
                    let settle_id: SharedString =
                        format!("col-settle:{start}:{row_index}:{column}:{}", settle.epoch).into();
                    cell_el
                        .with_animation(
                            settle_id,
                            anim::eased(SETTLE_DURATION),
                            move |el, delta| el.left(px(from_x * (1. - delta))),
                        )
                        .into_any_element()
                } else {
                    cell_el.into_any_element()
                };

                row_el = row_el.child(rendered_cell);
            }

            // 行拖拽期间非被拖行的垂直平滑让位与占位空隙。
            let rendered_row: AnyElement = if let Some(drag) = active_reorder
                && drag.axis == DragAxis::Row
            {
                if is_dragged_row {
                    let placeholder_h = drag
                        .slots
                        .get(row_index)
                        .map_or(px(ROW_LINE_H + CELL_PAD_Y * 2.), |s| px(s.1));
                    div()
                        .w_full()
                        .h(placeholder_h)
                        .bg(theme.accent_soft)
                        .border_y_1()
                        .border_color(crate::theme::fade(theme.accent, 0.35))
                        .into_any_element()
                } else if let Some(slot) = drag.anims.get(row_index).copied() {
                    let anim_id: SharedString =
                        format!("row-shift:{start}:{row_index}:{}", slot.epoch).into();
                    row_el
                        .with_animation(anim_id, anim::eased(anim::REORDER), move |el, delta| {
                            let y = anim::lerp(slot.from, slot.to, delta);
                            el.top(px(y))
                        })
                        .into_any_element()
                } else {
                    row_el.into_any_element()
                }
            } else if active_reorder.is_none()
                && let Some(settle) = active_settle
                && settle.axis == DragAxis::Row
                && settle.index == row_index
            {
                let from_y = settle.from_offset;
                let settle_id: SharedString =
                    format!("row-settle:{start}:{row_index}:{}", settle.epoch).into();
                row_el
                    .with_animation(
                        settle_id,
                        anim::eased(SETTLE_DURATION),
                        move |el, delta| el.top(px(from_y * (1. - delta))),
                    )
                    .into_any_element()
            } else {
                row_el.into_any_element()
            };

            table_rows_el = table_rows_el.child(rendered_row);
        }

        // 列宽调节竖线命中区：放在 table_rows_el 内部，横跨全表高度且 0px 占位。
        if active_reorder.is_none() {
            let mut x_acc = px(0.);
            for (column, &col_w) in col_widths.iter().enumerate() {
                let is_last_col = column + 1 == columns;
                x_acc += if is_last_col {
                    col_w + extra_last_w
                } else {
                    col_w
                };
                let hovered_line = self.grid.hover_resize == Some((start, column))
                    || self.grid.resize.is_some_and(|(t, c, _, _)| t == start && c == column);
                let owner_down = entity.clone();
                let owner_hover = entity.clone();
                let line_left = x_acc - px(4.);
                let resize_id: SharedString = format!("col-resize:{start}:{column}").into();
                table_rows_el = table_rows_el.child(
                    div()
                        .id(resize_id)
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(line_left)
                        .w(px(8.))
                        .flex()
                        .justify_center()
                        .cursor(CursorStyle::ResizeLeftRight)
                        .on_hover(move |hovered, _, cx| {
                            owner_hover.update(cx, |this, cx| {
                                let next = hovered.then_some((start, column));
                                if this.grid.hover_resize != next {
                                    this.grid.hover_resize = next;
                                    cx.notify();
                                }
                            });
                        })
                        .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                            cx.stop_propagation();
                            owner_down.update(cx, |this, cx| {
                                this.grid.resize = Some((start, column, event.position.x, col_w));
                                cx.notify();
                            });
                        })
                        .child(
                            div()
                                .w(px(2.))
                                .h_full()
                                .when(hovered_line, |el| el.bg(theme.accent)),
                        ),
                );
            }
        }

        scroll_box = scroll_box.child(table_rows_el);

        let mut table_shell = div().relative().w(width).child(scroll_box);

        // 边缘抓手：不占布局空间，仅在悬停对应行/列或拖拽中显示。
        if active_reorder.is_none() && self.grid.resize.is_none() {
            let metrics_snapshot = self.grid.metrics.borrow().get(&start).cloned();
            if let Some(metrics) = metrics_snapshot
                && let Some(table_bounds) = metrics.table_bounds
            {
                let active_row = self
                    .grid
                    .hover_cell
                    .filter(|(t, _, _)| *t == start)
                    .map(|(_, r, _)| r)
                    .or_else(|| {
                        self.grid
                            .hover_row_handle
                            .filter(|(t, _)| *t == start)
                            .map(|(_, r)| r)
                    });
                if let Some(r) = active_row
                    && let Some(row_bounds) = metrics.rows.get(r)
                    && row_bounds.size.height > px(0.)
                {
                    let top_rel = row_bounds.top() - table_bounds.top()
                        + (row_bounds.size.height - px(22.)) * 0.5;
                    table_shell = table_shell.child(self.row_drag_handle(
                        start,
                        r,
                        top_rel,
                        entity,
                    ));
                }

                let active_col = self
                    .grid
                    .hover_cell
                    .filter(|(t, _, _)| *t == start)
                    .map(|(_, _, c)| c)
                    .or_else(|| {
                        self.grid
                            .hover_col_handle
                            .filter(|(t, _)| *t == start)
                            .map(|(_, c)| c)
                    });
                if let Some(c) = active_col
                    && let Some(&col_w) = col_widths.get(c)
                {
                    let mut col_x = px(0.);
                    for w in &col_widths[..c] {
                        col_x += *w;
                    }
                    let actual_w = if c + 1 == columns {
                        col_w + extra_last_w
                    } else {
                        col_w
                    };
                    let center_x = col_x + scroll_x + actual_w * 0.5;
                    if center_x >= px(8.) && center_x <= width - px(8.) {
                        table_shell = table_shell.child(self.col_drag_handle(
                            start,
                            c,
                            center_x - px(13.),
                            entity,
                        ));
                    }
                }
            }
        }

        // 拖拽中的浮动行 / 列视觉预览切片。
        if let Some(drag) = active_reorder {
            table_shell = table_shell.child(self.render_drag_preview(
                &table,
                &col_widths,
                extra_last_w,
                scroll_x,
                drag,
            ));
        }

        // 左上角悬浮工具栏：脱离布局流且在 deferred 层绘制，永不挤压文档且不被裁剪。
        if selected.is_some()
            && active_reorder.is_none()
            && !self.show_settings
            && !self.palette_open
            && let Some(selection) = selected
            && let Some(toolbar) = self.grid_floating_toolbar(&range, &table, selection, entity)
        {
            table_shell = table_shell.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_0()
                    .child(FloatingToolbarPin::new(toolbar)),
            );
        }

        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .when(top_pad > 0., |el| el.pt(px(top_pad)))
            .child(table_shell)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_cell(
        &self,
        range: &Range<usize>,
        cell_id: Cell,
        cell: &str,
        cell_span: Option<&Range<usize>>,
        syntax: Option<&Markdown>,
        doc_sel: Option<&Range<usize>>,
        cell_width: Pixels,
        columns: usize,
        alignment: Alignment,
        selected: Option<GridSelection>,
        is_dragged_col: bool,
        is_header: bool,
        is_last_row: bool,
        is_last_col: bool,
        entity: &Entity<Self>,
        is_first_row: bool,
    ) -> Stateful<Div> {
        let start = range.start;
        let (row_index, column) = cell_id;
        let theme = self.theme;
        let min_r = selected.map_or(usize::MAX, |s| s.anchor.0.min(s.head.0));
        let max_r = selected.map_or(0, |s| s.anchor.0.max(s.head.0));
        let min_c = selected.map_or(usize::MAX, |s| s.anchor.1.min(s.head.1));
        let max_c = selected.map_or(0, |s| s.anchor.1.max(s.head.1));

        let in_selection = selected.is_some()
            && (min_r..=max_r).contains(&row_index)
            && (min_c..=max_c).contains(&column);
        let is_multi_selection =
            selected.is_some_and(|s| s.anchor != s.head) && in_selection;
        let is_active_cell = selected.is_some_and(|s| s.head == cell_id);
        let is_editing_here =
            is_active_cell && self.grid.edit.is_some() && self.grid.edit_cell == Some(cell_id);

        let text_color = if is_header || column == 0 {
            theme.text
        } else {
            theme.text_2
        };

        let cell_key: SharedString =
            format!("cell:{start}:{}", row_index * columns.max(1) + column).into();
        let mut element = div()
            .id(cell_key)
            .relative()
            .w(cell_width)
            .flex_shrink_0()
            .min_h(px(ROW_LINE_H + CELL_PAD_Y * 2.))
            .when(column > 0, |el| el.border_l_1().border_color(theme.border))
            .px(px(CELL_PAD_X))
            .py(px(CELL_PAD_Y))
            .text_color(text_color)
            .cursor(CursorStyle::IBeam)
            .when(is_multi_selection, |el| el.bg(theme.selected))
            .when(is_active_cell && !is_multi_selection, |el| {
                el.bg(crate::theme::fade(theme.accent, if theme.dark { 0.11 } else { 0.06 }))
            })
            .when(is_header && column == 0, |el| el.rounded_tl(px(7.)))
            .when(is_header && is_last_col, |el| el.rounded_tr(px(7.)))
            .when(is_last_row && column == 0, |el| el.rounded_bl(px(7.)))
            .when(is_last_row && is_last_col, |el| el.rounded_br(px(7.)));

        let owner_hover = entity.clone();
        element = element.on_hover(move |hovered, _, cx| {
            let hovered = *hovered;
            owner_hover.update(cx, |this, cx| {
                if hovered {
                    if this.grid.hover_cell != Some((start, row_index, column)) {
                        this.grid.hover_cell = Some((start, row_index, column));
                        cx.notify();
                    }
                } else if this.grid.hover_cell == Some((start, row_index, column)) {
                    this.grid.hover_cell = None;
                    cx.notify();
                }
            });
        });

        let range_clone = range.clone();
        let owner_down = entity.clone();
        let owner_move = entity.clone();
        element = element
            .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                let extend = event.modifiers.shift;
                let click_pos = event.position;
                let click_count = event.click_count;
                owner_down.update(cx, |this, cx| {
                    this.grid_select(range_clone.clone(), cell_id, extend, window, cx);
                    this.grid.dragging = true;
                    if !extend {
                        this.grid_enter_at(
                            cell_id,
                            if is_first_row {
                                FontWeight::BOLD
                            } else {
                                FontWeight::NORMAL
                            },
                            text_color,
                            alignment,
                            Some(click_pos),
                            click_count >= 2,
                            window,
                            cx,
                        );
                    }
                });
            })
            .on_mouse_move(move |event: &MouseMoveEvent, window, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                owner_move.update(cx, |this, cx| {
                    let field_dragging = this
                        .grid
                        .edit
                        .as_ref()
                        .is_some_and(|edit| edit.read(cx).is_dragging());
                    if !(this.grid.dragging || field_dragging) {
                        return;
                    }
                    let Some(selected) = &mut this.grid.selected else {
                        return;
                    };
                    if selected.start != start {
                        return;
                    }
                    if cell_id == selected.anchor && selected.head == selected.anchor {
                        if let Some(edit) = &this.grid.edit {
                            edit.update(cx, |field, cx| field.drag_to(event.position, cx));
                        }
                        return;
                    }
                    // 拖出起始格进入其它单元格：提交单格编辑并无缝切换为多格框选。
                    if this.grid.edit.is_some() {
                        this.grid_commit(window, cx);
                    }
                    this.grid.dragging = true;
                    if let Some(selected) = &mut this.grid.selected
                        && selected.start == start
                        && selected.head != cell_id
                    {
                        selected.head = cell_id;
                        cx.notify();
                    }
                });
            });

        if is_editing_here && let Some(field) = &self.grid.edit {
            element = element.child(field.clone());
        } else if !is_dragged_col {
            let aligned = if let Some(span) = cell_span {
                let doc = self.editor.view().0;
                let raw = doc.slice(span.clone());
                let mut projection = Projection::new(
                    &raw,
                    span.start,
                    syntax,
                    &[],
                    None,
                    RenderMode::Live,
                    false,
                    &[],
                    None,
                    None,
                    &theme,
                    &[],
                    None,
                );
                projection.apply_cell_styling(text_color, is_header, doc_sel, &theme);
                let mut box_el = div()
                    .w_full()
                    .min_h(px(ROW_LINE_H))
                    .line_height(px(ROW_LINE_H))
                    .text_size(px(GRID_FONT_SIZE))
                    .when(alignment == Alignment::Center, |el| el.text_center())
                    .when(alignment == Alignment::Right, |el| el.text_right());
                if !projection.display.is_empty() {
                    box_el = box_el.child(
                        StyledText::new(projection.display).with_runs(projection.runs),
                    );
                }
                box_el
            } else {
                let text = cell.replace("\\|", "|");
                div()
                    .w_full()
                    .min_h(px(ROW_LINE_H))
                    .line_height(px(ROW_LINE_H))
                    .flex()
                    .items_center()
                    .when(alignment == Alignment::Center, |el| el.justify_center())
                    .when(alignment == Alignment::Right, |el| el.justify_end())
                    .child(text)
            };
            element = element.child(aligned);
        }

        // 零布局占位的选中框叠加层。
        if is_active_cell && !is_multi_selection {
            element = element.child(
                div()
                    .absolute()
                    .inset_0()
                    .border_1()
                    .border_color(theme.accent)
                    .when(is_header && column == 0, |el| el.rounded_tl(px(7.)))
                    .when(is_header && is_last_col, |el| el.rounded_tr(px(7.)))
                    .when(is_last_row && column == 0, |el| el.rounded_bl(px(7.)))
                    .when(is_last_row && is_last_col, |el| el.rounded_br(px(7.))),
            );
        } else if is_multi_selection {
            let top_edge = row_index == min_r;
            let bottom_edge = row_index == max_r;
            let left_edge = column == min_c;
            let right_edge = column == max_c;
            if top_edge || bottom_edge || left_edge || right_edge {
                element = element.child(
                    div()
                        .absolute()
                        .inset_0()
                        .when(top_edge, |el| el.border_t_1().border_color(theme.accent))
                        .when(bottom_edge, |el| el.border_b_1().border_color(theme.accent))
                        .when(left_edge, |el| el.border_l_1().border_color(theme.accent))
                        .when(right_edge, |el| el.border_r_1().border_color(theme.accent)),
                );
            }
        }

        element
    }

    fn row_drag_handle(
        &self,
        start: usize,
        row_index: usize,
        top_rel: Pixels,
        entity: &Entity<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let owner_hover = entity.clone();
        let owner_down = entity.clone();
        let hovered_handle = self.grid.hover_row_handle == Some((start, row_index));
        let handle_id: SharedString = format!("row-handle:{start}:{row_index}").into();
        let pill = div()
            .id(handle_id)
            .w(px(16.))
            .h(px(22.))
            .rounded(px(5.))
            .flex()
            .items_center()
            .justify_center()
            .bg(if hovered_handle {
                theme.head_bg
            } else {
                theme.panel_bg
            })
            .border_1()
            .border_color(if hovered_handle {
                theme.accent
            } else {
                theme.border_strong
            })
            .text_color(if hovered_handle {
                theme.accent
            } else {
                theme.text_3
            })
            .shadow(vec![BoxShadow {
                color: theme.shadow.into(),
                offset: point(px(0.), px(2.)),
                blur_radius: px(6.),
                spread_radius: px(-2.),
            }])
            .cursor(CursorStyle::OpenHand)
            .child(icons::inherit(icons::GRIP_VERTICAL, 12.))
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                cx.stop_propagation();
                owner_down.update(cx, |this, cx| {
                    this.start_reorder(start, DragAxis::Row, row_index, event.position, window, cx);
                });
            });

        let bridge_id: SharedString = format!("row-handle-bridge:{start}:{row_index}").into();
        let grip_anim_id: SharedString = format!("row-grip-in:{start}:{row_index}").into();
        div()
            .id(bridge_id)
            .absolute()
            .left(px(-24.))
            .top(top_rel - px(4.))
            .w(px(24.))
            .h(px(30.))
            .flex()
            .items_center()
            .justify_start()
            .on_hover(move |hovered, _, cx| {
                owner_hover.update(cx, |this, cx| {
                    let next = hovered.then_some((start, row_index));
                    if this.grid.hover_row_handle != next {
                        this.grid.hover_row_handle = next;
                        cx.notify();
                    }
                });
            })
            .child(pill)
            .with_animation(
                grip_anim_id,
                anim::eased(anim::HOVER),
                move |el, delta| el.opacity(delta),
            )
            .into_any_element()
    }

    fn col_drag_handle(
        &self,
        start: usize,
        col_index: usize,
        left_rel: Pixels,
        entity: &Entity<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let owner_hover = entity.clone();
        let owner_down = entity.clone();
        let hovered_handle = self.grid.hover_col_handle == Some((start, col_index));
        let handle_id: SharedString = format!("col-handle:{start}:{col_index}").into();
        let pill = div()
            .id(handle_id)
            .w(px(26.))
            .h(px(14.))
            .rounded(px(5.))
            .flex()
            .items_center()
            .justify_center()
            .bg(if hovered_handle {
                theme.head_bg
            } else {
                theme.panel_bg
            })
            .border_1()
            .border_color(if hovered_handle {
                theme.accent
            } else {
                theme.border_strong
            })
            .text_color(if hovered_handle {
                theme.accent
            } else {
                theme.text_3
            })
            .shadow(vec![BoxShadow {
                color: theme.shadow.into(),
                offset: point(px(0.), px(2.)),
                blur_radius: px(6.),
                spread_radius: px(-2.),
            }])
            .cursor(CursorStyle::OpenHand)
            .child(icons::inherit(icons::GRIP_HORIZONTAL, 12.))
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                cx.stop_propagation();
                owner_down.update(cx, |this, cx| {
                    this.start_reorder(
                        start,
                        DragAxis::Column,
                        col_index,
                        event.position,
                        window,
                        cx,
                    );
                });
            });

        let bridge_id: SharedString = format!("col-handle-bridge:{start}:{col_index}").into();
        let grip_anim_id: SharedString = format!("col-grip-in:{start}:{col_index}").into();
        div()
            .id(bridge_id)
            .absolute()
            .top(px(-14.))
            .left(left_rel)
            .w(px(26.))
            .h(px(18.))
            .flex()
            .items_start()
            .justify_center()
            .on_hover(move |hovered, _, cx| {
                owner_hover.update(cx, |this, cx| {
                    let next = hovered.then_some((start, col_index));
                    if this.grid.hover_col_handle != next {
                        this.grid.hover_col_handle = next;
                        cx.notify();
                    }
                });
            })
            .child(pill)
            .with_animation(
                grip_anim_id,
                anim::eased(anim::HOVER),
                move |el, delta| el.opacity(delta),
            )
            .into_any_element()
    }

    fn render_drag_preview(
        &self,
        table: &Table,
        col_widths: &[Pixels],
        extra_last_w: Pixels,
        scroll_x: Pixels,
        drag: &ReorderDrag,
    ) -> AnyElement {
        let theme = self.theme;
        let delta = drag.delta_along_axis();
        let columns = table.alignment.len();
        let shadow = vec![
            BoxShadow {
                color: theme.shadow.into(),
                offset: point(px(0.), px(14.)),
                blur_radius: px(32.),
                spread_radius: px(-10.),
            },
            BoxShadow {
                color: rgba(0x00000024).into(),
                offset: point(px(0.), px(2.)),
                blur_radius: px(6.),
                spread_radius: px(0.),
            },
        ];

        match drag.axis {
            DragAxis::Row => {
                let Some(cells) = table.rows.get(drag.from) else {
                    return div().into_any_element();
                };
                let first_top = drag.slots.first().map_or(0., |s| s.0);
                let from_top = drag.slots.get(drag.from).map_or(0., |s| s.0);
                let top_rel = from_top - first_top + delta;
                let mut preview = div()
                    .absolute()
                    .left_0()
                    .top(px(top_rel))
                    .w(px(drag.table_width))
                    .flex()
                    .rounded(px(6.))
                    .overflow_hidden()
                    .bg(if drag.from == 0 {
                        theme.head_bg
                    } else {
                        theme.window_bg
                    })
                    .border_1()
                    .border_color(theme.accent)
                    .opacity(0.96)
                    .shadow(shadow)
                    .cursor(CursorStyle::ClosedHand);

                for (col, cell) in cells.iter().enumerate() {
                    let is_last = col + 1 == columns;
                    let w = col_widths.get(col).copied().unwrap_or(px(120.))
                        + if is_last { extra_last_w } else { px(0.) };
                    let align = table.alignment.get(col).copied().unwrap_or(Alignment::None);
                    let text = cell.replace("\\|", "|");
                    preview = preview.child(
                        div()
                            .w(w)
                            .flex_shrink_0()
                            .px(px(CELL_PAD_X))
                            .py(px(CELL_PAD_Y))
                            .when(col > 0, |el| el.border_l_1().border_color(theme.border))
                            .text_size(px(14.5))
                            .line_height(px(ROW_LINE_H))
                            .when(drag.from == 0, |el| el.font_weight(FontWeight::BOLD))
                            .text_color(if drag.from == 0 || col == 0 {
                                theme.text
                            } else {
                                theme.text_2
                            })
                            .flex()
                            .items_center()
                            .when(align == Alignment::Center, |el| el.justify_center())
                            .when(align == Alignment::Right, |el| el.justify_end())
                            .child(div().max_w_full().truncate().child(text)),
                    );
                }
                preview.into_any_element()
            }
            DragAxis::Column => {
                let first_left = drag.slots.first().map_or(0., |s| s.0);
                let from_left = drag.slots.get(drag.from).map_or(0., |s| s.0);
                let left_rel = from_left - first_left + f32::from(scroll_x) + delta;
                let w = drag.slots.get(drag.from).map_or(px(120.), |s| px(s.1));
                let align = table
                    .alignment
                    .get(drag.from)
                    .copied()
                    .unwrap_or(Alignment::None);
                let mut preview = div()
                    .absolute()
                    .top_0()
                    .left(px(left_rel))
                    .w(w)
                    .flex()
                    .flex_col()
                    .rounded(px(6.))
                    .overflow_hidden()
                    .bg(theme.window_bg)
                    .border_1()
                    .border_color(theme.accent)
                    .opacity(0.96)
                    .shadow(shadow)
                    .cursor(CursorStyle::ClosedHand);

                for (r, row) in table.rows.iter().enumerate() {
                    let cell = row.get(drag.from).map_or("", String::as_str);
                    let text = cell.replace("\\|", "|");
                    let is_last = r + 1 == table.rows.len();
                    preview = preview.child(
                        div()
                            .w_full()
                            .min_h(px(ROW_LINE_H + CELL_PAD_Y * 2.))
                            .px(px(CELL_PAD_X))
                            .py(px(CELL_PAD_Y))
                            .bg(if r == 0 {
                                theme.head_bg
                            } else {
                                theme.window_bg
                            })
                            .when(!is_last, |el| el.border_b_1().border_color(theme.border))
                            .text_size(px(14.5))
                            .line_height(px(ROW_LINE_H))
                            .when(r == 0, |el| el.font_weight(FontWeight::BOLD))
                            .text_color(if r == 0 || drag.from == 0 {
                                theme.text
                            } else {
                                theme.text_2
                            })
                            .flex()
                            .items_center()
                            .when(align == Alignment::Center, |el| el.justify_center())
                            .when(align == Alignment::Right, |el| el.justify_end())
                            .child(div().max_w_full().truncate().child(text)),
                    );
                }
                preview.into_any_element()
            }
        }
    }

    fn grid_floating_toolbar(
        &self,
        range: &Range<usize>,
        table: &Table,
        selection: GridSelection,
        entity: &Entity<Self>,
    ) -> Option<AnyElement> {
        let theme = self.theme;
        let col = selection.head.1.min(table.alignment.len().saturating_sub(1));
        let active_align = table.alignment.get(col).copied().unwrap_or(Alignment::None);
        let can_del_row = table.rows.len() > 1;
        let can_del_col = table.alignment.len() > 1;

        // 统一采用深石板灰悬浮胶囊，兼顾浅/深双主题的高对比度与浮层层次。
        let pill_bg = if theme.dark {
            rgb(0x242933)
        } else {
            rgb(0x262c38)
        };
        let pill_border = rgba(0xffffff16);
        let divider_color = rgba(0xffffff1a);
        let fg_muted = rgb(0x9ea5b3);
        let fg_bright = rgb(0xf2f4f9);
        let hover_bg = rgba(0xffffff14);
        let active_bg = rgba(0x7fa8e02e);
        let active_fg = rgb(0xa9c8f5);

        let align_btn = |id: &'static str, icon: &'static str, target: Alignment| {
            let is_on = active_align == target;
            let owner = entity.clone();
            div()
                .id(id)
                .w(px(26.))
                .h(px(24.))
                .rounded(px(5.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(if is_on { active_fg } else { fg_muted })
                .when(is_on, |el| el.bg(active_bg))
                .hover(move |el| {
                    el.bg(if is_on { active_bg } else { hover_bg })
                        .text_color(if is_on { active_fg } else { fg_bright })
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    owner.update(cx, |this, cx| {
                        this.grid_change(window, cx, |table, selection| {
                            let c = selection.head.1.min(table.alignment.len().saturating_sub(1));
                            let next = if table.alignment[c] == target {
                                Alignment::None
                            } else {
                                target
                            };
                            table.set_alignment(c, next);
                        });
                    });
                })
                .child(icons::inherit(icon, 14.))
        };

        let text_btn = |id: &'static str,
                        label: &'static str,
                        enabled: bool,
                        danger: bool,
                        callback: fn(&mut Workspace, &mut Window, &mut Context<Workspace>)| {
            let owner = entity.clone();
            div()
                .id(id)
                .h(px(24.))
                .px(px(8.))
                .rounded(px(5.))
                .flex()
                .items_center()
                .text_size(px(12.))
                .text_color(fg_muted)
                .when(!enabled, |el| el.opacity(0.38).cursor_default())
                .when(enabled, |el| {
                    el.cursor_pointer().hover(move |el| {
                        if danger {
                            el.bg(rgba(0xc42b1c2e)).text_color(rgb(0xf28b82))
                        } else {
                            el.bg(hover_bg).text_color(fg_bright)
                        }
                    })
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .when(enabled, |el| {
                    el.on_click(move |_, window, cx| {
                        owner.update(cx, |this, cx| callback(this, window, cx));
                    })
                })
                .child(label)
        };

        let sep = || div().w(px(1.)).h(px(14.)).mx(px(4.)).bg(divider_color);

        let table_range = range.clone();
        let owner_del = entity.clone();
        let delete_table_btn = div()
            .id("grid-delete-table")
            .h(px(24.))
            .px(px(8.))
            .rounded(px(5.))
            .flex()
            .items_center()
            .text_size(px(12.))
            .text_color(fg_muted)
            .cursor_pointer()
            .hover(|el| el.bg(rgba(0xc42b1c2e)).text_color(rgb(0xf28b82)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                let range = table_range.clone();
                owner_del.update(cx, |this, cx| this.grid_delete_table(range, window, cx));
            })
            .child("删除表格");

        let bar = div()
            .id("grid-floating-toolbar")
            .flex()
            .items_center()
            .gap(px(2.))
            .px(px(6.))
            .py(px(4.))
            .rounded(px(8.))
            .bg(pill_bg)
            .border_1()
            .border_color(pill_border)
            .shadow(vec![
                BoxShadow {
                    color: rgba(0x00000055).into(),
                    offset: point(px(0.), px(12.)),
                    blur_radius: px(28.),
                    spread_radius: px(-8.),
                },
                BoxShadow {
                    color: rgba(0x00000028).into(),
                    offset: point(px(0.), px(2.)),
                    blur_radius: px(6.),
                    spread_radius: px(0.),
                },
            ])
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(align_btn("grid-align-left", icons::ALIGN_LEFT, Alignment::Left))
            .child(align_btn(
                "grid-align-center",
                icons::ALIGN_CENTER,
                Alignment::Center,
            ))
            .child(align_btn(
                "grid-align-right",
                icons::ALIGN_RIGHT,
                Alignment::Right,
            ))
            .child(sep())
            .child(text_btn(
                "grid-add-row",
                "插入行",
                true,
                false,
                Self::grid_insert_row,
            ))
            .child(text_btn(
                "grid-add-col",
                "插入列",
                true,
                false,
                Self::grid_insert_column,
            ))
            .child(sep())
            .child(text_btn(
                "grid-del-row",
                "删除行",
                can_del_row,
                true,
                Self::grid_remove_row,
            ))
            .child(text_btn(
                "grid-del-col",
                "删除列",
                can_del_col,
                true,
                Self::grid_remove_column,
            ))
            .child(sep())
            .child(text_btn(
                "grid-source",
                "源码",
                true,
                false,
                Self::grid_toggle_source,
            ))
            .child(delete_table_btn);

        Some(
            bar.with_animation(
                ("grid-toolbar", self.grid.toolbar_gen),
                anim::eased(anim::TOOLBAR),
                move |el, delta| el.mt(px(4. * (1. - delta))).opacity(delta),
            )
            .into_any_element(),
        )
    }

    /// 在网格与源码之间切换某张表格。
    ///
    /// 光标进入表格时保持网格，源码只由这个显式开关打开：
    /// 表格位置取自网格选区，退化成源码后取光标所在的表格范围。
    pub(crate) fn grid_toggle_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let offset = self
            .grid
            .selected
            .map(|selection| selection.start)
            .unwrap_or(self.editor.selection.head);
        let Some(range) = self
            .editor
            .analysis()
            .and_then(|syntax| syntax.tables.iter().find(|table| table.contains(&offset)))
            .cloned()
        else {
            return;
        };
        if !self.grid.source_tables.remove(&range.start) {
            self.grid.source_tables.insert(range.start);
        }
        self.grid.selected = None;
        self.editor.selection = Selection::caret(range.start);
        self.editor.reveal(range.start);
        self.editor.focus.focus(window);
        cx.notify();
    }

    fn grid_insert_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_change(window, cx, |table, selection| {
            let pos = table.insert_row(selection.head.0 + 1);
            selection.head.0 = pos;
            selection.anchor = selection.head;
        });
    }

    fn grid_remove_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_change(window, cx, |table, selection| {
            if table.remove_row(selection.head.0) {
                selection.head.0 = selection.head.0.min(table.rows.len() - 1);
                selection.anchor = selection.head;
            }
        });
    }

    fn grid_insert_column(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let start = self.grid.selected.map(|s| s.start);
        let insert_at = self.grid.selected.map(|s| s.head.1 + 1);
        self.grid_change(window, cx, |table, selection| {
            let pos = table.insert_column(selection.head.1 + 1);
            selection.head.1 = pos;
            selection.anchor = selection.head;
        });
        if let (Some(start), Some(pos)) = (start, insert_at)
            && let Some(widths) = self.grid.widths.get_mut(&start)
        {
            let insert_idx = pos.min(widths.len());
            let copied = widths
                .get(insert_idx.saturating_sub(1))
                .copied()
                .unwrap_or(px(140.));
            widths.insert(insert_idx, copied);
        }
    }

    fn grid_remove_column(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let start = self.grid.selected.map(|s| s.start);
        let remove_at = self.grid.selected.map(|s| s.head.1);
        let mut removed = false;
        self.grid_change(window, cx, |table, selection| {
            if table.remove_column(selection.head.1) {
                removed = true;
                selection.head.1 = selection.head.1.min(table.alignment.len() - 1);
                selection.anchor = selection.head;
            }
        });
        if removed
            && let (Some(start), Some(idx)) = (start, remove_at)
            && let Some(widths) = self.grid.widths.get_mut(&start)
            && idx < widths.len()
        {
            widths.remove(idx);
        }
    }

    fn grid_delete_table(
        &mut self,
        fallback_range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self
            .grid
            .selected
            .map(|s| s.start..s.end)
            .unwrap_or(fallback_range);
        let start = range.start;
        self.grid.edit = None;
        self.grid.edit_cell = None;
        self.grid.selected = None;
        self.grid.dragging = false;
        self.grid.resize = None;
        self.grid.reorder = None;
        self.grid.widths.remove(&start);
        if range.end <= self.editor.doc.len() {
            self.replace(range, "", cx);
        }
        self.editor.focus.focus(window);
        cx.notify();
    }

    fn start_reorder(
        &mut self,
        table: usize,
        axis: DragAxis,
        index: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.grid_commit(window, cx);
        let Some(metrics) = self.grid.metrics.borrow().get(&table).cloned() else {
            return;
        };
        let table_bounds = metrics.table_bounds.unwrap_or_default();
        let slots: Vec<(f32, f32)> = match axis {
            DragAxis::Row => metrics
                .rows
                .iter()
                .map(|b| (f32::from(b.top()), f32::from(b.size.height)))
                .collect(),
            DragAxis::Column => metrics
                .cols
                .iter()
                .map(|b| (f32::from(b.left()), f32::from(b.size.width)))
                .collect(),
        };
        if index >= slots.len() || slots.len() <= 1 {
            return;
        }
        let anims = vec![SlotAnim::at_rest(0.0); slots.len()];
        self.grid.reorder = Some(ReorderDrag {
            table,
            axis,
            from: index,
            target: index,
            start_pos: position,
            current_pos: position,
            slots,
            anims,
            table_width: f32::from(table_bounds.size.width),
        });
        self.grid.settle = None;
        cx.notify();
    }

    pub fn handle_grid_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if let Some((start, column, x, width)) = self.grid.resize {
            if event.pressed_button == Some(MouseButton::Left) {
                let widths = self.grid.widths.entry(start).or_default();
                widths.resize(widths.len().max(column + 1), px(128.));
                widths[column] = (width + event.position.x - x).clamp(px(64.), px(480.));
                cx.notify();
            } else {
                self.grid.resize = None;
            }
        }
        if let Some(drag) = &mut self.grid.reorder
            && event.pressed_button == Some(MouseButton::Left)
        {
            drag.update_position(event.position);
            cx.notify();
        }
    }

    pub fn handle_grid_mouse_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut changed = false;
        if self.grid.dragging {
            self.grid.dragging = false;
            changed = true;
        }
        if let Some(edit) = &self.grid.edit {
            edit.update(cx, |field, _| field.end_drag());
        }
        if let Some((start, _, _, _)) = self.grid.resize.take() {
            changed = true;
            self.save_table_widths(start, cx);
        }
        if let Some(drag) = self.grid.reorder.take() {
            changed = true;
            if drag.from != drag.target {
                let residual = drag.residual_settle();
                let start = drag.table;
                let from = drag.from;
                let target = drag.target;
                let axis = drag.axis;
                let range_end = self
                    .editor
                    .analysis()
                    .and_then(|s| s.tables.iter().find(|t| t.start == start).map(|t| t.end))
                    .or_else(|| self.grid.selected.filter(|s| s.start == start).map(|s| s.end));
                if let Some(end) = range_end {
                    let prev_selected = self.grid.selected.filter(|s| s.start == start);
                    let mut next_selected = prev_selected.unwrap_or(GridSelection {
                        start,
                        end,
                        anchor: (0, 0),
                        head: (0, 0),
                    });
                    if axis == DragAxis::Row {
                        next_selected.head.0 = target;
                    } else {
                        next_selected.head.1 = target;
                    }
                    next_selected.anchor = next_selected.head;
                    self.grid.selected = Some(next_selected);
                    self.grid_change(window, cx, |table, selection| {
                        match axis {
                            DragAxis::Row => {
                                if table.move_row(from, target) {
                                    selection.head.0 = target;
                                }
                            }
                            DragAxis::Column => {
                                if table.move_column(from, target) {
                                    selection.head.1 = target;
                                }
                            }
                        }
                        selection.anchor = selection.head;
                    });
                    if axis == DragAxis::Column
                        && let Some(widths) = self.grid.widths.get_mut(&start)
                        && from < widths.len()
                        && target < widths.len()
                    {
                        let w = widths.remove(from);
                        widths.insert(target, w);
                    }
                    if prev_selected.is_none() {
                        // 如果拖拽前未选中表格，重排后保持不强制弹出悬浮条？或选中落点格方便继续操作。
                        self.grid.toolbar_gen += 1;
                    }
                }
                self.grid.settle_epoch += 1;
                self.grid.settle = Some(SettleAnim {
                    table: start,
                    axis,
                    index: target,
                    from_offset: residual,
                    epoch: self.grid.settle_epoch,
                });
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn grid_data(&self) -> Option<(GridSelection, Range<usize>, Table)> {
        let selection = self.grid.selected?;
        let range = selection.start..selection.end;
        if range.end > self.editor.doc.len() {
            return None;
        }
        let table = Table::parse(&self.editor.doc.slice(range.clone()))?;
        Some((selection, range, table))
    }

    fn grid_select(
        &mut self,
        range: Range<usize>,
        cell: Cell,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start = range.start;
        let same_cell_edit = !extend && self.grid.edit.is_some() && self.grid.edit_cell == Some(cell);
        if !same_cell_edit {
            self.grid_commit(window, cx);
        }
        let is_new_table = self
            .grid
            .selected
            .is_none_or(|current| current.start != start);
        if is_new_table {
            self.grid.toolbar_gen += 1;
        }
        // 提交上一格会改变同一张表的长度，沿用提交后的范围。
        let end = self
            .grid
            .selected
            .filter(|item| item.start == start)
            .map_or(range.end, |item| item.end);
        let anchor = if extend {
            self.grid
                .selected
                .filter(|current| current.start == start)
                .map_or(cell, |current| current.anchor)
        } else {
            cell
        };
        self.grid.selected = Some(GridSelection {
            start,
            end,
            anchor,
            head: cell,
        });
        let focus = self.grid.focus.get_or_insert_with(|| cx.focus_handle());
        if extend {
            focus.focus(window);
        }
        self.editor.selection = Selection::caret(start);
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn grid_enter_at(
        &mut self,
        cell: Cell,
        weight: FontWeight,
        color: Rgba,
        alignment: Alignment,
        click_at: Option<Point<Pixels>>,
        select_all: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.grid.edit.is_some() && self.grid.edit_cell == Some(cell) {
            return;
        }
        let Some((_, _, table)) = self.grid_data() else {
            return;
        };
        let Some(value) = table.rows.get(cell.0).and_then(|row| row.get(cell.1)) else {
            return;
        };
        let theme = self.theme;
        let field = cx.new(|cx| {
            let mut f = Field::new(value, theme, cx).inline_cell(
                px(14.),
                px(ROW_LINE_H),
                weight,
                color,
                alignment,
                if select_all { None } else { click_at },
            );
            if select_all {
                f.select_all(cx);
            }
            f
        });
        field.read(cx).focus().focus(window);
        self.grid.edit = Some(field);
        self.grid.edit_cell = Some(cell);
        cx.notify();
    }

    fn grid_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.grid.edit.is_some() {
            self.grid_commit(window, cx);
            return;
        }
        let Some((selected, _, table)) = self.grid_data() else {
            return;
        };
        let cell = selected.head;
        let weight = if cell.0 == 0 {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        };
        let color = if cell.0 == 0 || cell.1 == 0 {
            self.theme.text
        } else {
            self.theme.text_2
        };
        let alignment = table
            .alignment
            .get(cell.1)
            .copied()
            .unwrap_or(Alignment::None);
        self.grid_enter_at(cell, weight, color, alignment, None, false, window, cx);
    }

    pub fn grid_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.grid.reorder.take().is_some() {
            self.grid.resize = None;
            cx.notify();
            return;
        }
        if self.grid.edit.is_some() {
            self.grid_commit(window, cx);
            if let Some(focus) = &self.grid.focus {
                focus.focus(window);
            }
        } else {
            self.grid.selected.take();
            self.editor.focus.focus(window);
        }
        self.grid.resize = None;
        self.grid.dragging = false;
        cx.notify();
    }

    pub fn grid_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.grid.edit.take() else {
            self.grid.edit_cell = None;
            return;
        };
        let cell = self.grid.edit_cell.take();
        let value = Table::cell_text(&edit.read(cx).text());
        self.grid_change(window, cx, |table, selection| {
            let target = cell.unwrap_or(selection.head);
            if let Some(slot) = table.rows.get_mut(target.0).and_then(|r| r.get_mut(target.1)) {
                *slot = value;
            }
        });
    }

    pub fn grid_leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_commit(window, cx);
        self.clear_grid_selection();
    }

    pub fn clear_grid_selection(&mut self) {
        self.grid.selected = None;
        self.grid.edit = None;
        self.grid.edit_cell = None;
        self.grid.dragging = false;
        self.grid.resize = None;
        self.grid.reorder = None;
    }

    fn grid_change(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        update: impl FnOnce(&mut Table, &mut GridSelection),
    ) {
        let Some((mut selected, range, mut table)) = self.grid_data() else {
            return;
        };
        if selected.head.0 >= table.rows.len() || selected.head.1 >= table.alignment.len() {
            return;
        }
        let original = table.clone();
        if let Some(edit) = self.grid.edit.take() {
            let cell = self.grid.edit_cell.take().unwrap_or(selected.head);
            if let Some(slot) = table.rows.get_mut(cell.0).and_then(|r| r.get_mut(cell.1)) {
                *slot = Table::cell_text(&edit.read(cx).text());
            }
        }
        update(&mut table, &mut selected);
        let source = self.editor.doc.slice(range.clone());
        let newline = if source.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let mut encoded = table.encode(newline);
        if !source.ends_with('\n') {
            encoded.truncate(encoded.len() - newline.len());
        }
        // 重新读取 GFM，只有单元格和对齐数据完整往返才提交。
        if original != table && Table::parse(&encoded).as_ref() == Some(&table) && source != encoded
        {
            self.replace_table(range, &encoded, cx);
            selected.end = selected.start + encoded.len();
        }
        self.grid.selected = Some(selected);
        self.editor.selection = Selection::caret(selected.start);
        if let Some(focus) = &self.grid.focus {
            focus.focus(window);
        }
        cx.notify();
    }

    fn grid_tab(&mut self, backward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_commit(window, cx);
        let Some((mut selection, _, table)) = self.grid_data() else {
            return;
        };
        let columns = table.alignment.len();
        let index = selection.head.0 * columns + selection.head.1;
        let next = if backward {
            index.saturating_sub(1)
        } else {
            (index + 1).min(table.rows.len() * columns - 1)
        };
        selection.head = (next / columns, next % columns);
        selection.anchor = selection.head;
        self.grid.selected = Some(selection);
        self.grid_enter(window, cx);
    }

    fn grid_arrow(&mut self, dr: isize, dc: isize, window: &mut Window, cx: &mut Context<Self>) {
        let was_editing = self.grid.edit.is_some();
        if was_editing {
            self.grid_commit(window, cx);
        }
        let Some((mut selection, _, table)) = self.grid_data() else {
            return;
        };
        let rows = table.rows.len();
        let cols = table.alignment.len();
        let next_r = (selection.head.0 as isize + dr).clamp(0, rows.saturating_sub(1) as isize) as usize;
        let next_c = (selection.head.1 as isize + dc).clamp(0, cols.saturating_sub(1) as isize) as usize;
        selection.head = (next_r, next_c);
        selection.anchor = selection.head;
        self.grid.selected = Some(selection);
        if was_editing {
            self.grid_enter(window, cx);
        } else {
            cx.notify();
        }
    }

    fn grid_paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let rows: Vec<_> = text
            .lines()
            .map(|line| line.split('\t').map(Table::cell_text).collect::<Vec<_>>())
            .collect();
        if rows.is_empty() {
            return;
        }
        self.grid_change(window, cx, |table, selection| {
            let (row, column) = selection.head;
            let width = rows.iter().map(Vec::len).max().unwrap_or(0);
            table.grow(row + rows.len(), column + width);
            for (i, values) in rows.into_iter().enumerate() {
                for (j, value) in values.into_iter().enumerate() {
                    table.rows[row + i][column + j] = value;
                }
            }
        });
    }

    fn grid_copy(&self, cx: &mut Context<Self>) {
        let Some((selection, _, table)) = self.grid_data() else {
            return;
        };
        let (a, b) = (selection.anchor, selection.head);
        let mut text = String::new();
        for i in a.0.min(b.0)..=a.0.max(b.0) {
            if i != a.0.min(b.0) {
                text.push('\n');
            }
            let Some(row) = table.rows.get(i) else {
                break;
            };
            let Some(cells) = row.get(a.1.min(b.1)..=a.1.max(b.1)) else {
                break;
            };
            text.push_str(&cells.join("\t"));
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }
}
