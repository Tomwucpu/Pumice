//! 共享 SVG 光栅化与系统 CJK 字体按需 memmap 工具。

use std::{path::PathBuf, sync::Arc};

use gpui::{Bounds, RenderImage, Size};

/// 单次 SVG 光栅化的尺寸与内存预算约束。
#[derive(Clone, Copy, Debug)]
pub(super) struct RasterBounds {
    pub target_scale: f32,
    pub max_edge_px: f32,
    pub max_pixels: u64,
}

impl RasterBounds {
    /// 按显示缩放率构建图表光栅化边界：始终不低于 `2.0x`，在高分屏上同步提升至最高 `3.0x`，确保不模糊。
    pub fn diagram_for_dpi(scale_factor: f32) -> Self {
        Self::for_dpi(scale_factor, 8_388_608)
    }

    /// 按显示缩放率构建公式光栅化边界：与图表保持一致的 `2.0x`–`3.0x` DPI 自适应策略。
    pub fn math_for_dpi(scale_factor: f32) -> Self {
        Self::for_dpi(scale_factor, 8_000_000)
    }

    /// 按显示缩放率构建图片与裸 `<svg>` 光栅化边界：`2.0x`–`3.0x` DPI 自适应，单边 <= 4096px，总像素 <= 8 MP。
    pub fn picture_svg_for_dpi(scale_factor: f32) -> Self {
        let dpi = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            2.0
        };
        Self {
            target_scale: dpi.clamp(2.0, 3.0),
            max_edge_px: 4096.0,
            max_pixels: 8_388_608,
        }
    }

    fn for_dpi(scale_factor: f32, max_pixels: u64) -> Self {
        let dpi = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            2.0
        };
        let target_scale = dpi.clamp(2.0, 3.0);
        Self {
            target_scale,
            max_edge_px: (1536.0 * target_scale).min(4096.0),
            max_pixels,
        }
    }
}

/// 光栅化完成后的 GPUI 纹理图像、像素内存占用与实际光栅倍率。
pub(super) struct RasterizedImage {
    pub image: Arc<RenderImage>,
    pub byte_len: usize,
    /// 实际像素倍率（`pixmap 宽 / 逻辑宽`），可能因尺寸/内存预算低于 `target_scale`。
    pub scale: f32,
}

/// 按可见区域光栅化后的标清贴片结果。
pub(super) struct RasterizedRegion {
    pub image: Arc<RenderImage>,
    /// 实际像素倍率（输出像素 / 逻辑像素），可能因像素预算被等比降低。
    pub scale: f32,
}

/// 字体映射状态：仅在首次遇到 `<text>` 节点时按需 memmap 白名单系统字体（中文、西文、粗体、斜体与等宽），避免常驻内存拷贝与全量扫盘。
pub(super) struct FontState {
    pub options: resvg::usvg::Options<'static>,
    cjk_loaded: bool,
    cjk_family: Option<String>,
}

impl FontState {
    pub fn new() -> Self {
        Self {
            options: resvg::usvg::Options::default(),
            cjk_loaded: false,
            cjk_family: None,
        }
    }

    /// 供用户输入的裸 `<svg>` 使用的安全隔离字体配置：禁用本地文件与外部字符串资源解析，仅保留内存 `data:` 图片。
    pub fn new_sandboxed() -> Self {
        let mut state = Self::new();
        state.options.resources_dir = None;
        state.options.image_href_resolver.resolve_string = Box::new(|_, _| None);
        state
    }

    pub fn ensure_cjk_font(&mut self) -> Option<&str> {
        if !self.cjk_loaded {
            self.cjk_loaded = true;
            let db = self.options.fontdb_mut();
            let mut loaded_any = false;
            for candidate in system_font_candidates() {
                if candidate.is_file() && db.load_font_file(&candidate).is_ok() {
                    loaded_any = true;
                }
            }
            if !loaded_any {
                db.load_system_fonts();
            }
            let sans_family = pick_loaded_family(
                db,
                &[
                    "Segoe UI Variable Text",
                    "Segoe UI",
                    "Microsoft YaHei",
                    "DengXian",
                    "PingFang SC",
                    "Noto Sans CJK SC",
                    "Noto Sans SC",
                    "SimHei",
                ],
            )
            .or_else(|| {
                db.faces()
                    .next()
                    .and_then(|face| face.families.first())
                    .map(|(name, _)| name.clone())
            });
            let mono_family = pick_loaded_family(
                db,
                &[
                    "Cascadia Code",
                    "Cascadia Mono",
                    "Consolas",
                    "JetBrains Mono",
                    "Menlo",
                    "DejaVu Sans Mono",
                    "Noto Sans Mono CJK SC",
                ],
            );
            if let Some(mono) = mono_family {
                db.set_monospace_family(mono);
            }
            if let Some(family) = sans_family {
                db.set_sans_serif_family(family.clone());
                self.options.font_family = family.clone();
                self.cjk_family = Some(family);
            }
        }
        self.cjk_family.as_deref()
    }
}

fn pick_loaded_family(db: &resvg::usvg::fontdb::Database, preferred: &[&str]) -> Option<String> {
    for target in preferred {
        if let Some(found) = db
            .faces()
            .flat_map(|face| face.families.iter())
            .find(|(name, _)| name.eq_ignore_ascii_case(target))
            .map(|(name, _)| name.clone())
        {
            return Some(found);
        }
    }
    None
}

fn system_font_candidates() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let root = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join("Fonts");
        // 按明确白名单加载：中文字体（常规/粗体）、西文 UI 字体（常规/粗体/斜体）、等宽字体（常规/粗体）及后备中文字体。
        [
            "msyh.ttc",
            "msyhbd.ttc",
            "segoeui.ttf",
            "segoeuib.ttf",
            "segoeuii.ttf",
            "CascadiaCode.ttf",
            "consola.ttf",
            "consolab.ttf",
            "Deng.ttf",
            "simhei.ttf",
        ]
        .into_iter()
        .map(|name| root.join(name))
        .collect()
    }
    #[cfg(not(windows))]
    {
        [
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/SFNS.ttf",
            "/System/Library/Fonts/Menlo.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
            "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect()
    }
}

/// 仅为根 `<svg>` 补齐缺失的命名空间和继承前景色，由 SVG 自行解析 `currentColor`。
pub(super) fn prepare_svg_source(raw: &str, fg_hex: Option<&str>) -> String {
    let raw = raw.trim_start_matches('\u{feff}').trim();
    let Some(svg_pos) = find_svg_open_tag_start(raw) else {
        return raw.to_owned();
    };
    let tail = &raw[svg_pos..];
    let Some(end) = super::html_parse::find_tag_end(tail) else {
        return raw.to_owned();
    };
    let open_tag = tail[..end].trim_end();
    let attr_end = open_tag.strip_suffix('/').unwrap_or(open_tag).len();
    let (_, attrs) = super::html_parse::parse_open_tag(&tail[1..attr_end]);
    let need_xmlns = !attrs.iter().any(|(name, _)| name == "xmlns");
    let need_color = fg_hex.is_some() && !attrs.iter().any(|(name, _)| name == "color");
    if !need_xmlns && !need_color {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len() + 56);
    out.push_str(&raw[..svg_pos + attr_end]);
    if need_xmlns {
        out.push_str(r#" xmlns="http://www.w3.org/2000/svg""#);
    }
    if let Some(hex) = fg_hex
        && need_color
    {
        out.push_str(" color=\"");
        out.push_str(hex);
        out.push('"');
    }
    out.push_str(&tail[attr_end..]);
    out
}

fn find_svg_open_tag_start(raw: &str) -> Option<usize> {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let rel = raw[i..].find('<')?;
        let pos = i + rel;
        let tail = &raw[pos..];
        if tail.starts_with("<!--") {
            let end = tail[4..].find("-->")?;
            i = pos + 4 + end + 3;
            continue;
        }
        if tail.starts_with("<?") {
            let end = tail[2..].find("?>")?;
            i = pos + 2 + end + 2;
            continue;
        }
        if tail.starts_with("<!") {
            let end = super::html_parse::find_tag_end(tail)?;
            i = pos + end + 1;
            continue;
        }
        if tail.len() >= 4
            && tail.as_bytes()[1..4].eq_ignore_ascii_case(b"svg")
            && tail
                .as_bytes()
                .get(4)
                .is_none_or(|&b| b.is_ascii_whitespace() || b == b'>' || b == b'/')
        {
            return Some(pos);
        }
        return None;
    }
    None
}

fn contains_svg_text_tag(bytes: &[u8]) -> bool {
    const NEEDLE: &[u8] = b"<text";
    let mut i = 0usize;
    while i + NEEDLE.len() <= bytes.len() {
        if bytes[i..i + NEEDLE.len()].eq_ignore_ascii_case(NEEDLE)
            && bytes
                .get(i + NEEDLE.len())
                .is_none_or(|&b| b.is_ascii_whitespace() || b == b'>' || b == b'/')
        {
            return true;
        }
        i += 1;
    }
    false
}

/// 规范化 `usvg::Tree::size()`：过滤非有限值/零值，并将极端超大逻辑尺寸等比压缩至 `IMAGE_DIM_MAX_PX` 以内。
pub(super) fn normalize_svg_logical_size(raw_w: f32, raw_h: f32) -> Result<(f32, f32), String> {
    let w = f64::from(raw_w);
    let h = f64::from(raw_h);
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return Err("SVG 尺寸无效".to_owned());
    }
    let max_dim = w.max(h);
    let limit = f64::from(pumice_core::IMAGE_DIM_MAX_PX);
    if max_dim > limit {
        let scale = limit / max_dim;
        return Ok(((w * scale).max(1.0) as f32, (h * scale).max(1.0) as f32));
    }
    Ok((w.max(1.0) as f32, h.max(1.0) as f32))
}

/// 使用沙箱隔离的 `resvg::usvg` 配置光栅化任意 SVG 字节（裸 `<svg>`、本地 `.svg`、远程或 `data:image/svg+xml`）。
///
/// 禁用本地文件与外部 URL 资源解析，不执行脚本，按需加载白名单系统 CJK/等宽字体，并规范化异常逻辑尺寸。
pub(super) fn rasterize_sandboxed_svg_bytes(
    bytes: &[u8],
    fg_hex: Option<&str>,
    bounds: RasterBounds,
    fonts: &mut FontState,
) -> Result<(RasterizedImage, (f32, f32)), String> {
    if bytes.is_empty() {
        return Err("SVG 内容为空".to_owned());
    }
    if bytes.len() > pumice_storage::MAX_SVG_SOURCE_BYTES {
        return Err("SVG 内容过大".to_owned());
    }
    if contains_svg_text_tag(bytes) {
        fonts.ensure_cjk_font();
    }
    let tree = match std::str::from_utf8(bytes) {
        Ok(text) => {
            let prepared = prepare_svg_source(text, fg_hex);
            resvg::usvg::Tree::from_str(&prepared, &fonts.options)
                .map_err(|err| format!("SVG 解析失败：{err}"))?
        }
        Err(_) => resvg::usvg::Tree::from_data(bytes, &fonts.options)
            .map_err(|err| format!("SVG 解析失败：{err}"))?,
    };
    let size = tree.size();
    let (logical_w, logical_h) = normalize_svg_logical_size(size.width(), size.height())?;
    let raster = rasterize_tree_to_render_image(&tree, logical_w, logical_h, bounds)?;
    Ok((raster, (logical_w, logical_h)))
}

/// 将解析好的 `usvg::Tree` 光栅化为预乘直通 BGRA 的 GPUI `RenderImage`。
pub(super) fn rasterize_tree_to_render_image(
    tree: &resvg::usvg::Tree,
    logical_w: f32,
    logical_h: f32,
    bounds: RasterBounds,
) -> Result<RasterizedImage, String> {
    let pixmap = render_tree_to_pixmap(tree, logical_w, logical_h, bounds)?;
    let w = pixmap.width();
    let h = pixmap.height();
    let mut bytes = pixmap.take();
    unpremultiply_and_swap_bgra(&mut bytes);
    let byte_len = bytes.len();
    let image = image::RgbaImage::from_raw(w, h, bytes).ok_or("图像像素格式错误")?;
    Ok(RasterizedImage {
        image: Arc::new(RenderImage::new([image::Frame::new(image)])),
        byte_len,
        scale: (f64::from(w) / f64::from(logical_w)) as f32,
    })
}

/// 按逻辑坐标区域 `region` 与目标像素倍率 `scale` 光栅化 SVG 的局部贴片。
///
/// 输出像素数超过 `max_pixels` 时等比降低倍率，保证单次贴片内存受控。
pub(super) fn rasterize_region(
    tree: &resvg::usvg::Tree,
    region: Bounds<f32>,
    logical: Size<f32>,
    scale: f32,
    max_pixels: u64,
) -> Result<RasterizedRegion, String> {
    let tree_size = tree.size();
    if !tree_size.width().is_finite()
        || !tree_size.height().is_finite()
        || tree_size.width() <= 0.0
        || tree_size.height() <= 0.0
        || !logical.width.is_finite()
        || !logical.height.is_finite()
        || logical.width <= 0.0
        || logical.height <= 0.0
        || !region.origin.x.is_finite()
        || !region.origin.y.is_finite()
        || !region.size.width.is_finite()
        || !region.size.height.is_finite()
        || region.size.width <= 0.0
        || region.size.height <= 0.0
        || !scale.is_finite()
        || scale <= 0.0
    {
        return Err("SVG 区域尺寸无效".to_owned());
    }
    let max_pixels = max_pixels.max(1);
    let mut out_scale = scale;
    let raw_pixels = f64::from(region.size.width)
        * f64::from(region.size.height)
        * f64::from(out_scale)
        * f64::from(out_scale);
    if raw_pixels > max_pixels as f64 {
        out_scale *= (max_pixels as f64 / raw_pixels).sqrt() as f32;
    }
    let mut w = (region.size.width * out_scale).ceil().max(1.0) as u32;
    let mut h = (region.size.height * out_scale).ceil().max(1.0) as u32;
    // 向上取整后仍可能略微超出预算，按比例回退直至满足硬性上限。
    let mut guard = 0;
    while u64::from(w) * u64::from(h) > max_pixels && guard < 64 {
        out_scale *= 0.98;
        w = (region.size.width * out_scale).ceil().max(1.0) as u32;
        h = (region.size.height * out_scale).ceil().max(1.0) as u32;
        guard += 1;
    }
    if u64::from(w) * u64::from(h) > max_pixels {
        return Err("区域图像尺寸超出限制".to_owned());
    }
    let sx = out_scale * logical.width / tree_size.width();
    let sy = out_scale * logical.height / tree_size.height();
    // 逻辑坐标 -> tree 坐标后再平移，保证局部贴片与整图坐标系严格一致。
    let tree_region_x = region.origin.x * tree_size.width() / logical.width;
    let tree_region_y = region.origin.y * tree_size.height() / logical.height;
    let transform =
        resvg::tiny_skia::Transform::from_scale(sx, sy).pre_translate(-tree_region_x, -tree_region_y);
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h).ok_or("无法分配图像缓冲区")?;
    resvg::render(tree, transform, &mut pixmap.as_mut());
    let mut bytes = pixmap.take();
    unpremultiply_and_swap_bgra(&mut bytes);
    let image = image::RgbaImage::from_raw(w, h, bytes).ok_or("图像像素格式错误")?;
    Ok(RasterizedRegion {
        image: Arc::new(RenderImage::new([image::Frame::new(image)])),
        scale: out_scale,
    })
}

fn render_tree_to_pixmap(
    tree: &resvg::usvg::Tree,
    logical_w: f32,
    logical_h: f32,
    bounds: RasterBounds,
) -> Result<resvg::tiny_skia::Pixmap, String> {
    let tree_w = f64::from(tree.size().width());
    let tree_h = f64::from(tree.size().height());
    if !logical_w.is_finite()
        || !logical_h.is_finite()
        || logical_w <= 0.0
        || logical_h <= 0.0
        || !tree_w.is_finite()
        || !tree_h.is_finite()
        || tree_w <= 0.0
        || tree_h <= 0.0
    {
        return Err("SVG 尺寸无效".to_owned());
    }
    let lw = f64::from(logical_w);
    let lh = f64::from(logical_h);
    let max_dim = lw.max(lh);
    let max_edge_f64 = f64::from(bounds.max_edge_px).clamp(1.0, 4096.0);
    let max_pixels = bounds.max_pixels.max(1);
    let edge_scale = max_edge_f64 / max_dim;
    let pixel_scale = (max_pixels as f64 / (lw * lh)).sqrt();
    let target = if bounds.target_scale.is_finite() && bounds.target_scale > 0.0 {
        f64::from(bounds.target_scale)
    } else {
        2.0
    };
    let mut scale = target.min(edge_scale).min(pixel_scale);
    if !scale.is_finite() || scale <= 0.0 {
        return Err("SVG 尺寸无效".to_owned());
    }
    let max_edge = max_edge_f64.floor().max(1.0) as u32;
    let mut w = (lw * scale).ceil().clamp(1.0, f64::from(max_edge)) as u32;
    let mut h = (lh * scale).ceil().clamp(1.0, f64::from(max_edge)) as u32;
    let mut guard = 0;
    while u64::from(w) * u64::from(h) > max_pixels && guard < 64 {
        scale *= 0.98;
        w = (lw * scale).ceil().clamp(1.0, f64::from(max_edge)) as u32;
        h = (lh * scale).ceil().clamp(1.0, f64::from(max_edge)) as u32;
        guard += 1;
    }
    if u64::from(w) * u64::from(h) > max_pixels {
        return Err("图像尺寸超出限制".to_owned());
    }
    let sx = (f64::from(w) / tree_w) as f32;
    let sy = (f64::from(h) / tree_h) as f32;
    if !sx.is_finite() || !sy.is_finite() || sx <= 0.0 || sy <= 0.0 {
        return Err("SVG 缩放系数无效".to_owned());
    }
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h).ok_or("无法分配图像缓冲区")?;
    let transform = resvg::tiny_skia::Transform::from_scale(sx, sy);
    resvg::render(tree, transform, &mut pixmap.as_mut());
    Ok(pixmap)
}

fn unpremultiply_and_swap_bgra(bytes: &mut [u8]) {
    for pixel in bytes.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        if alpha == 0 {
            continue;
        }
        if alpha == 255 {
            pixel.swap(0, 2);
            continue;
        }
        for channel in &mut pixel[..3] {
            *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
        }
        pixel.swap(0, 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterizes_basic_svg_with_cjk() {
        let mut fonts = FontState::new();
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="40" viewBox="0 0 120 40">
            <rect x="2" y="2" width="116" height="36" rx="4" fill="#eeeeee" stroke="#333333"/>
            <text x="60" y="24" text-anchor="middle" font-size="14" fill="#111111">测试节点</text>
        </svg>"##;
        fonts.ensure_cjk_font();
        let tree = resvg::usvg::Tree::from_str(svg, &fonts.options).expect("SVG parse");
        let raster = rasterize_tree_to_render_image(&tree, 120.0, 40.0, RasterBounds::diagram_for_dpi(2.0))
            .expect("SVG rasterize");
        assert!(raster.byte_len > 0);
        assert_eq!(raster.image.size(0).width.0, 240);
        assert_eq!(raster.image.size(0).height.0, 80);
        assert!((raster.scale - 2.0).abs() < 0.01);

        for (dpi, expected_w, expected_h) in [
            (1.0_f32, 240, 80),
            (1.5_f32, 240, 80),
            (2.0_f32, 240, 80),
            (2.5_f32, 300, 100),
        ] {
            let bounds = RasterBounds::diagram_for_dpi(dpi);
            let out = rasterize_tree_to_render_image(&tree, 120.0, 40.0, bounds)
                .expect("SVG rasterize for dpi");
            assert_eq!(out.image.size(0).width.0, expected_w);
            assert_eq!(out.image.size(0).height.0, expected_h);
        }

        // 公式采用与图表一致的 DPI 自适应策略，但保持原有像素预算上限。
        assert_eq!(RasterBounds::math_for_dpi(1.0).target_scale, 2.0);
        assert_eq!(RasterBounds::math_for_dpi(2.5).target_scale, 2.5);
        assert_eq!(RasterBounds::math_for_dpi(4.0).target_scale, 3.0);
        assert_eq!(RasterBounds::math_for_dpi(2.5).max_pixels, 8_000_000);
        let hi = rasterize_tree_to_render_image(&tree, 120.0, 40.0, RasterBounds::math_for_dpi(2.5))
            .expect("SVG rasterize for math dpi");
        assert_eq!(hi.image.size(0).width.0, 300);
        assert!((hi.scale - 2.5).abs() < 0.01);
    }

    fn parse_color_svg() -> (FontState, resvg::usvg::Tree) {
        let fonts = FontState::new();
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
            <rect x="0" y="0" width="50" height="100" fill="#ff0000"/>
            <rect x="50" y="0" width="50" height="100" fill="#0000ff"/>
        </svg>"##;
        let tree = resvg::usvg::Tree::from_str(svg, &fonts.options).expect("SVG parse");
        (fonts, tree)
    }

    #[test]
    fn rasterize_region_maps_offsets_and_colors_correctly() {
        let (_fonts, tree) = parse_color_svg();
        let logical = gpui::size(100.0, 100.0);
        let region = Bounds::new(gpui::point(50.0, 0.0), gpui::size(50.0, 100.0));
        let out = rasterize_region(&tree, region, logical, 2.0, 10_000_000).expect("region raster");
        let dims = out.image.size(0);
        assert_eq!(dims.width.0, 100);
        assert_eq!(dims.height.0, 200);
        assert!((out.scale - 2.0).abs() < 1e-3);
        let bytes = out.image.as_bytes(0).expect("bytes");
        // 仅包含右半部分蓝色区域：GPUI 纹理为 BGRA，蓝色像素为 [255, 0, 0, 255]。
        let left = &bytes[0..4];
        assert_eq!(left[0], 255);
        assert_eq!(left[1], 0);
        assert_eq!(left[2], 0);
        assert_eq!(left[3], 255);
        assert!(bytes.chunks_exact(4).all(|pixel| pixel[0] == 255 && pixel[1] == 0 && pixel[2] == 0));

        // 左半部分红色区域应映射为 [0, 0, 255, 255]。
        let left_region = Bounds::new(gpui::point(0.0, 0.0), gpui::size(50.0, 100.0));
        let out_red = rasterize_region(&tree, left_region, logical, 1.0, 10_000_000).expect("red raster");
        let red_bytes = out_red.image.as_bytes(0).expect("bytes");
        let red = &red_bytes[0..4];
        assert_eq!(red[0], 0);
        assert_eq!(red[1], 0);
        assert_eq!(red[2], 255);
        assert_eq!(red[3], 255);
    }

    #[test]
    fn rasterize_region_respects_pixel_budget_including_16x_extreme() {
        let (_fonts, tree) = parse_color_svg();
        let logical = gpui::size(100.0, 100.0);
        let full = Bounds::new(gpui::point(0.0, 0.0), gpui::size(100.0, 100.0));

        // 无预算压力时 16x 应输出 1600×1600。
        let exact = rasterize_region(&tree, full, logical, 16.0, 4_000_000).expect("16x raster");
        assert_eq!(exact.image.size(0).width.0, 1600);
        assert_eq!(exact.image.size(0).height.0, 1600);

        // 预算受限时（含 16x 极端倍率）输出像素数不得超过预算，且长宽比保持。
        for (scale, budget) in [(16.0_f32, 500_000_u64), (16.0, 100_000), (3.5, 12_000)] {
            let out = rasterize_region(&tree, full, logical, scale, budget).expect("budget raster");
            let dims = out.image.size(0);
            let pixels = dims.width.0.max(0) as u64 * dims.height.0.max(0) as u64;
            assert!(
                pixels <= budget,
                "scale={scale}, budget={budget}, got={}x{}={pixels}",
                dims.width.0,
                dims.height.0
            );
            assert!(out.scale > 0.0 && out.scale <= scale + 1e-4);
            assert!(dims.width.0.abs_diff(dims.height.0) <= 1);
        }

        // 预算降低后区域偏移仍正确：局部右半部分整片为蓝色。
        let right = Bounds::new(gpui::point(50.0, 0.0), gpui::size(50.0, 100.0));
        let out = rasterize_region(&tree, right, logical, 16.0, 80_000).expect("budget region");
        let dims = out.image.size(0);
        assert!((dims.width.0.max(0) as u64) * (dims.height.0.max(0) as u64) <= 80_000);
        let bytes = out.image.as_bytes(0).expect("bytes");
        assert!(bytes.chunks_exact(4).all(|pixel| pixel[3] == 255 && pixel[0] > 200 && pixel[2] < 30));
    }

    #[test]
    fn loads_cjk_bold_and_monospace_fonts_for_resvg_fallback() {
        let mut fonts = FontState::new();
        assert!(fonts.ensure_cjk_font().is_some());
        let db = &fonts.options.fontdb;
        let face_count = db.faces().count();
        assert!(face_count >= 2, "expected multiple font faces loaded, got {face_count}");
        // 验证等宽字体（如 Cascadia Code / Consolas）可用，防止时序图 alt 等 monospace 标签消失。
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="32" viewBox="0 0 80 32">
            <rect x="0" y="0" width="80" height="32" fill="#E4EDFF"/>
            <text x="40" y="16" text-anchor="middle" dominant-baseline="middle"
                  font-family="JetBrains Mono, Cascadia Mono, Consolas, monospace"
                  font-size="14" font-weight="500" fill="#0F172A">alt</text>
        </svg>"##;
        let tree = resvg::usvg::Tree::from_str(svg, &fonts.options).expect("SVG parse");
        let mut pixmap = resvg::tiny_skia::Pixmap::new(160, 64).expect("pixmap");
        let tx = resvg::tiny_skia::Transform::from_scale(2.0, 2.0);
        resvg::render(&tree, tx, &mut pixmap.as_mut());
        let dark_pixels = pixmap
            .pixels()
            .iter()
            .filter(|p| p.alpha() > 200 && p.red() < 80 && p.green() < 80 && p.blue() < 100)
            .count();
        assert!(
            dark_pixels >= 20,
            "expected dark monospace `alt` pixels, got {dark_pixels}"
        );
    }

    #[test]
    fn extreme_svg_dimensions_rasterize_safely_within_edge_and_pixel_bounds() {
        let mut fonts = FontState::new_sandboxed();
        let bounds = RasterBounds::picture_svg_for_dpi(2.0);
        for svg in [
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="999999" height="10"><rect width="999999" height="10" fill="red"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="999999" height="999999"><rect width="999999" height="999999" fill="blue"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="1e30" height="1e30"><rect width="100" height="100" fill="green"/></svg>"#,
        ] {
            let (raster, (lw, lh)) =
                rasterize_sandboxed_svg_bytes(svg.as_bytes(), Some("#000000"), bounds, &mut fonts)
                    .expect("极端尺寸 SVG 应等比安全光栅化而不报错或超限");
            assert!(lw.is_finite() && lh.is_finite() && lw >= 1.0 && lh >= 1.0);
            assert!(lw <= pumice_core::IMAGE_DIM_MAX_PX && lh <= pumice_core::IMAGE_DIM_MAX_PX);
            let dims = raster.image.size(0);
            let w = dims.width.0 as u32;
            let h = dims.height.0 as u32;
            assert!((1..=4096).contains(&w), "width out of bounds: {w}");
            assert!((1..=4096).contains(&h), "height out of bounds: {h}");
            assert!(
                u64::from(w) * u64::from(h) <= bounds.max_pixels,
                "pixels {} exceeded {}",
                u64::from(w) * u64::from(h),
                bounds.max_pixels
            );
        }

        // 超过 4 MiB 的超大 SVG 源码立即熔断。
        let oversized = vec![b' '; pumice_storage::MAX_SVG_SOURCE_BYTES + 1];
        assert!(
            rasterize_sandboxed_svg_bytes(&oversized, None, bounds, &mut fonts).is_err()
        );
    }
}
