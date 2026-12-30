//! 后台安全图片解码、展示适配高锐度降采样、动图帧预算与沙箱 SVG 光栅化管线。
//!
//! 所有解码仅服务于编辑器内渲染纹理；复制、另存与导出仍直接读取原文件保持完全无损。

use std::{
    cell::RefCell,
    fs,
    io::Cursor,
    path::Path,
    sync::Arc,
};

use gpui::RenderImage;
use image::{
    AnimationDecoder, Delay, DynamicImage, Frame, ImageDecoder, ImageFormat as ImgFormat,
    ImageReader, Limits, RgbaImage,
    codecs::{gif::GifDecoder, webp::WebPDecoder},
    imageops::{FilterType, resize, thumbnail},
    metadata::Orientation,
};
use pumice_storage::{
    MAX_IMAGE_RAW_EDGE, MAX_LOCAL_IMAGE_FILE_BYTES, MAX_SVG_SOURCE_BYTES, image_size_of,
    is_safe_raw_image_dimensions,
};

use super::{
    picture::DecodedPicture,
    svg_raster::{self, FontState, RasterBounds},
};

/// 静态位图普通画幅长边上限（2560px，覆盖 1080p/2K 日常截图零重采样直出）。
pub(super) const STATIC_MAX_EDGE: u32 = 2560;
/// 静态位图纵向长图（高宽比 > 1.5）高度上限（4096px）。
pub(super) const STATIC_TALL_MAX_HEIGHT: u32 = 4096;
/// 静态位图解码输出总像素上限（10 MP，约 40 MiB RGBA 峰值）。
pub(super) const STATIC_MAX_PIXELS: u64 = 10_000_000;
/// 单次解码器内存分配上限（450 MiB，配合 100 MP 文件头校验防恶意压缩流 OOM）。
const DECODER_MAX_ALLOC_BYTES: u64 = 450 * 1024 * 1024;
/// 高锐度重采样的额外浮点缓冲上限，超限时改用直接写目标图的面积采样。
const RESIZE_MAX_SCRATCH_BYTES: u64 = 32 * 1024 * 1024;

/// 单张动图（GIF / 动 WebP）总解码像素内存预算（32 MiB）。
pub(super) const MAX_ANIMATED_IMAGE_BYTES: usize = 32 * 1024 * 1024;
/// 单张动图最大保留帧数。
pub(super) const MAX_ANIMATED_FRAMES: usize = 120;
/// 动图单帧降采样最大边长（px）。
const MAX_ANIMATED_EDGE: u32 = 1024;
/// 恶意超长动图最大扫描帧数上限（防 CPU 死循环）。
const MAX_ANIMATED_SCAN_FRAMES: usize = 2000;

thread_local! {
    /// 后台工作线程本地复用的沙箱 SVG 字体状态（不加载外部/本地 URL，按需加载白名单系统 CJK/等宽字体）。
    static SANDBOX_SVG_FONTS: RefCell<FontState> = RefCell::new(FontState::new_sandboxed());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DetectedFormat {
    Raster(ImgFormat),
    Svg,
}

/// 按 MIME 提示与魔数识别受支持的图片格式。
pub(super) fn sniff_format(bytes: &[u8], mime: Option<&str>) -> Option<DetectedFormat> {
    if let Some(m) = mime {
        let norm = m.trim().to_ascii_lowercase();
        match norm.as_str() {
            "image/svg+xml" | "image/svg" => return Some(DetectedFormat::Svg),
            "image/jpg" => return Some(DetectedFormat::Raster(ImgFormat::Jpeg)),
            "image/x-bmp" | "image/x-ms-bmp" => {
                return Some(DetectedFormat::Raster(ImgFormat::Bmp));
            }
            _ => {
                if let Some(format) = ImgFormat::from_mime_type(norm.as_str()) {
                    return Some(DetectedFormat::Raster(format));
                }
            }
        }
    }
    if let Ok(format) = image::guess_format(bytes) {
        return Some(DetectedFormat::Raster(format));
    }
    let head = bytes
        .strip_prefix(&[0xef, 0xbb, 0xbf])
        .unwrap_or(bytes)
        .trim_ascii_start();
    if head.starts_with(b"<svg")
        || head.starts_with(b"<SVG")
        || (head.starts_with(b"<?xml") && contains_svg_tag_head(head))
    {
        return Some(DetectedFormat::Svg);
    }
    None
}

fn contains_svg_tag_head(head: &[u8]) -> bool {
    let probe = &head[..head.len().min(4096)];
    probe
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"<svg"))
}

/// 计算静态位图的展示适配目标像素尺寸：
/// - 普通图（`nat_h * 2 <= nat_w * 3`）：长边上限 2560px，总像素 <= 10 MP，≤ 2560px 原像素零重采样；
/// - 纵向长图（`nat_h * 2 > nat_w * 3`）：宽上限 2560px、高上限 4096px，总像素 <= 10 MP。
pub(super) fn compute_downsample_target(nat_w: u32, nat_h: u32) -> (u32, u32) {
    let nat_w = nat_w.max(1);
    let nat_h = nat_h.max(1);
    let is_tall = u64::from(nat_h).saturating_mul(2) > u64::from(nat_w).saturating_mul(3);
    let max_w = STATIC_MAX_EDGE;
    let max_h = if is_tall {
        STATIC_TALL_MAX_HEIGHT
    } else {
        STATIC_MAX_EDGE
    };
    let raw_pixels = u64::from(nat_w).saturating_mul(u64::from(nat_h));
    if nat_w <= max_w && nat_h <= max_h && raw_pixels <= STATIC_MAX_PIXELS {
        return (nat_w, nat_h);
    }
    let w_f = f64::from(nat_w);
    let h_f = f64::from(nat_h);
    let scale_w = f64::from(max_w) / w_f;
    let scale_h = f64::from(max_h) / h_f;
    let scale_px = (STATIC_MAX_PIXELS as f64 / (w_f * h_f)).sqrt();
    let mut scale = scale_w.min(scale_h).min(scale_px).min(1.0);
    let mut tw = (w_f * scale).round().clamp(1.0, f64::from(max_w)) as u32;
    let mut th = (h_f * scale).round().clamp(1.0, f64::from(max_h)) as u32;
    let mut guard = 0;
    while u64::from(tw).saturating_mul(u64::from(th)) > STATIC_MAX_PIXELS && guard < 32 {
        scale *= 0.99;
        tw = (w_f * scale).floor().clamp(1.0, f64::from(max_w)) as u32;
        th = (h_f * scale).floor().clamp(1.0, f64::from(max_h)) as u32;
        guard += 1;
    }
    (tw.max(1), th.max(1))
}

fn decoder_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_RAW_EDGE);
    limits.max_image_height = Some(MAX_IMAGE_RAW_EDGE);
    limits.max_alloc = Some(DECODER_MAX_ALLOC_BYTES);
    limits
}

fn swap_rgba_to_bgra(rgba: &mut RgbaImage) {
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
}

fn resize_scratch_bytes(source_width: u32, target_height: u32) -> u64 {
    // image 的可分离滤波先竖向采样，临时图保留原宽、目标高及四通道 f32。
    u64::from(source_width) * u64::from(target_height) * 16
}

fn resize_preview(
    source: &impl image::GenericImageView<Pixel = image::Rgba<u8>>,
    width: u32,
    height: u32,
) -> RgbaImage {
    if resize_scratch_bytes(source.width(), height) <= RESIZE_MAX_SCRATCH_BYTES {
        resize(source, width, height, FilterType::CatmullRom)
    } else {
        thumbnail(source, width, height)
    }
}

/// 后台安全解码本地图片文件（含 50 MiB 文件大小检查、文件头熔断、降采样、动图预算与 SVG 沙箱光栅）。
pub(super) fn decode_local_picture(
    path: &Path,
    display_scale: f32,
) -> Result<DecodedPicture, String> {
    let meta = fs::metadata(path).map_err(|err| format!("无法读取图片元数据：{err}"))?;
    if meta.len() == 0 {
        return Err("图片文件为空".to_owned());
    }
    let is_svg_ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"));
    if is_svg_ext && meta.len() > MAX_SVG_SOURCE_BYTES as u64 {
        return Err("SVG 文件超过 4 MiB 限制".to_owned());
    }
    if meta.len() > MAX_LOCAL_IMAGE_FILE_BYTES {
        return Err("本地图片超过 50 MiB 限制".to_owned());
    }
    let bytes = fs::read(path).map_err(|err| format!("无法读取图片文件：{err}"))?;
    let mime = is_svg_ext.then_some("image/svg+xml");
    decode_picture_bytes_with_limit(
        &bytes,
        mime,
        MAX_LOCAL_IMAGE_FILE_BYTES as usize,
        display_scale,
    )
}

/// 后台安全解码内存图片字节（远程 HTTP / `data:` URI / 本地已读字节统一入口）。
pub(super) fn decode_picture_bytes_with_limit(
    bytes: &[u8],
    mime: Option<&str>,
    max_bytes: usize,
    display_scale: f32,
) -> Result<DecodedPicture, String> {
    if bytes.is_empty() {
        return Err("图片数据为空".to_owned());
    }
    if bytes.len() > max_bytes {
        return Err("图片数据超出安全字节上限".to_owned());
    }
    let format = sniff_format(bytes, mime).ok_or_else(|| "无法识别的图片格式".to_owned())?;
    match format {
        DetectedFormat::Svg => decode_svg_bytes(bytes, display_scale),
        DetectedFormat::Raster(ImgFormat::Gif) => decode_gif_bytes(bytes),
        DetectedFormat::Raster(ImgFormat::WebP) => decode_webp_bytes(bytes),
        DetectedFormat::Raster(format) => decode_static_raster_bytes(bytes, format),
    }
}

fn decode_svg_bytes(bytes: &[u8], display_scale: f32) -> Result<DecodedPicture, String> {
    if bytes.len() > MAX_SVG_SOURCE_BYTES {
        return Err("SVG 内容超过 4 MiB 限制".to_owned());
    }
    let bounds = RasterBounds::picture_svg_for_dpi(display_scale);
    SANDBOX_SVG_FONTS.with(|slot| {
        let mut fonts = slot.borrow_mut();
        let (raster, (logical_w, logical_h)) =
            svg_raster::rasterize_sandboxed_svg_bytes(bytes, None, bounds, &mut fonts)?;
        Ok(DecodedPicture {
            image: raster.image,
            logical_size: (
                logical_w.round().max(1.0) as u32,
                logical_h.round().max(1.0) as u32,
            ),
        })
    })
}

fn decode_static_raster_bytes(bytes: &[u8], format: ImgFormat) -> Result<DecodedPicture, String> {
    if let Some((hw, hh)) = image_size_of(bytes)
        && !is_safe_raw_image_dimensions(hw, hh)
    {
        return Err(format!("图片原始尺寸超限（{hw}×{hh}）"));
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(decoder_limits());
    let mut decoder = reader
        .into_decoder()
        .map_err(|err| format!("图片解码器初始化失败：{err}"))?;
    let (raw_w, raw_h) = decoder.dimensions();
    if !is_safe_raw_image_dimensions(raw_w, raw_h) {
        return Err(format!("图片原始尺寸超限（{raw_w}×{raw_h}）"));
    }
    if decoder.total_bytes() > DECODER_MAX_ALLOC_BYTES {
        return Err("图片解码缓冲区超过限制".to_owned());
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut dynamic = DynamicImage::from_decoder(decoder)
        .map_err(|err| format!("图片解码失败：{err}"))?;
    if orientation != Orientation::NoTransforms {
        dynamic.apply_orientation(orientation);
    }
    let logical_w = dynamic.width().max(1);
    let logical_h = dynamic.height().max(1);
    let (target_w, target_h) = compute_downsample_target(logical_w, logical_h);
    let mut rgba = if (target_w, target_h) == (logical_w, logical_h) {
        dynamic.into_rgba8()
    } else {
        // 在转换前降采样，避免同时保留两份原始尺寸的像素缓冲。
        resize_preview(&dynamic, target_w, target_h)
    };
    swap_rgba_to_bgra(&mut rgba);
    Ok(DecodedPicture {
        image: Arc::new(RenderImage::new([Frame::new(rgba)])),
        logical_size: (logical_w, logical_h),
    })
}

fn animated_frame_target(nat_w: u32, nat_h: u32) -> (u32, u32) {
    let max_dim = nat_w.max(nat_h);
    if max_dim <= MAX_ANIMATED_EDGE {
        return (nat_w.max(1), nat_h.max(1));
    }
    let scale = f64::from(MAX_ANIMATED_EDGE) / f64::from(max_dim);
    let tw = (f64::from(nat_w) * scale).round().clamp(1.0, f64::from(MAX_ANIMATED_EDGE)) as u32;
    let th = (f64::from(nat_h) * scale).round().clamp(1.0, f64::from(MAX_ANIMATED_EDGE)) as u32;
    (tw, th)
}

fn frame_delay_ms(delay: Delay) -> u64 {
    let (numer, denom) = delay.numer_denom_ms();
    if denom == 0 {
        return 0;
    }
    (u64::from(numer) + u64::from(denom) / 2) / u64::from(denom)
}

/// 按总内存预算（`<= 32 MiB`）与帧数上限（`<= 120`）流式收集动图帧：
/// - 极端单帧超限时降级为静态首帧；
/// - 单帧边长超 1024px 时使用 CatmullRom 缩小；
/// - 超出帧预算时均匀抽帧并累加跳过帧延迟，保持总播放时长不变。
fn collect_animated_frames<'a>(
    frames: image::Frames<'a>,
    nat_w: u32,
    nat_h: u32,
) -> Result<DecodedPicture, String> {
    let raw_frame_bytes = u64::from(nat_w)
        .saturating_mul(u64::from(nat_h))
        .saturating_mul(4);
    let (fw, fh) = animated_frame_target(nat_w, nat_h);
    let target_frame_bytes = (fw as usize).saturating_mul(fh as usize).saturating_mul(4);
    let max_frames = if raw_frame_bytes > MAX_ANIMATED_IMAGE_BYTES as u64
        || target_frame_bytes == 0
        || target_frame_bytes > MAX_ANIMATED_IMAGE_BYTES
    {
        1
    } else {
        (MAX_ANIMATED_IMAGE_BYTES / target_frame_bytes)
            .min(MAX_ANIMATED_FRAMES)
            .max(1)
    };

    // 极端单帧超预算：仅解码首帧降级为静态图（走静态降采样规则）。
    if max_frames == 1 {
        let mut iter = frames;
        let first = iter
            .next()
            .ok_or_else(|| "动图不包含任何有效帧".to_owned())?
            .map_err(|err| format!("动图首帧解码失败：{err}"))?;
        let mut rgba = first.into_buffer();
        let (tw, th) = compute_downsample_target(nat_w, nat_h);
        if (tw, th) != (rgba.width(), rgba.height()) {
            rgba = resize_preview(&rgba, tw, th);
        }
        swap_rgba_to_bgra(&mut rgba);
        return Ok(DecodedPicture {
            image: Arc::new(RenderImage::new([Frame::new(rgba)])),
            logical_size: (nat_w, nat_h),
        });
    }

    let mut kept: Vec<(RgbaImage, u64)> = Vec::new();
    let mut stride: usize = 1;
    let mut seen: usize = 0;

    for next in frames {
        if seen >= MAX_ANIMATED_SCAN_FRAMES {
            break;
        }
        let frame = match next {
            Ok(f) => f,
            Err(err) => {
                if kept.is_empty() {
                    return Err(format!("动图帧解码失败：{err}"));
                }
                break;
            }
        };
        let delay_ms = frame_delay_ms(frame.delay());
        let should_keep = seen.is_multiple_of(stride);
        seen += 1;

        if !should_keep {
            if let Some((_, last_delay)) = kept.last_mut() {
                *last_delay = last_delay.saturating_add(delay_ms);
            }
            continue;
        }

        let mut rgba = frame.into_buffer();
        if (rgba.width(), rgba.height()) != (fw, fh) {
            rgba = resize_preview(&rgba, fw, fh);
        }
        swap_rgba_to_bgra(&mut rgba);
        kept.push((rgba, delay_ms));

        if kept.len() > max_frames {
            // 偶数位保留，奇数位延迟累加到前一个保留帧，步长翻倍实现均匀抽帧。
            let mut compacted: Vec<(RgbaImage, u64)> = Vec::with_capacity(kept.len().div_ceil(2));
            let mut iter = kept.into_iter();
            while let Some((img, mut d)) = iter.next() {
                if let Some((_, odd_d)) = iter.next() {
                    d = d.saturating_add(odd_d);
                }
                compacted.push((img, d));
            }
            kept = compacted;
            stride = stride.saturating_mul(2);
        }
    }

    if kept.is_empty() {
        return Err("动图不包含任何有效帧".to_owned());
    }

    let out_frames: Vec<Frame> = kept
        .into_iter()
        .map(|(buf, delay_ms)| {
            let ms = delay_ms.min(u64::from(u32::MAX)) as u32;
            Frame::from_parts(buf, 0, 0, Delay::from_numer_denom_ms(ms, 1))
        })
        .collect();

    Ok(DecodedPicture {
        image: Arc::new(RenderImage::new(out_frames)),
        logical_size: (nat_w, nat_h),
    })
}

fn decode_gif_bytes(bytes: &[u8]) -> Result<DecodedPicture, String> {
    if let Some((hw, hh)) = image_size_of(bytes)
        && !is_safe_raw_image_dimensions(hw, hh)
    {
        return Err(format!("GIF 原始尺寸超限（{hw}×{hh}）"));
    }
    let mut decoder =
        GifDecoder::new(Cursor::new(bytes)).map_err(|err| format!("GIF 解码失败：{err}"))?;
    decoder
        .set_limits(decoder_limits())
        .map_err(|err| format!("GIF 尺寸超限：{err}"))?;
    let (raw_w, raw_h) = decoder.dimensions();
    if !is_safe_raw_image_dimensions(raw_w, raw_h) {
        return Err(format!("GIF 原始尺寸超限（{raw_w}×{raw_h}）"));
    }
    collect_animated_frames(decoder.into_frames(), raw_w, raw_h)
}

fn decode_webp_bytes(bytes: &[u8]) -> Result<DecodedPicture, String> {
    if let Some((hw, hh)) = image_size_of(bytes)
        && !is_safe_raw_image_dimensions(hw, hh)
    {
        return Err(format!("WebP 原始尺寸超限（{hw}×{hh}）"));
    }
    let mut decoder =
        WebPDecoder::new(Cursor::new(bytes)).map_err(|err| format!("WebP 解码失败：{err}"))?;
    decoder
        .set_limits(decoder_limits())
        .map_err(|err| format!("WebP 尺寸超限：{err}"))?;
    let (raw_w, raw_h) = decoder.dimensions();
    if !is_safe_raw_image_dimensions(raw_w, raw_h) {
        return Err(format!("WebP 原始尺寸超限（{raw_w}×{raw_h}）"));
    }
    if decoder.has_animation() {
        return collect_animated_frames(decoder.into_frames(), raw_w, raw_h);
    }
    decode_static_raster_bytes(bytes, ImgFormat::WebP)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{
        ColorType, Delay, Frame, ImageEncoder, Rgba, RgbaImage,
        codecs::{gif::GifEncoder, png::PngEncoder},
    };
    use pumice_storage::{MAX_DATA_URI_RAW_BYTES, MAX_REMOTE_IMAGE_BYTES};

    use super::*;

    fn encode_solid_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        let img = RgbaImage::from_pixel(width, height, Rgba(rgba));
        let mut out = Vec::new();
        PngEncoder::new(&mut out)
            .write_image(&img, width, height, ColorType::Rgba8.into())
            .expect("encode png");
        out
    }

    fn fake_png_bomb_header(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes.extend_from_slice(&[0u8; 4]);
        bytes
    }

    #[test]
    fn downsample_target_keeps_normal_screenshots_1x_and_scales_large_and_tall() {
        // 日常 1080p / 2K 截图零重采样直出。
        assert_eq!(compute_downsample_target(1920, 1080), (1920, 1080));
        assert_eq!(compute_downsample_target(2560, 1440), (2560, 1440));
        // 6000×4000 高清照片降采样至 <= 2560px 且 <= 10 MP。
        let (w, h) = compute_downsample_target(6000, 4000);
        assert_eq!((w, h), (2560, 1707));
        assert!(u64::from(w) * u64::from(h) <= STATIC_MAX_PIXELS);
        // 1000×6000 纵向长图高度放宽至 4096px 且总像素 <= 10 MP。
        let (tw, th) = compute_downsample_target(1000, 6000);
        assert_eq!((tw, th), (683, 4096));
        assert!(u64::from(tw) * u64::from(th) <= STATIC_MAX_PIXELS);
        assert!(resize_scratch_bytes(8000, 2560) > RESIZE_MAX_SCRATCH_BYTES);
    }

    #[test]
    fn decodes_tiff_and_ico_with_the_raster_size_guard() {
        let original =
            DynamicImage::ImageRgba8(RgbaImage::from_pixel(16, 16, Rgba([1, 2, 3, 255])));
        for format in [ImgFormat::Tiff, ImgFormat::Ico] {
            let mut encoded = Cursor::new(Vec::new());
            original.write_to(&mut encoded, format).unwrap();
            let decoded = decode_picture_bytes_with_limit(
                encoded.get_ref(),
                None,
                MAX_LOCAL_IMAGE_FILE_BYTES as usize,
                2.0,
            )
            .unwrap();
            assert_eq!(decoded.logical_size, (16, 16));
            assert_eq!(&decoded.image.as_bytes(0).unwrap()[..4], &[3, 2, 1, 255]);
        }
    }

    #[test]
    fn decodes_png_preserving_logical_size_and_zero_resampling_for_normal() {
        // 1. 1920×1080 普通截图 100% 原像素零重采样，并正确转换 RGBA -> BGRA。
        let png_1080 = encode_solid_png(1920, 1080, [0x11, 0x22, 0x33, 0xff]);
        let decoded = decode_picture_bytes_with_limit(
            &png_1080,
            Some("image/png"),
            MAX_REMOTE_IMAGE_BYTES,
            2.0,
        )
        .expect("1080p PNG 解码应成功");
        assert_eq!(decoded.logical_size, (1920, 1080));
        let sz = decoded.image.size(0);
        assert_eq!((sz.width.0, sz.height.0), (1920, 1080));
        let bytes = decoded.image.as_bytes(0).unwrap();
        assert_eq!(&bytes[0..4], &[0x33, 0x22, 0x11, 0xff]);

        // 2. 6000×4000 大照片降采样至 2560×1707，但 logical_size 保持真实原尺寸 (6000, 4000)。
        let png_6k = encode_solid_png(6000, 4000, [0xaa, 0xbb, 0xcc, 0xff]);
        let decoded_6k = decode_picture_bytes_with_limit(
            &png_6k,
            Some("image/png"),
            MAX_REMOTE_IMAGE_BYTES,
            2.0,
        )
        .expect("6000×4000 PNG 应安全降采样解码");
        assert_eq!(decoded_6k.logical_size, (6000, 4000));
        let sz_6k = decoded_6k.image.size(0);
        assert_eq!((sz_6k.width.0, sz_6k.height.0), (2560, 1707));

        // 3. 1000×6000 纵向长图降采样至 683×4096，logical_size 保持 (1000, 6000)。
        let png_tall = encode_solid_png(1000, 6000, [0x10, 0x80, 0xf0, 0xff]);
        let decoded_tall = decode_picture_bytes_with_limit(
            &png_tall,
            Some("image/png"),
            MAX_REMOTE_IMAGE_BYTES,
            2.0,
        )
        .expect("1000×6000 长图应安全降采样解码");
        assert_eq!(decoded_tall.logical_size, (1000, 6000));
        let sz_tall = decoded_tall.image.size(0);
        assert_eq!((sz_tall.width.0, sz_tall.height.0), (683, 4096));
    }

    #[test]
    fn rejects_50000x50000_decompression_bomb_instantly() {
        let bomb = fake_png_bomb_header(50_000, 50_000);
        let err = decode_picture_bytes_with_limit(
            &bomb,
            Some("image/png"),
            MAX_REMOTE_IMAGE_BYTES,
            2.0,
        )
        .err()
        .expect("50000×50000 解压炸弹必须熔断拒绝");
        assert!(err.contains("尺寸超限"), "{err}");
    }

    #[test]
    fn animated_gif_enforces_frame_and_memory_budget_while_preserving_total_duration() {
        let mut gif_bytes = Vec::new();
        {
            let mut encoder = GifEncoder::new(Cursor::new(&mut gif_bytes));
            for i in 0..200u8 {
                let img = RgbaImage::from_pixel(64, 64, Rgba([i, 100, 200, 255]));
                let frame = Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(50, 1));
                encoder.encode_frame(frame).expect("encode gif frame");
            }
        }
        let decoded = decode_picture_bytes_with_limit(
            &gif_bytes,
            Some("image/gif"),
            MAX_DATA_URI_RAW_BYTES,
            2.0,
        )
        .expect("200 帧 GIF 应受预算约束成功解码");
        assert_eq!(decoded.logical_size, (64, 64));
        let frame_count = decoded.image.frame_count();
        assert!(frame_count > 1 && frame_count <= MAX_ANIMATED_FRAMES, "got {frame_count}");
        let sz = decoded.image.size(0);
        let total_bytes = (sz.width.0 as usize) * (sz.height.0 as usize) * 4 * frame_count;
        assert!(total_bytes <= MAX_ANIMATED_IMAGE_BYTES);
        let total_ms: u64 = (0..frame_count)
            .map(|idx| frame_delay_ms(decoded.image.delay(idx)))
            .sum();
        assert_eq!(total_ms, 200 * 50, "抽帧后总播放时长必须保持不变");
    }

    #[test]
    fn svg_picture_decodes_via_sandbox_within_safe_pixel_budget() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="999999" height="999999"><rect width="999999" height="999999" fill="#336699"/></svg>"##;
        let decoded = decode_picture_bytes_with_limit(
            svg,
            Some("image/svg+xml"),
            MAX_DATA_URI_RAW_BYTES,
            2.0,
        )
        .expect("超大 SVG 图片应沙箱等比安全光栅化");
        let sz = decoded.image.size(0);
        assert!((1..=4096).contains(&sz.width.0));
        assert!((1..=4096).contains(&sz.height.0));
        assert!((sz.width.0 as u64) * (sz.height.0 as u64) <= 8_388_608);
    }
}
