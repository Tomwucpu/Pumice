//! 共享 SVG 光栅化与系统 CJK 字体按需 memmap 工具。

use std::{path::PathBuf, sync::Arc};

use gpui::RenderImage;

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

/// 字体映射状态：仅在首次遇到 `<text>` 节点时按需 memmap 单一系统 CJK 字体，避免常驻内存拷贝。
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

    pub fn ensure_cjk_font(&mut self) -> Option<&str> {
        if !self.cjk_loaded {
            self.cjk_loaded = true;
            let db = self.options.fontdb_mut();
            let mut loaded_any = false;
            for candidate in system_cjk_font_candidates() {
                if candidate.is_file() && db.load_font_file(&candidate).is_ok() {
                    loaded_any = true;
                    break;
                }
            }
            if !loaded_any {
                db.load_system_fonts();
            }
            let family = db
                .faces()
                .next()
                .and_then(|face| face.families.first())
                .map(|(name, _)| name.clone());
            if let Some(family) = family {
                db.set_sans_serif_family(family.clone());
                self.options.font_family = family.clone();
                self.cjk_family = Some(family);
            }
        }
        self.cjk_family.as_deref()
    }
}

fn system_cjk_font_candidates() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let root = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join("Fonts");
        [
            "msyh.ttc",
            "simhei.ttf",
            "simsun.ttc",
            "Deng.ttf",
            "segoeui.ttf",
        ]
        .into_iter()
        .map(|name| root.join(name))
        .collect()
    }
    #[cfg(not(windows))]
    {
        [
            "/System/Library/Fonts/PingFang.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect()
    }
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
        scale: w as f32 / logical_w,
    })
}

fn render_tree_to_pixmap(
    tree: &resvg::usvg::Tree,
    logical_w: f32,
    logical_h: f32,
    bounds: RasterBounds,
) -> Result<resvg::tiny_skia::Pixmap, String> {
    if !logical_w.is_finite() || !logical_h.is_finite() || logical_w <= 0.0 || logical_h <= 0.0 {
        return Err("SVG 尺寸无效".to_owned());
    }
    let max_dim = logical_w.max(logical_h);
    let mut scale = bounds.target_scale.min(bounds.max_edge_px / max_dim);
    let pixel_budget_scale = (bounds.max_pixels as f32 / (logical_w * logical_h)).sqrt();
    scale = scale.min(pixel_budget_scale).max(0.1);
    let w = (logical_w * scale).ceil().max(1.0) as u32;
    let h = (logical_h * scale).ceil().max(1.0) as u32;
    if u64::from(w) * u64::from(h) > bounds.max_pixels {
        return Err("图像尺寸超出限制".to_owned());
    }
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h).ok_or("无法分配图像缓冲区")?;
    let transform = resvg::tiny_skia::Transform::from_scale(
        w as f32 / tree.size().width(),
        h as f32 / tree.size().height(),
    );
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
}
