//! Windows 原生剪贴板写入（`CF_HTML` 富文本 + 纯文本、`PNG` + `CF_DIB` 双格式位图）及 SVG 导出光栅化。

use std::{io::Cursor, path::PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use image::{ColorType, ImageEncoder, codecs::png::PngEncoder};

/// 按 Windows `CF_HTML` v0.9 规范组装带精确 UTF-8 字节偏移的富文本报文（不含尾随 NUL）。
pub fn build_cf_html_payload(html_fragment: &str) -> Vec<u8> {
    const HEADER_TEMPLATE: &str = "Version:0.9\r\n\
StartHTML:0000000000\r\n\
EndHTML:0000000000\r\n\
StartFragment:0000000000\r\n\
EndFragment:0000000000\r\n";
    const PREFIX: &str = "<html>\r\n<body>\r\n<!--StartFragment-->";
    const SUFFIX: &str = "<!--EndFragment-->\r\n</body>\r\n</html>";

    let start_html = HEADER_TEMPLATE.len();
    let start_fragment = start_html + PREFIX.len();
    let end_fragment = start_fragment + html_fragment.len();
    let end_html = end_fragment + SUFFIX.len();

    let header = format!(
        "Version:0.9\r\n\
StartHTML:{start_html:010}\r\n\
EndHTML:{end_html:010}\r\n\
StartFragment:{start_fragment:010}\r\n\
EndFragment:{end_fragment:010}\r\n"
    );
    debug_assert_eq!(header.len(), HEADER_TEMPLATE.len());

    let mut payload = Vec::with_capacity(end_html);
    payload.extend_from_slice(header.as_bytes());
    payload.extend_from_slice(PREFIX.as_bytes());
    payload.extend_from_slice(html_fragment.as_bytes());
    payload.extend_from_slice(SUFFIX.as_bytes());
    payload
}

/// 将直通 RGBA 像素编码为 32bpp 自底向上 `CF_DIB`（`BITMAPINFOHEADER` + 贴白底 BGRA 像素）。
///
/// 对半透明像素预先合成白底，确保不支持 Alpha 通道的传统应用（如画图、旧版 Word）不会显示黑底；
/// 支持透明通道的应用会优先读取同事务写入的 `PNG` 格式。
pub fn build_dib_payload(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    if width == 0 || height == 0 {
        bail!("位图尺寸无效");
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow!("位图尺寸溢出"))?;
    if rgba.len() != expected {
        bail!("RGBA 像素字节数不匹配：期望 {expected}，实际 {}", rgba.len());
    }

    let image_bytes = u32::try_from(expected).context("位图字节数超出 DIB 限制")?;
    let mut dib = Vec::with_capacity(40 + expected);

    // BITMAPINFOHEADER (40 bytes, little-endian)
    dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
    dib.extend_from_slice(&(width as i32).to_le_bytes()); // biWidth
    dib.extend_from_slice(&(height as i32).to_le_bytes()); // biHeight (>0 自底向上)
    dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    dib.extend_from_slice(&image_bytes.to_le_bytes()); // biSizeImage
    dib.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    dib.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    let row_bytes = (width as usize) * 4;
    for y in (0..height as usize).rev() {
        let row = &rgba[y * row_bytes..(y + 1) * row_bytes];
        for px in row.chunks_exact(4) {
            let a = u32::from(px[3]);
            let (r, g, b) = if a == 255 {
                (px[0], px[1], px[2])
            } else if a == 0 {
                (255, 255, 255)
            } else {
                let inv = 255 - a;
                let blend = |c: u8| ((u32::from(c) * a + 255 * inv + 127) / 255) as u8;
                (blend(px[0]), blend(px[1]), blend(px[2]))
            };
            dib.push(b);
            dib.push(g);
            dib.push(r);
            dib.push(255);
        }
    }
    Ok(dib)
}

/// 将直通 RGBA 像素编码为标准 PNG 字节流。
pub fn encode_rgba_to_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let encoder = PngEncoder::new(Cursor::new(&mut out));
    encoder
        .write_image(rgba, width, height, ColorType::Rgba8.into())
        .context("编码 PNG 失败")?;
    Ok(out)
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let trimmed = slice
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map(|i| &slice[i..])
        .unwrap_or(&[]);
    let head = &trimmed[..trimmed.len().min(256)];
    let Ok(s) = std::str::from_utf8(head) else {
        return false;
    };
    let lower = s.to_ascii_lowercase();
    lower.starts_with("<svg") || (lower.starts_with("<?xml") && lower.contains("<svg"))
}

fn load_svg_export_options() -> resvg::usvg::Options<'static> {
    let mut options = resvg::usvg::Options::default();
    let db = options.fontdb_mut();
    let mut loaded_any = false;
    #[cfg(windows)]
    {
        let root = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join("Fonts");
        for name in ["msyh.ttc", "simhei.ttf", "simsun.ttc", "Deng.ttf", "segoeui.ttf"] {
            let candidate = root.join(name);
            if candidate.is_file() && db.load_font_file(&candidate).is_ok() {
                loaded_any = true;
                break;
            }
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
        options.font_family = family;
    }
    options
}

/// 将 SVG 字符串光栅化为直通 RGBA 像素与 PNG 字节（供公式/图表「复制为图片」和「另存为 PNG」复用）。
pub fn rasterize_svg_to_rgba_and_png(
    svg: &str,
    scale: f32,
) -> Result<(u32, u32, Vec<u8>, Vec<u8>)> {
    let options = load_svg_export_options();
    let tree = resvg::usvg::Tree::from_str(svg, &options)
        .map_err(|e| anyhow!("SVG 解析失败：{e}"))?;
    let size = tree.size();
    let lw = size.width();
    let lh = size.height();
    if !lw.is_finite() || !lh.is_finite() || lw <= 0.0 || lh <= 0.0 {
        bail!("SVG 尺寸无效");
    }

    let max_edge = 4096.0_f32;
    let max_pixels = 12_000_000_u64;
    let mut eff_scale = scale.clamp(1.0, 4.0).min(max_edge / lw.max(lh));
    let budget_scale = (max_pixels as f32 / (lw * lh)).sqrt();
    eff_scale = eff_scale.min(budget_scale).max(0.1);

    let w = (lw * eff_scale).ceil().max(1.0) as u32;
    let h = (lh * eff_scale).ceil().max(1.0) as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h)
        .ok_or_else(|| anyhow!("无法分配图像缓冲区"))?;
    let transform = resvg::tiny_skia::Transform::from_scale(w as f32 / lw, h as f32 / lh);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    // tiny_skia 输出预乘 RGBA，反预乘还原为直通 RGBA。
    let mut rgba = pixmap.take();
    for pixel in rgba.chunks_exact_mut(4) {
        let a = u32::from(pixel[3]);
        if a > 0 && a < 255 {
            for ch in &mut pixel[..3] {
                *ch = ((u32::from(*ch) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    let png = encode_rgba_to_png(w, h, &rgba)?;
    Ok((w, h, rgba, png))
}

/// 同事务向系统剪贴板写入 `HTML Format`（CF_HTML）与 `CF_UNICODETEXT`（纯文本）。
pub fn write_html_and_plain(html_fragment: &str, plain_text: &str) -> Result<()> {
    #[cfg(windows)]
    {
        let mut cf_html = build_cf_html_payload(html_fragment);
        cf_html.push(0);
        let wide: Vec<u16> = plain_text.encode_utf16().chain(std::iter::once(0)).collect();
        let wide_bytes =
            unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
        let html_fmt = register_clipboard_format("HTML Format")?;
        const CF_UNICODETEXT: u32 = 13;
        write_clipboard_formats(&[(html_fmt, &cf_html), (CF_UNICODETEXT, wide_bytes)])
    }
    #[cfg(not(windows))]
    {
        let _ = (html_fragment, plain_text);
        bail!("当前平台暂不支持原生 CF_HTML 剪贴板写入")
    }
}

/// 同事务向系统剪贴板写入 `PNG`（保留透明通道）与 `CF_DIB`（通用位图兼容格式）。
pub fn write_image_rgba_and_png(
    width: u32,
    height: u32,
    rgba: &[u8],
    png_bytes: &[u8],
) -> Result<()> {
    #[cfg(windows)]
    {
        let dib = build_dib_payload(width, height, rgba)?;
        let png_fmt = register_clipboard_format("PNG")?;
        const CF_DIB: u32 = 8;
        write_clipboard_formats(&[(png_fmt, png_bytes), (CF_DIB, &dib)])
    }
    #[cfg(not(windows))]
    {
        let _ = (width, height, rgba, png_bytes);
        bail!("当前平台暂不支持原生位图剪贴板写入")
    }
}

/// 解码 PNG / JPEG / WebP / GIF / BMP 或 SVG 原始字节，并写入系统剪贴板（`PNG` + `CF_DIB`）。
pub fn write_image_from_bytes(raw_bytes: &[u8]) -> Result<()> {
    if raw_bytes.is_empty() {
        bail!("图片内容为空");
    }
    if looks_like_svg(raw_bytes) {
        let svg = std::str::from_utf8(
            raw_bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw_bytes),
        )
        .context("SVG 编码无效")?;
        let (w, h, rgba, png) = rasterize_svg_to_rgba_and_png(svg, 2.0)?;
        return write_image_rgba_and_png(w, h, &rgba, &png);
    }
    let decoded = image::load_from_memory(raw_bytes).context("无法解码图片格式")?;
    let rgba_img = decoded.to_rgba8();
    let (w, h) = rgba_img.dimensions();
    let rgba = rgba_img.as_raw();
    let is_png = raw_bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    if is_png {
        write_image_rgba_and_png(w, h, rgba, raw_bytes)
    } else {
        let png = encode_rgba_to_png(w, h, rgba)?;
        write_image_rgba_and_png(w, h, rgba, &png)
    }
}

#[cfg(windows)]
fn register_clipboard_format(name: &str) -> Result<u32> {
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
    use windows::core::PCWSTR;

    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let fmt = unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) };
    if fmt == 0 {
        bail!("注册剪贴板格式 {name} 失败");
    }
    Ok(fmt)
}

#[cfg(windows)]
fn write_clipboard_formats(entries: &[(u32, &[u8])]) -> Result<()> {
    use std::{ptr, thread, time::Duration};
    use windows::Win32::{
        Foundation::{GlobalFree, HANDLE},
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        },
    };

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    let mut opened = false;
    for _ in 0..8 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            opened = true;
            break;
        }
        thread::sleep(Duration::from_millis(12));
    }
    if !opened {
        bail!("无法打开系统剪贴板，可能正被其他程序占用");
    }
    let _guard = ClipboardGuard;

    unsafe { EmptyClipboard() }.context("清空系统剪贴板失败")?;

    for &(format, bytes) in entries {
        if bytes.is_empty() {
            continue;
        }
        let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }
            .context("分配剪贴板全局内存失败")?;
        let ptr = unsafe { GlobalLock(hmem) };
        if ptr.is_null() {
            unsafe {
                let _ = GlobalFree(Some(hmem));
            }
            bail!("锁定剪贴板全局内存失败");
        }
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
            let _ = GlobalUnlock(hmem);
        }
        if unsafe { SetClipboardData(format, Some(HANDLE(hmem.0))) }.is_err() {
            unsafe {
                let _ = GlobalFree(Some(hmem));
            }
            bail!("写入剪贴板格式 {format} 失败");
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cf_html_offsets_match_exact_utf8_byte_positions() {
        let fragment = "<p>你好 <strong>世界</strong></p>";
        let bytes = build_cf_html_payload(fragment);
        let text = std::str::from_utf8(&bytes).unwrap();

        let parse_header = |key: &str| -> usize {
            text.lines()
                .find_map(|line| line.strip_prefix(key))
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        };
        let start_html = parse_header("StartHTML:");
        let end_html = parse_header("EndHTML:");
        let start_frag = parse_header("StartFragment:");
        let end_frag = parse_header("EndFragment:");

        assert_eq!(&text[start_html..end_html], format!("<html>\r\n<body>\r\n<!--StartFragment-->{fragment}<!--EndFragment-->\r\n</body>\r\n</html>"));
        assert_eq!(&text[start_frag..end_frag], fragment);
        assert_eq!(end_html, bytes.len());
    }

    #[test]
    fn dib_payload_has_valid_header_bottom_up_order_and_white_alpha_blend() {
        // 2x2 RGBA: 顶行 [红, 全透明]，底行 [蓝, 50% 黑]
        let rgba = [
            255, 0, 0, 255, // (0,0) 红
            0, 0, 0, 0, // (1,0) 全透明 -> 白底
            0, 0, 255, 255, // (0,1) 蓝
            0, 0, 0, 128, // (1,1) 半透黑 -> 浅灰
        ];
        let dib = build_dib_payload(2, 2, &rgba).unwrap();
        assert_eq!(dib.len(), 40 + 16);
        assert_eq!(u32::from_le_bytes(dib[0..4].try_into().unwrap()), 40);
        assert_eq!(i32::from_le_bytes(dib[4..8].try_into().unwrap()), 2);
        assert_eq!(i32::from_le_bytes(dib[8..12].try_into().unwrap()), 2);
        // 底行先行：(0,1) 蓝 -> BGRA [255, 0, 0, 255]
        assert_eq!(&dib[40..44], &[255, 0, 0, 255]);
        // (1,1) 半透黑贴白底 -> ~127 灰
        assert!((dib[44] as i32 - 127).abs() <= 1);
        // 顶行后行：(0,0) 红 -> BGRA [0, 0, 255, 255]
        assert_eq!(&dib[48..52], &[0, 0, 255, 255]);
        // (1,0) 全透明贴白底 -> BGRA [255, 255, 255, 255]
        assert_eq!(&dib[52..56], &[255, 255, 255, 255]);
    }

    #[test]
    fn rasterize_svg_produces_valid_png_and_dimensions() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20" viewBox="0 0 40 20"><rect width="40" height="20" fill="#123456"/></svg>"##;
        let (w, h, rgba, png) = rasterize_svg_to_rgba_and_png(svg, 2.0).unwrap();
        assert_eq!((w, h), (80, 40));
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));
    }
}
