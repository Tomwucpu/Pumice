//! Windows 原生剪贴板读写（`CF_HDROP` 文件、`CF_HTML` 富文本、`PNG`/`GIF`/`JFIF`/`WebP`/`SVG` 与 `CF_DIB`/`CF_DIBV5` 位图）及 SVG 导出光栅化。

use std::{io::Cursor, path::PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use image::{ColorType, ImageEncoder, codecs::png::PngEncoder};

/// 解析后的 Windows `CF_HTML` 剪贴板/拖放数据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CfHtmlData {
    /// 片段 HTML（优先 `StartFragment..EndFragment`，缺失时回退标记或整段 HTML）。
    pub fragment: String,
    /// 完整 HTML 文档（`StartHTML..EndHTML` 或整段 HTML）。
    pub full_html: String,
    /// 可选来源页面 URL（`SourceURL:` 头部，供相对地址补全与 403 Referer 重试）。
    pub source_url: Option<String>,
}

/// Win32 原生多格式剪贴板读取结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardPayload {
    /// `CF_HDROP` 本地文件列表（资源管理器/微信/QQ 等复制文件）。
    Files(Vec<PathBuf>),
    /// 内存图片（优先无损 `PNG`/`GIF`/`JFIF`/`image/webp`/`image/svg+xml`，回退 `CF_DIBV5`/`CF_DIB`）。
    Image {
        bytes: Vec<u8>,
        extension: &'static str,
        html: Option<CfHtmlData>,
    },
    /// `CF_HTML` 富文本片段（伴随可选纯文本）。
    Html {
        html: CfHtmlData,
        plain: Option<String>,
    },
    /// `CF_UNICODETEXT` 纯文本。
    Text(String),
}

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

/// 解析 Windows `CF_HTML` 原始字节，精确按 UTF-8 字节偏移提取 `StartFragment..EndFragment`、
/// `StartHTML..EndHTML` 与 `SourceURL`，并在偏移缺失或越界时回退到注释标记与全文扫描。
pub fn parse_cf_html(raw: &[u8]) -> Option<CfHtmlData> {
    let end_non_nul = raw
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(raw.len());
    let data = &raw[..end_non_nul];
    if data.is_empty() {
        return None;
    }

    let header_end = data
        .iter()
        .position(|&b| b == b'<')
        .unwrap_or(data.len());
    let header_text = String::from_utf8_lossy(&data[..header_end]);

    let mut start_html: Option<usize> = None;
    let mut end_html: Option<usize> = None;
    let mut start_fragment: Option<usize> = None;
    let mut end_fragment: Option<usize> = None;
    let mut source_url: Option<String> = None;

    for line in header_text.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        if key.eq_ignore_ascii_case("StartHTML") {
            start_html = val.parse::<isize>().ok().and_then(|v| usize::try_from(v).ok());
        } else if key.eq_ignore_ascii_case("EndHTML") {
            end_html = val.parse::<isize>().ok().and_then(|v| usize::try_from(v).ok());
        } else if key.eq_ignore_ascii_case("StartFragment") {
            start_fragment = val.parse::<isize>().ok().and_then(|v| usize::try_from(v).ok());
        } else if key.eq_ignore_ascii_case("EndFragment") {
            end_fragment = val.parse::<isize>().ok().and_then(|v| usize::try_from(v).ok());
        } else if key.eq_ignore_ascii_case("SourceURL") && !val.is_empty() {
            source_url = Some(val.to_owned());
        }
    }

    let slice_utf8 = |start: Option<usize>, end: Option<usize>| -> Option<String> {
        let s = start?;
        let e = end?;
        if s <= e && e <= data.len() {
            Some(String::from_utf8_lossy(&data[s..e]).into_owned())
        } else if s < data.len() && e > data.len() {
            Some(String::from_utf8_lossy(&data[s..]).into_owned())
        } else {
            None
        }
    };

    let full_html = slice_utf8(start_html, end_html).unwrap_or_else(|| {
        if header_end < data.len() {
            String::from_utf8_lossy(&data[header_end..]).into_owned()
        } else {
            String::from_utf8_lossy(data).into_owned()
        }
    });

    let fragment = slice_utf8(start_fragment, end_fragment)
        .filter(|s| !s.is_empty())
        .or_else(|| extract_fragment_markers(&full_html))
        .unwrap_or_else(|| full_html.clone());

    let fragment = fragment.trim_matches('\0').to_owned();
    let full_html = full_html.trim_matches('\0').to_owned();
    if fragment.trim().is_empty() && full_html.trim().is_empty() {
        return None;
    }

    Some(CfHtmlData {
        fragment,
        full_html,
        source_url,
    })
}

fn extract_fragment_markers(html: &str) -> Option<String> {
    const START_MARK: &str = "<!--StartFragment-->";
    const END_MARK: &str = "<!--EndFragment-->";
    let start = html.find(START_MARK)? + START_MARK.len();
    let end = html[start..].find(END_MARK).map(|rel| start + rel)?;
    Some(html[start..end].to_owned())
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

fn extract_masked_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    if max_val == 0 {
        return 0;
    }
    let raw = (pixel & mask) >> shift;
    if max_val == 255 {
        raw as u8
    } else {
        ((u64::from(raw) * 255 + u64::from(max_val) / 2) / u64::from(max_val)).min(255) as u8
    }
}

/// 解码 Windows `CF_DIB` / `CF_DIBV5` 原始位图数据并编码为标准 PNG。
///
/// 支持 `BITMAPINFOHEADER` (40B) 与 `BITMAPV4/V5HEADER` (108B/124B)、`24bpp` / `32bpp`、
/// `BI_RGB` / `BI_BITFIELDS`、自底向上与自顶向下扫描行；其它低色深 DIB 自动回退 BMP 解码器。
pub fn decode_dib_to_png(dib: &[u8]) -> Result<Vec<u8>> {
    if dib.len() < 40 {
        bail!("DIB 头部字节不足");
    }
    let bi_size = u32::from_le_bytes(dib[0..4].try_into().unwrap()) as usize;
    if bi_size < 40 || bi_size > dib.len() {
        bail!("无效的 DIB 头长度：{bi_size}");
    }
    let bi_width = i32::from_le_bytes(dib[4..8].try_into().unwrap());
    let bi_height = i32::from_le_bytes(dib[8..12].try_into().unwrap());
    if bi_width <= 0 || bi_height == 0 {
        bail!("无效的 DIB 尺寸：{bi_width}x{bi_height}");
    }
    let width = bi_width as u32;
    let top_down = bi_height < 0;
    let height = bi_height.unsigned_abs();
    if width > 16_384 || height > 16_384 || u64::from(width) * u64::from(height) > 64_000_000 {
        bail!("DIB 位图尺寸超出安全上限：{width}x{height}");
    }

    let bit_count = u16::from_le_bytes(dib[14..16].try_into().unwrap());
    let compression = u32::from_le_bytes(dib[16..20].try_into().unwrap());
    let clr_used = u32::from_le_bytes(dib[32..36].try_into().unwrap()) as usize;

    const BI_RGB: u32 = 0;
    const BI_BITFIELDS: u32 = 3;

    if (bit_count == 24 && compression == BI_RGB)
        || (bit_count == 32 && matches!(compression, BI_RGB | BI_BITFIELDS))
    {
        let (r_mask, g_mask, b_mask, a_mask, extra_masks_bytes) = if bit_count == 32 {
            if bi_size >= 56 && compression == BI_BITFIELDS {
                let r = u32::from_le_bytes(dib[40..44].try_into().unwrap());
                let g = u32::from_le_bytes(dib[44..48].try_into().unwrap());
                let b = u32::from_le_bytes(dib[48..52].try_into().unwrap());
                let a = u32::from_le_bytes(dib[52..56].try_into().unwrap());
                (r, g, b, a, 0usize)
            } else if bi_size == 40 && compression == BI_BITFIELDS {
                if dib.len() < 52 {
                    bail!("BI_BITFIELDS DIB 缺少颜色掩码");
                }
                let r = u32::from_le_bytes(dib[40..44].try_into().unwrap());
                let g = u32::from_le_bytes(dib[44..48].try_into().unwrap());
                let b = u32::from_le_bytes(dib[48..52].try_into().unwrap());
                (r, g, b, 0u32, 12usize)
            } else {
                (0x00FF_0000u32, 0x0000_FF00u32, 0x0000_00FFu32, 0xFF00_0000u32, 0usize)
            }
        } else {
            (0, 0, 0, 0, 0)
        };

        let palette_bytes = clr_used
            .checked_mul(4)
            .ok_or_else(|| anyhow!("DIB 调色板大小溢出"))?;
        let pixel_offset = bi_size
            .checked_add(extra_masks_bytes)
            .and_then(|v| v.checked_add(palette_bytes))
            .ok_or_else(|| anyhow!("DIB 像素偏移溢出"))?;

        let stride = if bit_count == 24 {
            ((width as usize) * 3 + 3) & !3
        } else {
            (width as usize) * 4
        };
        let required_bytes = stride
            .checked_mul(height as usize)
            .ok_or_else(|| anyhow!("DIB 像素体积溢出"))?;
        if pixel_offset
            .checked_add(required_bytes)
            .is_none_or(|end| end > dib.len())
        {
            bail!("DIB 像素数据截断");
        }

        let pixels = &dib[pixel_offset..pixel_offset + required_bytes];
        let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
        let mut any_non_zero_alpha = false;

        for dst_y in 0..height as usize {
            let src_y = if top_down {
                dst_y
            } else {
                (height as usize - 1) - dst_y
            };
            let src_row = &pixels[src_y * stride..(src_y + 1) * stride];
            let dst_row = &mut rgba[dst_y * (width as usize) * 4..(dst_y + 1) * (width as usize) * 4];

            if bit_count == 24 {
                for x in 0..width as usize {
                    let s = x * 3;
                    let d = x * 4;
                    dst_row[d] = src_row[s + 2];
                    dst_row[d + 1] = src_row[s + 1];
                    dst_row[d + 2] = src_row[s];
                    dst_row[d + 3] = 255;
                }
                any_non_zero_alpha = true;
            } else {
                for x in 0..width as usize {
                    let s = x * 4;
                    let d = x * 4;
                    let px = u32::from_le_bytes(src_row[s..s + 4].try_into().unwrap());
                    let r = extract_masked_channel(px, r_mask);
                    let g = extract_masked_channel(px, g_mask);
                    let b = extract_masked_channel(px, b_mask);
                    let a = if a_mask != 0 {
                        extract_masked_channel(px, a_mask)
                    } else {
                        255
                    };
                    if a != 0 {
                        any_non_zero_alpha = true;
                    }
                    dst_row[d] = r;
                    dst_row[d + 1] = g;
                    dst_row[d + 2] = b;
                    dst_row[d + 3] = a;
                }
            }
        }

        // GDI / 画图 / 老版截图工具常在 32bpp DIB 中将全部 Alpha 字节填 0，需恢复为完全不透明。
        if bit_count == 32 && !any_non_zero_alpha {
            for px in rgba.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }

        return encode_rgba_to_png(width, height, &rgba);
    }

    // 其余格式（如 1/4/8/16bpp 调色板位图）补齐 14 字节 BITMAPFILEHEADER 回退 BMP 解码器。
    let palette_entries = if clr_used > 0 {
        clr_used
    } else if bit_count <= 8 {
        1usize << bit_count
    } else {
        0
    };
    let masks_bytes = if bi_size == 40 && compression == BI_BITFIELDS {
        12
    } else {
        0
    };
    let bf_off_bits = u32::try_from(14 + bi_size + masks_bytes + palette_entries * 4)
        .context("BMP 偏移超出范围")?;
    let bf_size = u32::try_from(14 + dib.len()).context("BMP 总长度超出范围")?;
    let mut bmp = Vec::with_capacity(14 + dib.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&bf_size.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&bf_off_bits.to_le_bytes());
    bmp.extend_from_slice(dib);

    let decoded = image::load_from_memory(&bmp).context("解码回退 BMP 失败")?;
    let rgba = decoded.to_rgba8();
    let (w, h) = rgba.dimensions();
    encode_rgba_to_png(w, h, rgba.as_raw())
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

/// 直接从 `CF_HDROP` 的 `HGLOBAL` 安全读取全部拖放/复制路径（不执行双重解引用）。
#[cfg(windows)]
pub fn read_hdrop_paths(hglobal: windows::Win32::Foundation::HGLOBAL) -> Vec<PathBuf> {
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    if hglobal.is_invalid() {
        return Vec::new();
    }
    let hdrop = HDROP(hglobal.0);
    let count = unsafe { DragQueryFileW(hdrop, 0xFFFF_FFFF, None) };
    let mut paths = Vec::with_capacity(count as usize);
    for index in 0..count {
        let len = unsafe { DragQueryFileW(hdrop, index, None) } as usize;
        if len == 0 {
            continue;
        }
        let mut buf = vec![0u16; len + 1];
        let copied = unsafe { DragQueryFileW(hdrop, index, Some(&mut buf)) } as usize;
        if copied > 0 {
            let text = String::from_utf16_lossy(&buf[..copied]);
            if !text.trim().is_empty() {
                paths.push(PathBuf::from(text));
            }
        }
    }
    paths
}

/// 读取当前 Windows 系统剪贴板的多格式原生内容（`CF_HDROP` / 无损图片 / `CF_DIBV5` / `CF_DIB` / `CF_HTML` / `CF_UNICODETEXT`）。
pub fn read_clipboard_payload() -> Option<ClipboardPayload> {
    #[cfg(windows)]
    {
        win32_read::read_clipboard_payload()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
pub(crate) fn register_clipboard_format(name: &str) -> Result<u32> {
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
pub(crate) fn read_hglobal_bytes(
    hglobal: windows::Win32::Foundation::HGLOBAL,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    if hglobal.is_invalid() {
        return None;
    }
    let size = unsafe { GlobalSize(hglobal) };
    if size == 0 || size > max_bytes {
        return None;
    }
    let ptr = unsafe { GlobalLock(hglobal) };
    if ptr.is_null() {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), size) };
    let out = slice.to_vec();
    let _ = unsafe { GlobalUnlock(hglobal) };
    Some(out)
}

#[cfg(windows)]
pub(crate) fn decode_utf16_nul(bytes: &[u8]) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        let u = u16::from_le_bytes([chunk[0], chunk[1]]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    String::from_utf16_lossy(&units)
}

#[cfg(windows)]
mod win32_read {
    use std::{thread, time::Duration};

    use windows::Win32::{
        Foundation::HGLOBAL,
        System::{
            DataExchange::{
                CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
            },
            Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT},
        },
    };

    use super::{
        CfHtmlData, ClipboardPayload, decode_dib_to_png, decode_utf16_nul, parse_cf_html,
        read_hdrop_paths, read_hglobal_bytes, register_clipboard_format,
    };

    const MAX_CLIPBOARD_BYTES: usize = 32 * 1024 * 1024;

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    fn get_format_bytes(fmt: u32) -> Option<Vec<u8>> {
        if unsafe { IsClipboardFormatAvailable(fmt) }.is_err() {
            return None;
        }
        let handle = unsafe { GetClipboardData(fmt) }.ok()?;
        read_hglobal_bytes(HGLOBAL(handle.0), MAX_CLIPBOARD_BYTES)
    }

    pub(super) fn read_clipboard_payload() -> Option<ClipboardPayload> {
        let mut opened = false;
        for _ in 0..8 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                opened = true;
                break;
            }
            thread::sleep(Duration::from_millis(12));
        }
        if !opened {
            return None;
        }
        let _guard = ClipboardGuard;

        // 1. CF_HDROP（资源管理器 / 微信 / QQ 等复制的文件列表）
        if unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP.0)) }.is_ok()
            && let Ok(handle) = unsafe { GetClipboardData(u32::from(CF_HDROP.0)) }
        {
            let paths = read_hdrop_paths(HGLOBAL(handle.0));
            if !paths.is_empty() {
                return Some(ClipboardPayload::Files(paths));
            }
        }

        // 预读取 CF_HTML 与 CF_UNICODETEXT，用于区分纯文本/表格复制（如 Excel 同时附带预览位图）与真实图片复制。
        let html: Option<CfHtmlData> = register_clipboard_format("HTML Format")
            .ok()
            .and_then(get_format_bytes)
            .and_then(|bytes| parse_cf_html(&bytes));

        let plain: Option<String> = get_format_bytes(u32::from(CF_UNICODETEXT.0))
            .map(|bytes| decode_utf16_nul(&bytes))
            .filter(|s| !s.is_empty());

        let html_has_img = html
            .as_ref()
            .is_some_and(|h| h.fragment.to_ascii_lowercase().contains("<img"));
        if plain.as_deref().is_some_and(|s| !s.trim().is_empty())
            && let Some(ref html_data) = html
            && !html_has_img
        {
            return Some(ClipboardPayload::Html {
                html: html_data.clone(),
                plain,
            });
        }

        // 2. 无损图片格式（保留 GIF 动图 / WebP / JPEG / SVG / PNG 原始扩展名）
        const IMAGE_FORMATS: &[(&str, &str)] = &[
            ("PNG", "png"),
            ("GIF", "gif"),
            ("JFIF", "jpg"),
            ("image/webp", "webp"),
            ("image/svg+xml", "svg"),
        ];
        for &(name, ext) in IMAGE_FORMATS {
            if let Ok(fmt) = register_clipboard_format(name)
                && let Some(bytes) = get_format_bytes(fmt)
                && !bytes.is_empty()
            {
                return Some(ClipboardPayload::Image {
                    bytes,
                    extension: ext,
                    html,
                });
            }
        }

        // 3. 回退 CF_DIBV5 / CF_DIB 位图解码为 PNG
        for fmt in [u32::from(CF_DIBV5.0), u32::from(CF_DIB.0)] {
            if let Some(dib) = get_format_bytes(fmt)
                && let Ok(png) = decode_dib_to_png(&dib)
            {
                return Some(ClipboardPayload::Image {
                    bytes: png,
                    extension: "png",
                    html,
                });
            }
        }

        // 4. CF_HTML 富文本
        if let Some(html) = html {
            return Some(ClipboardPayload::Html { html, plain });
        }

        // 5. 纯文本
        plain.map(ClipboardPayload::Text)
    }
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
    fn cf_html_offsets_match_exact_utf8_byte_positions_and_roundtrip_parse() {
        let fragment = "<p>你好 <strong>世界</strong><img src=\"/a.png\"/></p>";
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

        assert_eq!(
            &text[start_html..end_html],
            format!(
                "<html>\r\n<body>\r\n<!--StartFragment-->{fragment}<!--EndFragment-->\r\n</body>\r\n</html>"
            )
        );
        assert_eq!(&text[start_frag..end_frag], fragment);
        assert_eq!(end_html, bytes.len());

        let parsed = parse_cf_html(&bytes).unwrap();
        assert_eq!(parsed.fragment, fragment);
        assert_eq!(parsed.source_url, None);

        // 带 SourceURL 与缺失偏移 (-1) 的回退解析。
        let fallback_raw = b"Version:0.9\r\nStartHTML:-1\r\nEndHTML:-1\r\nSourceURL:https://example.com/post\r\n<html><body><!--StartFragment--><img src=\"/img.png\" alt=\"\xE5\x9B\xBE\"><!--EndFragment--></body></html>\0";
        let parsed2 = parse_cf_html(fallback_raw).unwrap();
        assert_eq!(parsed2.fragment, "<img src=\"/img.png\" alt=\"图\">");
        assert_eq!(
            parsed2.source_url.as_deref(),
            Some("https://example.com/post")
        );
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

        // 解码回 PNG 并校验尺寸与顶行红像素。
        let png = decode_dib_to_png(&dib).unwrap();
        let decoded = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(decoded.get_pixel(0, 1).0, [0, 0, 255, 255]);
    }

    #[test]
    fn decode_dib_supports_24bpp_top_down_and_dibv5_bitfields_zero_alpha() {
        // 1. 24bpp 自顶向下 1x2 位图（每行 3 字节 + 1 字节对齐填充）
        let mut dib24 = Vec::new();
        dib24.extend_from_slice(&40u32.to_le_bytes());
        dib24.extend_from_slice(&1i32.to_le_bytes());
        dib24.extend_from_slice(&(-2i32).to_le_bytes()); // top-down
        dib24.extend_from_slice(&1u16.to_le_bytes());
        dib24.extend_from_slice(&24u16.to_le_bytes());
        dib24.extend_from_slice(&0u32.to_le_bytes());
        dib24.extend_from_slice(&8u32.to_le_bytes());
        dib24.extend_from_slice(&[0u8; 16]);
        // 行 0：绿 (BGR = 0,255,0) + pad
        dib24.extend_from_slice(&[0, 255, 0, 0]);
        // 行 1：红 (BGR = 0,0,255) + pad
        dib24.extend_from_slice(&[0, 0, 255, 0]);

        let png24 = decode_dib_to_png(&dib24).unwrap();
        let img24 = image::load_from_memory(&png24).unwrap().to_rgba8();
        assert_eq!(img24.dimensions(), (1, 2));
        assert_eq!(img24.get_pixel(0, 0).0, [0, 255, 0, 255]);
        assert_eq!(img24.get_pixel(0, 1).0, [255, 0, 0, 255]);

        // 2. CF_DIBV5 (124B) BI_BITFIELDS 且全零 Alpha（GDI 常见情况）应自动还原不透明。
        let mut dibv5 = vec![0u8; 124];
        dibv5[0..4].copy_from_slice(&124u32.to_le_bytes());
        dibv5[4..8].copy_from_slice(&1i32.to_le_bytes());
        dibv5[8..12].copy_from_slice(&1i32.to_le_bytes());
        dibv5[12..14].copy_from_slice(&1u16.to_le_bytes());
        dibv5[14..16].copy_from_slice(&32u16.to_le_bytes());
        dibv5[16..20].copy_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
        dibv5[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
        dibv5[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
        dibv5[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
        dibv5[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
        // 单像素 BGRA = [10, 20, 30, 0] -> 还原为 RGBA [30, 20, 10, 255]
        dibv5.extend_from_slice(&[10, 20, 30, 0]);

        let png5 = decode_dib_to_png(&dibv5).unwrap();
        let img5 = image::load_from_memory(&png5).unwrap().to_rgba8();
        assert_eq!(img5.dimensions(), (1, 1));
        assert_eq!(img5.get_pixel(0, 0).0, [30, 20, 10, 255]);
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
