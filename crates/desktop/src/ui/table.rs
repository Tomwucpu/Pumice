//! 统一可复用表格 UI 组件：Typora 圆角风格样式真源、外框与底部外置滑动条、规整行/单元格原语及合并单元格二维网格。

use std::{cell::RefCell, rc::Rc};

use gpui::{prelude::*, *};

use super::{
    HorizontalScrollbarState, external_horizontal_scrollbar, render_horizontal_edge_fades,
    theme::{EditorScale, Theme},
};

/// 表格外框圆角半径（px）。
pub const TABLE_OUTER_RADIUS: f32 = 8.0;
/// 表格内层单元格贴角圆角半径（px，与 1px 外框内边贴合）。
pub const TABLE_INNER_RADIUS: f32 = 7.0;
/// 底部外置横向滑动条与表格底边框之间的间距（px）。
pub const TABLE_SCROLLBAR_GAP: f32 = 4.0;
/// 底部外置横向滑动条命中轨道高度（px）。
pub const TABLE_SCROLLBAR_TRACK_H: f32 = 12.0;
/// 底部外置横向滑动条占用的总纵向高度（间距 + 轨道）。
pub const TABLE_SCROLLBAR_TOTAL_H: f32 = TABLE_SCROLLBAR_GAP + TABLE_SCROLLBAR_TRACK_H;
/// 底部外置横向滑动条左右内缩（px），与圆角底边视觉对齐。
pub const TABLE_SCROLLBAR_SIDE_INSET: f32 = 6.0;

/// GFM 与 HTML 表格共用的唯一视觉规格，确保两类表格在字号、留白、圆角、标题行层级与斑马纹上完全一致。
#[derive(Clone, Copy, Debug)]
pub struct TableStyle {
    pub font_size: f32,
    pub line_height: f32,
    pub pad_x: f32,
    pub pad_y: f32,
    pub outer_radius: f32,
    pub inner_radius: f32,
    pub surface_bg: Rgba,
    pub header_bg: Rgba,
    pub stripe_bg: Rgba,
    pub border_color: Rgba,
    pub text_color: Rgba,
}

impl TableStyle {
    pub fn from_theme(theme: Theme, scale: EditorScale) -> Self {
        Self {
            font_size: scale.grid_font_size(),
            line_height: scale.grid_row_line_h(),
            pad_x: scale.cell_pad_x(),
            pad_y: scale.cell_pad_y(),
            outer_radius: TABLE_OUTER_RADIUS,
            inner_radius: TABLE_INNER_RADIUS,
            surface_bg: theme.surfaces.window_bg,
            header_bg: theme.surfaces.table_head_bg,
            stripe_bg: theme.surfaces.table_stripe,
            border_color: theme.borders.subtle,
            text_color: theme.text.primary,
        }
    }

    pub fn with_surface_bg(mut self, bg: Rgba) -> Self {
        self.surface_bg = bg;
        self
    }

    pub fn min_row_height(self) -> f32 {
        self.line_height + self.pad_y * 2.0
    }

    pub fn row_bg(self, is_header: bool, is_striped: bool) -> Rgba {
        if is_header {
            self.header_bg
        } else if is_striped {
            self.stripe_bg
        } else {
            self.surface_bg
        }
    }
}

/// 横向滚动视口与底部外置滑动条配置。
pub struct TableScrollSpec {
    pub scroll_id: ElementId,
    pub scrollbar_id: ElementId,
    pub handle: ScrollHandle,
    pub scrollbar_state: Rc<RefCell<HorizontalScrollbarState>>,
    pub scroll_x: Pixels,
    pub max_scroll: f32,
    pub has_overflow: bool,
    pub sync_wheel: bool,
    pub on_scroll: Option<Rc<dyn Fn(Pixels, &mut App)>>,
    pub on_wheel_notify: Option<Rc<dyn Fn(&mut App)>>,
}

type MouseDownHandler = Box<dyn Fn(&MouseDownEvent, &mut Window, &mut App) + 'static>;
type HoverHandler = Box<dyn Fn(&bool, &mut Window, &mut App) + 'static>;

/// 统一表格外壳组件：负责 8px 圆角外框、横向滚动视口、表内左右 24px 渐隐遮罩、可选浮层/标题以及**表格底部外侧的横向滑动条**。
pub struct TableFrame {
    style: TableStyle,
    width: Option<Pixels>,
    first: bool,
    last: bool,
    top_pad: f32,
    measure_only: bool,
    cursor: Option<CursorStyle>,
    caption: Option<AnyElement>,
    scroll: Option<TableScrollSpec>,
    on_box_mouse_down: Option<MouseDownHandler>,
    on_box_hover: Option<HoverHandler>,
    viewport_canvas: Option<AnyElement>,
    overlays: Vec<AnyElement>,
    body: AnyElement,
}

impl TableFrame {
    pub fn new(style: TableStyle, body: impl IntoElement) -> Self {
        Self {
            style,
            width: None,
            first: true,
            last: true,
            top_pad: 0.0,
            measure_only: false,
            cursor: None,
            caption: None,
            scroll: None,
            on_box_mouse_down: None,
            on_box_hover: None,
            viewport_canvas: None,
            overlays: Vec::new(),
            body: body.into_any_element(),
        }
    }

    pub fn width(mut self, width: Pixels) -> Self {
        self.width = Some(width);
        self
    }

    pub fn chunk_edges(mut self, first: bool, last: bool) -> Self {
        self.first = first;
        self.last = last;
        self
    }

    pub fn top_pad(mut self, top_pad: f32) -> Self {
        self.top_pad = top_pad;
        self
    }

    pub fn measure_only(mut self, measure_only: bool) -> Self {
        self.measure_only = measure_only;
        self
    }

    pub fn cursor(mut self, cursor: CursorStyle) -> Self {
        self.cursor = Some(cursor);
        self
    }

    pub fn caption(mut self, caption: impl IntoElement) -> Self {
        self.caption = Some(caption.into_any_element());
        self
    }

    pub fn scroll(mut self, scroll: TableScrollSpec) -> Self {
        self.scroll = Some(scroll);
        self
    }

    pub fn on_box_mouse_down(
        mut self,
        handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_box_mouse_down = Some(Box::new(handler));
        self
    }

    pub fn on_box_hover(
        mut self,
        handler: impl Fn(&bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_box_hover = Some(Box::new(handler));
        self
    }

    pub fn viewport_canvas(mut self, canvas: impl IntoElement) -> Self {
        self.viewport_canvas = Some(canvas.into_any_element());
        self
    }

    pub fn overlay(mut self, overlay: impl IntoElement) -> Self {
        self.overlays.push(overlay.into_any_element());
        self
    }

    pub fn overlays(mut self, overlays: impl IntoIterator<Item = AnyElement>) -> Self {
        self.overlays.extend(overlays);
        self
    }

    pub fn render(self) -> AnyElement {
        let style = self.style;
        let first = self.first;
        let last = self.last;
        let outer_r = style.outer_radius;
        let inner_r = style.inner_radius;

        let mut external_sb: Option<AnyElement> = None;
        let mut edge_fades: Vec<AnyElement> = Vec::new();

        let content_box: AnyElement = if let Some(spec) = self.scroll {
            let mut scroll_box = div()
                .id(spec.scroll_id)
                .w_full()
                .border_l_1()
                .border_r_1()
                .when(first, |el| el.border_t_1().rounded_t(px(outer_r)))
                .when(last, |el| el.border_b_1().rounded_b(px(outer_r)))
                .border_color(style.border_color)
                .bg(style.surface_bg)
                .overflow_x_scroll()
                .track_scroll(&spec.handle)
                .text_size(px(style.font_size))
                .line_height(px(style.line_height))
                .when_some(self.cursor, |el, cursor| el.cursor(cursor));

            if spec.sync_wheel
                && let Some(on_wheel) = spec.on_wheel_notify
            {
                scroll_box = scroll_box.on_scroll_wheel(move |event: &ScrollWheelEvent, _, cx| {
                    let dx = match event.delta {
                        ScrollDelta::Pixels(p) => f32::from(p.x),
                        ScrollDelta::Lines(p) => p.x,
                    };
                    if dx.abs() > 1e-4 {
                        on_wheel(cx);
                    }
                });
            }
            if let Some(on_down) = self.on_box_mouse_down {
                scroll_box = scroll_box.on_mouse_down(MouseButton::Left, move |ev, win, cx| {
                    on_down(ev, win, cx);
                });
            }
            if let Some(on_hover) = self.on_box_hover {
                scroll_box = scroll_box.on_hover(move |hovered, win, cx| {
                    on_hover(hovered, win, cx);
                });
            }

            if spec.has_overflow {
                let scrolled = f32::from(-spec.scroll_x).max(0.0);
                let max_scroll = spec.max_scroll.max(0.0);
                let top_inset = if first { 1.0 } else { 0.0 };
                let bottom_inset = if last { 1.0 } else { 0.0 };
                edge_fades = render_horizontal_edge_fades(
                    scrolled,
                    max_scroll,
                    style.surface_bg,
                    inner_r,
                    top_inset,
                    bottom_inset,
                    first,
                    last,
                );
                if last && !self.measure_only {
                    external_sb = Some(external_horizontal_scrollbar(
                        spec.scrollbar_id,
                        spec.handle,
                        spec.scrollbar_state,
                        TABLE_SCROLLBAR_GAP,
                        TABLE_SCROLLBAR_SIDE_INSET,
                        Some(max_scroll),
                        spec.on_scroll,
                    ));
                }
            }

            scroll_box.child(self.body).into_any_element()
        } else {
            div()
                .w_full()
                .border_l_1()
                .border_r_1()
                .when(first, |el| el.border_t_1().rounded_t(px(outer_r)))
                .when(last, |el| el.border_b_1().rounded_b(px(outer_r)))
                .border_color(style.border_color)
                .bg(style.surface_bg)
                .overflow_hidden()
                .text_size(px(style.font_size))
                .line_height(px(style.line_height))
                .when_some(self.cursor, |el, cursor| el.cursor(cursor))
                .child(self.body)
                .into_any_element()
        };

        // 视口边界测量、渐隐遮罩与交互浮层全部锚定在表格本体盒子上，不包含底外侧滑动条。
        let mut table_box = div().relative();
        table_box = match self.width {
            Some(w) => table_box.w(w),
            None => table_box.w_full(),
        };
        if let Some(canvas) = self.viewport_canvas {
            table_box = table_box.child(canvas);
        }
        table_box = table_box
            .child(content_box)
            .children(edge_fades)
            .children(self.overlays);

        let mut column = div().flex().flex_col();
        column = match self.width {
            Some(w) => column.w(w),
            None => column.w_full(),
        };
        if let Some(cap) = self.caption {
            column = column.child(div().w_full().pb(px(4.)).child(cap));
        }
        column = column.child(table_box);
        if let Some(sb) = external_sb {
            column = column.child(sb);
        }

        if self.width.is_some() || self.top_pad > 0.0 {
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .when(self.top_pad > 0.0, |el| el.pt(px(self.top_pad)))
                .child(column)
                .into_any_element()
        } else {
            column.into_any_element()
        }
    }
}

/// 规整表格行容器（供 GFM 等无合并单元格的表格按统一 `TableStyle` 构造表头行与数据行）。
pub fn table_row_container(
    id: impl Into<ElementId>,
    style: TableStyle,
    is_header: bool,
    is_striped: bool,
    is_last_row: bool,
) -> Stateful<Div> {
    let inner_r = style.inner_radius;
    div()
        .id(id)
        .relative()
        .flex()
        .w_full()
        .bg(style.row_bg(is_header, is_striped))
        .text_color(style.text_color)
        .when(!is_last_row, |el| {
            el.border_b_1().border_color(style.border_color)
        })
        .when(is_header, |el| {
            el.font_weight(FontWeight::BOLD)
                .rounded_t(px(inner_r))
                .when(is_last_row, |el| el.rounded_b(px(inner_r)))
        })
        .when(!is_header && is_last_row, |el| el.rounded_b(px(inner_r)))
}

/// 规整表格单元格容器（供 GFM 表格统一单元格留白、细竖线、主文字色与四角圆角）。
#[allow(clippy::too_many_arguments)]
pub fn table_cell_container(
    id: impl Into<ElementId>,
    style: TableStyle,
    width: Pixels,
    is_header: bool,
    is_last_row: bool,
    is_first_col: bool,
    is_last_col: bool,
) -> Stateful<Div> {
    let inner_r = style.inner_radius;
    div()
        .id(id)
        .relative()
        .w(width)
        .flex_shrink_0()
        .flex()
        .flex_col()
        .justify_center()
        .min_h(px(style.min_row_height()))
        .when(!is_first_col, |el| {
            el.border_l_1().border_color(style.border_color)
        })
        .px(px(style.pad_x))
        .py(px(style.pad_y))
        .text_color(style.text_color)
        .when(is_header && is_first_col, |el| el.rounded_tl(px(inner_r)))
        .when(is_header && is_last_col, |el| el.rounded_tr(px(inner_r)))
        .when(is_last_row && is_first_col, |el| el.rounded_bl(px(inner_r)))
        .when(is_last_row && is_last_col, |el| el.rounded_br(px(inner_r)))
}

/// 合并单元格网格内的垂直对齐方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableVAlign {
    Top,
    Middle,
    Bottom,
}

/// 二维合并单元格网格中的单个落位单元格。
pub struct TableSpannedCell {
    pub row: usize,
    pub col: usize,
    pub rowspan: usize,
    pub colspan: usize,
    pub valign: TableVAlign,
    pub bg: Option<Hsla>,
    pub border_top: bool,
    pub border_right: bool,
    pub border_bottom: bool,
    pub border_left: bool,
    pub element: AnyElement,
}

/// 业务无关的二维合并单元格表格元素（支持 `colspan`/`rowspan`、`valign`、四角圆角与强化表头底边）。
pub struct TableSpannedGrid {
    pub style: TableStyle,
    pub col_widths: Vec<f32>,
    pub row_count: usize,
    pub min_cell_h: f32,
    pub table_bg: Option<Hsla>,
    pub cells: Vec<TableSpannedCell>,
    pub before_cell_prepaint: Option<Box<dyn FnMut(usize)>>,
    pub after_cell_prepaint: Option<Box<dyn FnMut(usize, Bounds<Pixels>)>>,
}

pub struct TableSpannedGridLayoutState {
    col_x: Vec<f32>,
    row_y: Vec<f32>,
    cell_measured_h: Vec<f32>,
}

impl Element for TableSpannedGrid {
    type RequestLayoutState = TableSpannedGridLayoutState;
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
        let mut col_x = Vec::with_capacity(self.col_widths.len() + 1);
        let mut x = 0.0f32;
        col_x.push(x);
        for &w in &self.col_widths {
            x += w;
            col_x.push(x);
        }
        let total_w = x;

        let mut row_h = vec![self.min_cell_h; self.row_count];
        let mut cell_measured_h = vec![self.min_cell_h; self.cells.len()];
        let mut span_indices = Vec::new();

        for (ix, cell) in self.cells.iter_mut().enumerate() {
            let span_w = (col_x[cell.col + cell.colspan] - col_x[cell.col]).max(1.0);
            let measured = cell.element.layout_as_root(
                size(
                    AvailableSpace::Definite(px(span_w)),
                    AvailableSpace::MaxContent,
                ),
                window,
                cx,
            );
            let mh = f32::from(measured.height).max(self.min_cell_h);
            cell_measured_h[ix] = mh;
            if cell.rowspan == 1 {
                row_h[cell.row] = row_h[cell.row].max(mh);
            } else {
                span_indices.push((cell.rowspan, ix));
            }
        }
        span_indices.sort_by_key(|&(span, _)| span);
        for (_, ix) in span_indices {
            let cell = &self.cells[ix];
            let mh = cell_measured_h[ix];
            let end = (cell.row + cell.rowspan).min(row_h.len());
            let cur_h: f32 = row_h[cell.row..end].iter().sum();
            if mh > cur_h {
                let extra = (mh - cur_h) / (end - cell.row) as f32;
                for slot in &mut row_h[cell.row..end] {
                    *slot += extra;
                }
            }
        }

        let mut row_y = Vec::with_capacity(self.row_count + 1);
        let mut y = 0.0f32;
        row_y.push(y);
        for &h in &row_h {
            y += h;
            row_y.push(y);
        }
        let total_h = y;

        let style = Style {
            size: Size {
                width: px(total_w).into(),
                height: px(total_h).into(),
            },
            flex_shrink: 0.0,
            ..Style::default()
        };
        let layout_id = window.request_layout(style, [], cx);
        (
            layout_id,
            TableSpannedGridLayoutState {
                col_x,
                row_y,
                cell_measured_h,
            },
        )
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        for (ix, cell) in self.cells.iter_mut().enumerate() {
            let x0 = state.col_x[cell.col];
            let x1 = state.col_x[cell.col + cell.colspan];
            let y0 = state.row_y[cell.row];
            let y1 = state.row_y[cell.row + cell.rowspan];
            let span_w = (x1 - x0).max(1.0);
            let span_h = (y1 - y0).max(1.0);
            let cell_rect = Bounds::new(
                point(bounds.left() + px(x0), bounds.top() + px(y0)),
                size(px(span_w), px(span_h)),
            );
            let meas_h = state.cell_measured_h[ix];
            let dy = match cell.valign {
                TableVAlign::Top => 0.0,
                TableVAlign::Middle => ((span_h - meas_h) * 0.5).max(0.0),
                TableVAlign::Bottom => (span_h - meas_h).max(0.0),
            };
            if let Some(before) = self.before_cell_prepaint.as_mut() {
                before(ix);
            }
            cell.element
                .prepaint_at(point(cell_rect.left(), cell_rect.top() + px(dy)), window, cx);
            if let Some(after) = self.after_cell_prepaint.as_mut() {
                after(ix, cell_rect);
            }
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let inner_r = px(self.style.inner_radius);
        if let Some(bg) = self.table_bg {
            window.paint_quad(quad(
                bounds,
                Corners::all(inner_r),
                bg,
                Edges::default(),
                transparent_black(),
                BorderStyle::default(),
            ));
        }
        let col_count = self.col_widths.len();
        for cell in &self.cells {
            if let Some(bg) = cell.bg {
                let x0 = state.col_x[cell.col];
                let x1 = state.col_x[cell.col + cell.colspan];
                let y0 = state.row_y[cell.row];
                let y1 = state.row_y[cell.row + cell.rowspan];
                let radii = Corners {
                    top_left: if cell.row == 0 && cell.col == 0 {
                        inner_r
                    } else {
                        px(0.)
                    },
                    top_right: if cell.row == 0 && cell.col + cell.colspan == col_count {
                        inner_r
                    } else {
                        px(0.)
                    },
                    bottom_left: if cell.row + cell.rowspan == self.row_count && cell.col == 0 {
                        inner_r
                    } else {
                        px(0.)
                    },
                    bottom_right: if cell.row + cell.rowspan == self.row_count
                        && cell.col + cell.colspan == col_count
                    {
                        inner_r
                    } else {
                        px(0.)
                    },
                };
                window.paint_quad(quad(
                    Bounds::new(
                        point(bounds.left() + px(x0), bounds.top() + px(y0)),
                        size(px((x1 - x0).max(0.0)), px((y1 - y0).max(0.0))),
                    ),
                    radii,
                    bg,
                    Edges::default(),
                    transparent_black(),
                    BorderStyle::default(),
                ));
            }
        }
        for cell in &mut self.cells {
            cell.element.paint(window, cx);
        }
        let line: Hsla = self.style.border_color.into();
        for cell in &self.cells {
            let x0 = state.col_x[cell.col];
            let x1 = state.col_x[cell.col + cell.colspan];
            let y0 = state.row_y[cell.row];
            let y1 = state.row_y[cell.row + cell.rowspan];
            let rect = Bounds::new(
                point(bounds.left() + px(x0), bounds.top() + px(y0)),
                size(px((x1 - x0).max(0.0)), px((y1 - y0).max(0.0))),
            );
            if cell.border_top {
                window.paint_quad(fill(
                    Bounds::new(rect.origin, size(rect.size.width, px(1.))),
                    line,
                ));
            }
            if cell.border_left {
                window.paint_quad(fill(
                    Bounds::new(rect.origin, size(px(1.), rect.size.height)),
                    line,
                ));
            }
            if cell.border_right {
                window.paint_quad(fill(
                    Bounds::new(
                        point(rect.right() - px(1.), rect.top()),
                        size(px(1.), rect.size.height),
                    ),
                    line,
                ));
            }
            if cell.border_bottom {
                window.paint_quad(fill(
                    Bounds::new(
                        point(rect.left(), rect.bottom() - px(1.)),
                        size(rect.size.width, px(1.)),
                    ),
                    line,
                ));
            }
        }
    }
}

impl IntoElement for TableSpannedGrid {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[cfg(test)]
mod tests {
    use gpui::rgb;

    use super::{TABLE_INNER_RADIUS, TABLE_OUTER_RADIUS, TableStyle};
    use crate::ui::theme::{EditorScale, presets};

    #[test]
    fn table_style_unifies_typora_metrics_and_header_hierarchy() {
        let scale = EditorScale::default();
        for theme in [presets::light(), presets::dark()] {
            let style = TableStyle::from_theme(theme, scale);
            assert_eq!(style.font_size, 16.0);
            assert_eq!(style.line_height, 25.6);
            assert_eq!(style.pad_x, 13.0);
            assert_eq!(style.pad_y, 7.0);
            assert_eq!(style.outer_radius, TABLE_OUTER_RADIUS);
            assert_eq!(style.inner_radius, TABLE_INNER_RADIUS);
            assert_eq!(style.text_color, theme.text.primary);
            assert_eq!(style.row_bg(true, false), theme.surfaces.table_head_bg);
            assert_eq!(style.row_bg(false, true), theme.surfaces.table_stripe);
            assert_eq!(style.row_bg(false, false), theme.surfaces.window_bg);

            let custom = style.with_surface_bg(rgb(0x112233));
            assert_eq!(custom.surface_bg, rgb(0x112233));
            assert_eq!(custom.header_bg, theme.surfaces.table_head_bg);
        }
    }
}
