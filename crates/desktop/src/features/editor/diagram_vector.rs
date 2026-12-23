//! 将 `merman::DrawList` 直接绘制为 GPUI 原生矢量图元，跳过 SVG/光栅化开销。

use gpui::{
    App, BorderStyle, Bounds, ContentMask, Corners, Edges, Font, FontStyle, FontWeight, Hsla,
    PathBuilder, Pixels, Point, Rgba, SharedString, TextRun, Window, fill, outline, point, px,
    size,
};
use merman::draw_list::{
    DrawBox, DrawColor, DrawFontFamily, DrawFontStyle, DrawGenericFontFamily, DrawGroupEffects,
    DrawGroupTransform, DrawItem, DrawList, DrawLocalClip, DrawPaint, DrawPath, DrawPathCommand,
    DrawStroke, DrawTextAnchor, DrawTextBaseline, DrawTextStyle,
};

use crate::ui::theme::{MONO_FONT, UI_FONT};

/// 检查 `DrawList` 是否可由 GPUI 矢量画布完整忠实绘制；若含未支持的旋转/斜切文字或未展开 marker 则返回 `false` 回退光栅化。
pub(super) fn supports_draw_list(draw_list: &DrawList) -> bool {
    if !draw_list.markers().is_empty() {
        return false;
    }
    for group in draw_list.groups() {
        let non_axis_transform = group
            .effects
            .and_then(|eff| eff.transform)
            .is_some_and(has_rotation_or_skew);
        if non_axis_transform
            && group
                .items
                .iter()
                .any(|item| matches!(item, DrawItem::Text(_) | DrawItem::TextRuns(_)))
        {
            return false;
        }
    }
    true
}

/// 在 GPUI `bounds` 内按等比缩放直接绘制 `DrawList` 的所有矢量分组与文本。
pub(super) fn paint_draw_list(
    draw_list: &DrawList,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let vp = draw_list.viewport();
    let vb = vp.view_box;
    let vb_w = vb.width.max(1.0) as f32;
    let vb_h = vb.height.max(1.0) as f32;
    let scale = (f32::from(bounds.size.width) / vb_w).min(f32::from(bounds.size.height) / vb_h);
    if !scale.is_finite() || scale <= 0.0 {
        return;
    }

    let display_dpi = window.scale_factor().max(1.0);
    let origin = point(
        snap_px(bounds.origin.x, display_dpi),
        snap_px(bounds.origin.y, display_dpi),
    );
    let ctx = PaintCtx {
        origin,
        vb_x: vb.x,
        vb_y: vb.y,
        scale,
        display_dpi,
        // 保留页面背景色供边标签 cutouts 挖空连线，外层画布本身透明以融入编辑器背景。
        canvas_bg: vp.canvas,
    };

    for group in draw_list.groups() {
        let effects = group.effects.unwrap_or(DrawGroupEffects {
            transform: None,
            opacity: None,
            clip: None,
        });
        let opacity = effects.opacity.unwrap_or(1.0).clamp(0.0, 1.0) as f32;
        if opacity <= 0.001 {
            continue;
        }
        let transform = effects.transform;
        let paint_items = |window: &mut Window, cx: &mut App| {
            for item in &group.items {
                paint_item(&ctx, item, transform, opacity, window, cx);
            }
        };
        if let Some(clip) = effects.clip {
            let clip_bounds = ctx.map_box(clip, transform);
            window.with_content_mask(Some(ContentMask { bounds: clip_bounds }), |window| {
                paint_items(window, cx);
            });
        } else {
            paint_items(window, cx);
        }
    }
}

struct PaintCtx {
    origin: Point<Pixels>,
    vb_x: f64,
    vb_y: f64,
    scale: f32,
    display_dpi: f32,
    canvas_bg: Option<DrawColor>,
}

fn snap_px(value: Pixels, scale_factor: f32) -> Pixels {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        px((f32::from(value) * scale_factor).round() / scale_factor)
    } else {
        value
    }
}

impl PaintCtx {
    fn map_pt(&self, x: f64, y: f64, transform: Option<DrawGroupTransform>) -> Point<Pixels> {
        let (tx, ty) = match transform {
            Some(t) => apply_transform(t, x, y),
            None => (x, y),
        };
        point(
            self.origin.x + px((tx - self.vb_x) as f32 * self.scale),
            self.origin.y + px((ty - self.vb_y) as f32 * self.scale),
        )
    }

    fn map_box(&self, b: DrawBox, transform: Option<DrawGroupTransform>) -> Bounds<Pixels> {
        self.map_local_box(b, None, transform)
    }

    /// 将局部包围盒先应用可选局部变换（如 marker 裁剪变换），再应用组级变换，取轴对齐外接矩形。
    fn map_local_box(
        &self,
        b: DrawBox,
        local_transform: Option<DrawGroupTransform>,
        group_transform: Option<DrawGroupTransform>,
    ) -> Bounds<Pixels> {
        let corners = [
            (b.x, b.y),
            (b.x + b.width, b.y),
            (b.x + b.width, b.y + b.height),
            (b.x, b.y + b.height),
        ];
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for (x, y) in corners {
            let (lx, ly) = match local_transform {
                Some(t) => apply_transform(t, x, y),
                None => (x, y),
            };
            let pt = self.map_pt(lx, ly, group_transform);
            let px_x = f32::from(pt.x);
            let px_y = f32::from(pt.y);
            min_x = min_x.min(px_x);
            min_y = min_y.min(px_y);
            max_x = max_x.max(px_x);
            max_y = max_y.max(px_y);
        }
        Bounds::new(
            point(px(min_x), px(min_y)),
            size(px((max_x - min_x).max(0.0)), px((max_y - min_y).max(0.0))),
        )
    }

    fn stroke_scale(&self, transform: Option<DrawGroupTransform>) -> f32 {
        let Some(t) = transform else {
            return self.scale;
        };
        let sx = (t.columns[0][0].hypot(t.columns[0][1]) as f32).max(0.01);
        self.scale * sx
    }
}

fn apply_transform(t: DrawGroupTransform, x: f64, y: f64) -> (f64, f64) {
    (
        t.columns[0][0] * x + t.columns[1][0] * y + t.translation[0],
        t.columns[0][1] * x + t.columns[1][1] * y + t.translation[1],
    )
}

fn has_rotation_or_skew(t: DrawGroupTransform) -> bool {
    t.columns[0][1].abs() > 1e-4 || t.columns[1][0].abs() > 1e-4
}

fn to_hsla(c: DrawColor, opacity: f32) -> Hsla {
    Rgba {
        r: (c.red as f32 / 255.0).clamp(0.0, 1.0),
        g: (c.green as f32 / 255.0).clamp(0.0, 1.0),
        b: (c.blue as f32 / 255.0).clamp(0.0, 1.0),
        a: (c.alpha as f32 * opacity).clamp(0.0, 1.0),
    }
    .into()
}

fn paint_item(
    ctx: &PaintCtx,
    item: &DrawItem,
    transform: Option<DrawGroupTransform>,
    opacity: f32,
    window: &mut Window,
    cx: &mut App,
) {
    match item {
        DrawItem::Rect {
            bounds,
            radius,
            paint,
        } => {
            if transform.is_some_and(has_rotation_or_skew) {
                let pts = [
                    [bounds.x, bounds.y],
                    [bounds.x + bounds.width, bounds.y],
                    [bounds.x + bounds.width, bounds.y + bounds.height],
                    [bounds.x, bounds.y + bounds.height],
                ];
                paint_polygon(ctx, &pts, *paint, transform, opacity, window);
                return;
            }
            let rect = ctx.map_box(*bounds, transform);
            let rad = px((*radius as f32 * ctx.stroke_scale(transform)).max(0.0));
            if let Some(fill_col) = paint.fill {
                let mut quad = fill(rect, to_hsla(fill_col, opacity));
                quad.corner_radii = Corners::all(rad);
                window.paint_quad(quad);
            }
            if let Some(stroke) = paint.stroke {
                if stroke.dash.is_none() {
                    let w = px((stroke.width as f32 * ctx.stroke_scale(transform)).max(1.0 / ctx.display_dpi));
                    let mut quad = outline(rect, to_hsla(stroke.color, opacity), BorderStyle::Solid);
                    quad.corner_radii = Corners::all(rad);
                    quad.border_widths = Edges::all(w);
                    window.paint_quad(quad);
                } else {
                    let cmds = rounded_rect_commands(*bounds, *radius);
                    paint_commands(ctx, &cmds, DrawPaint { fill: None, stroke: Some(stroke) }, transform, opacity, window);
                }
            }
        }
        DrawItem::Circle {
            center,
            radius,
            paint,
        } => {
            paint_ellipse(ctx, *center, [*radius, *radius], *paint, transform, opacity, window);
        }
        DrawItem::Ellipse {
            center,
            radii,
            paint,
        } => {
            paint_ellipse(ctx, *center, *radii, *paint, transform, opacity, window);
        }
        DrawItem::Polygon { points, paint } => {
            paint_polygon(ctx, points, *paint, transform, opacity, window);
        }
        DrawItem::Path(path) => {
            paint_draw_path(ctx, path, transform, opacity, window);
        }
        DrawItem::WindowedPath {
            path,
            window: clip_win,
        } => {
            let mask_bounds = ctx.map_box(
                DrawBox {
                    x: clip_win.frame.min[0],
                    y: clip_win.frame.min[1],
                    width: (clip_win.frame.max[0] - clip_win.frame.min[0]).max(0.0),
                    height: (clip_win.frame.max[1] - clip_win.frame.min[1]).max(0.0),
                },
                transform,
            );
            window.with_content_mask(Some(ContentMask { bounds: mask_bounds }), |window| {
                paint_draw_path(ctx, path, transform, opacity, window);
                if let Some(bg) = ctx.canvas_bg {
                    let bg_hsla = to_hsla(bg, opacity);
                    for cut in &clip_win.cutouts {
                        let cut_bounds = ctx.map_box(
                            DrawBox {
                                x: cut.min[0],
                                y: cut.min[1],
                                width: (cut.max[0] - cut.min[0]).max(0.0),
                                height: (cut.max[1] - cut.min[1]).max(0.0),
                            },
                            transform,
                        );
                        window.paint_quad(fill(cut_bounds, bg_hsla));
                    }
                }
            });
        }
        DrawItem::Text(text) => {
            paint_text_run(
                ctx,
                &text.text,
                text.position,
                text.dy,
                text.anchor,
                text.baseline,
                &text.style,
                transform,
                opacity,
                window,
                cx,
            );
        }
        DrawItem::TextRuns(runs) => {
            for run in &runs.runs {
                paint_text_run(
                    ctx,
                    &run.text,
                    run.position,
                    run.dy,
                    runs.anchor,
                    runs.baseline,
                    &runs.style,
                    transform,
                    opacity,
                    window,
                    cx,
                );
            }
        }
    }
}

fn paint_polygon(
    ctx: &PaintCtx,
    points: &[[f64; 2]],
    paint: DrawPaint,
    transform: Option<DrawGroupTransform>,
    opacity: f32,
    window: &mut Window,
) {
    if points.len() < 2 {
        return;
    }
    let mapped: Vec<Point<Pixels>> = points
        .iter()
        .map(|&[x, y]| ctx.map_pt(x, y, transform))
        .collect();
    if let Some(fill_col) = paint.fill {
        let mut builder = PathBuilder::fill();
        builder.add_polygon(&mapped, true);
        if let Ok(built) = builder.build() {
            window.paint_path(built, to_hsla(fill_col, opacity));
        }
    }
    if let Some(stroke) = paint.stroke {
        let mut builder = stroke_builder(ctx, stroke, transform);
        builder.add_polygon(&mapped, true);
        if let Ok(built) = builder.build() {
            window.paint_path(built, to_hsla(stroke.color, opacity));
        }
    }
}

fn paint_ellipse(
    ctx: &PaintCtx,
    center: [f64; 2],
    radii: [f64; 2],
    paint: DrawPaint,
    transform: Option<DrawGroupTransform>,
    opacity: f32,
    window: &mut Window,
) {
    let [cx, cy] = center;
    let [rx, ry] = radii;
    if rx <= 0.0 || ry <= 0.0 {
        return;
    }
    let cmds = [
        DrawPathCommand::MoveTo { end: [cx + rx, cy] },
        DrawPathCommand::ArcTo {
            radii: [rx, ry],
            x_axis_rotation_deg: 0.0,
            large_arc: false,
            clockwise: true,
            end: [cx - rx, cy],
        },
        DrawPathCommand::ArcTo {
            radii: [rx, ry],
            x_axis_rotation_deg: 0.0,
            large_arc: false,
            clockwise: true,
            end: [cx + rx, cy],
        },
        DrawPathCommand::Close,
    ];
    paint_commands(ctx, &cmds, paint, transform, opacity, window);
}

fn paint_draw_path(
    ctx: &PaintCtx,
    path: &DrawPath,
    transform: Option<DrawGroupTransform>,
    opacity: f32,
    window: &mut Window,
) {
    if path.commands.is_empty() {
        return;
    }
    let mask_bounds = path
        .clips
        .iter()
        .map(|clip| match clip {
            DrawLocalClip::Rect { bounds, .. } => ctx.map_local_box(*bounds, None, transform),
            DrawLocalClip::TransformedRect {
                bounds,
                transform: local,
            } => ctx.map_local_box(*bounds, Some(*local), transform),
        })
        .reduce(|a, b| a.intersect(&b));
    if let Some(mask_bounds) = mask_bounds {
        window.with_content_mask(Some(ContentMask { bounds: mask_bounds }), |window| {
            paint_commands(ctx, &path.commands, path.paint, transform, opacity, window);
        });
    } else {
        paint_commands(ctx, &path.commands, path.paint, transform, opacity, window);
    }
}

fn paint_commands(
    ctx: &PaintCtx,
    commands: &[DrawPathCommand],
    paint: DrawPaint,
    transform: Option<DrawGroupTransform>,
    opacity: f32,
    window: &mut Window,
) {
    if commands.is_empty() {
        return;
    }
    if let Some(fill_col) = paint.fill {
        let mut builder = PathBuilder::fill();
        if feed_commands(&mut builder, ctx, commands, transform)
            && let Ok(built) = builder.build()
        {
            window.paint_path(built, to_hsla(fill_col, opacity));
        }
    }
    if let Some(stroke) = paint.stroke
        && stroke.width > 0.0
    {
        let mut builder = stroke_builder(ctx, stroke, transform);
        if feed_commands(&mut builder, ctx, commands, transform)
            && let Ok(built) = builder.build()
        {
            window.paint_path(built, to_hsla(stroke.color, opacity));
        }
    }
}

fn stroke_builder(
    ctx: &PaintCtx,
    stroke: DrawStroke,
    transform: Option<DrawGroupTransform>,
) -> PathBuilder {
    let s = ctx.stroke_scale(transform);
    let mut builder = PathBuilder::stroke(px((stroke.width as f32 * s).max(1.0 / ctx.display_dpi)));
    if let Some([dash, gap]) = stroke.dash
        && dash > 0.0
        && gap >= 0.0
        && dash + gap > 0.0
    {
        builder = builder.dash_array(&[px(dash as f32 * s), px(gap as f32 * s)]);
    }
    builder
}

fn feed_commands(
    builder: &mut PathBuilder,
    ctx: &PaintCtx,
    commands: &[DrawPathCommand],
    transform: Option<DrawGroupTransform>,
) -> bool {
    let mut has_segment = false;
    let s = ctx.stroke_scale(transform);
    for &cmd in commands {
        match cmd {
            DrawPathCommand::MoveTo { end } => {
                builder.move_to(ctx.map_pt(end[0], end[1], transform));
            }
            DrawPathCommand::LineTo { end } => {
                builder.line_to(ctx.map_pt(end[0], end[1], transform));
                has_segment = true;
            }
            DrawPathCommand::QuadTo { control, end } => {
                builder.curve_to(
                    ctx.map_pt(end[0], end[1], transform),
                    ctx.map_pt(control[0], control[1], transform),
                );
                has_segment = true;
            }
            DrawPathCommand::CubicTo {
                control1,
                control2,
                end,
            } => {
                builder.cubic_bezier_to(
                    ctx.map_pt(end[0], end[1], transform),
                    ctx.map_pt(control1[0], control1[1], transform),
                    ctx.map_pt(control2[0], control2[1], transform),
                );
                has_segment = true;
            }
            DrawPathCommand::ArcTo {
                radii,
                x_axis_rotation_deg,
                large_arc,
                clockwise,
                end,
            } => {
                builder.arc_to(
                    point(px(radii[0] as f32 * s), px(radii[1] as f32 * s)),
                    px(x_axis_rotation_deg as f32),
                    large_arc,
                    clockwise,
                    ctx.map_pt(end[0], end[1], transform),
                );
                has_segment = true;
            }
            DrawPathCommand::Close => {
                builder.close();
            }
        }
    }
    has_segment
}

fn rounded_rect_commands(b: DrawBox, radius: f64) -> [DrawPathCommand; 10] {
    let r = radius.min(b.width / 2.0).min(b.height / 2.0).max(0.0);
    let (x0, y0, x1, y1) = (b.x, b.y, b.x + b.width, b.y + b.height);
    [
        DrawPathCommand::MoveTo { end: [x0 + r, y0] },
        DrawPathCommand::LineTo { end: [x1 - r, y0] },
        DrawPathCommand::ArcTo {
            radii: [r, r],
            x_axis_rotation_deg: 0.0,
            large_arc: false,
            clockwise: true,
            end: [x1, y0 + r],
        },
        DrawPathCommand::LineTo { end: [x1, y1 - r] },
        DrawPathCommand::ArcTo {
            radii: [r, r],
            x_axis_rotation_deg: 0.0,
            large_arc: false,
            clockwise: true,
            end: [x1 - r, y1],
        },
        DrawPathCommand::LineTo { end: [x0 + r, y1] },
        DrawPathCommand::ArcTo {
            radii: [r, r],
            x_axis_rotation_deg: 0.0,
            large_arc: false,
            clockwise: true,
            end: [x0, y1 - r],
        },
        DrawPathCommand::LineTo { end: [x0, y0 + r] },
        DrawPathCommand::ArcTo {
            radii: [r, r],
            x_axis_rotation_deg: 0.0,
            large_arc: false,
            clockwise: true,
            end: [x0 + r, y0],
        },
        DrawPathCommand::Close,
    ]
}

#[allow(clippy::too_many_arguments)]
fn paint_text_run(
    ctx: &PaintCtx,
    text: &str,
    position: [f64; 2],
    dy: f64,
    anchor: DrawTextAnchor,
    baseline: DrawTextBaseline,
    style: &DrawTextStyle,
    transform: Option<DrawGroupTransform>,
    opacity: f32,
    window: &mut Window,
    cx: &mut App,
) {
    if text.is_empty() {
        return;
    }
    let scale = ctx.stroke_scale(transform);
    let font_size = px((style.size as f32 * scale).max(6.0));
    let pos = ctx.map_pt(position[0], position[1] + dy, transform);
    let font_name = pick_font_family(style);
    let weight = FontWeight(style.weight.map_or(400.0, f32::from));
    let font_style = match style.style {
        DrawFontStyle::Normal => FontStyle::Normal,
        DrawFontStyle::Italic => FontStyle::Italic,
        DrawFontStyle::Oblique => FontStyle::Oblique,
    };
    let font = Font {
        family: SharedString::from(font_name),
        features: Default::default(),
        fallbacks: None,
        weight,
        style: font_style,
    };
    let run = TextRun {
        len: text.len(),
        font,
        color: to_hsla(style.fill, opacity),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window
        .text_system()
        .shape_line(SharedString::from(text.to_owned()), font_size, &[run], None);
    let line_height = shaped.ascent + shaped.descent;
    let x = match anchor {
        DrawTextAnchor::Start => pos.x,
        DrawTextAnchor::Middle => pos.x - shaped.width * 0.5,
        DrawTextAnchor::End => pos.x - shaped.width,
    };
    let y = match baseline {
        DrawTextBaseline::Alphabetic => pos.y - shaped.ascent,
        // CJK 混排字体（如 Microsoft YaHei）的 winAscent 显著大于 winDescent，直接按 (ascent+descent)/2 会使字形整体偏上/偏下；
        // 按 0.35em 估算视觉中心相对基线的高度，确保甘特图、序号圆圈与节点文字在跨字体时保持居中。
        DrawTextBaseline::Central | DrawTextBaseline::Middle => {
            pos.y + font_size * 0.35 - shaped.ascent
        }
    };
    let snapped = point(
        snap_px(x, ctx.display_dpi),
        snap_px(y, ctx.display_dpi),
    );
    let _ = shaped.paint(snapped, line_height, window, cx);
}

pub(super) fn pick_font_family(style: &DrawTextStyle) -> &'static str {
    let mono = style.families.iter().any(|fam| match fam {
        DrawFontFamily::Generic(DrawGenericFontFamily::Monospace) => true,
        DrawFontFamily::Named(name) => name.eq_ignore_ascii_case("monospace"),
        _ => false,
    });
    if mono { MONO_FONT } else { UI_FONT }
}

/// 与 [`pick_font_family`] 共享同一套等宽/UI 字体判定规则，供后台 `LineTextMeasurer` 复用。
pub(super) fn pick_font_family_from_css(font_family: Option<&str>) -> &'static str {
    let Some(raw) = font_family else {
        return UI_FONT;
    };
    let mono = raw.split(',').any(|token| {
        let cleaned = token.trim().trim_matches(|c| c == '"' || c == '\'');
        cleaned.eq_ignore_ascii_case("monospace")
    });
    if mono { MONO_FONT } else { UI_FONT }
}
