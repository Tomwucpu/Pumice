//! 图片原始尺寸探测。
//!
//! 排版需要「按原始比例缩放到正文宽度内」，但 GPUI 的图片元素不暴露同步的
//! 内在尺寸，等到图片解码完成再排版会先出现一次跳动。这里直接读文件头：
//! PNG/JPEG/GIF/WebP 的尺寸都在固定偏移上，几十字节就能拿到，
//! 且不需要打开解码器（`image` crate 只启用了 png feature）。

use std::{fs, path::Path};

/// 只读前 64 KiB：EXIF 很长的 JPEG 里 SOF 段也可能排得比较靠后。
const HEADER_BYTES: usize = 64 * 1024;

/// 本地图片文件解码上限（50 MiB）。
pub const MAX_LOCAL_IMAGE_FILE_BYTES: u64 = 50 * 1024 * 1024;
/// 远程图片与普通字节载荷解码上限（32 MiB）。
pub const MAX_REMOTE_IMAGE_BYTES: usize = 32 * 1024 * 1024;
/// 单条 `data:` URI 解码后原始字节上限（16 MiB）。
pub const MAX_DATA_URI_RAW_BYTES: usize = 16 * 1024 * 1024;
/// SVG 源码最大字节数（4 MiB）。
pub const MAX_SVG_SOURCE_BYTES: usize = 4 * 1024 * 1024;
/// 图像文件头原始尺寸熔断线：单边 <= 32768px 且总像素 <= 100 MP。
pub const MAX_IMAGE_RAW_EDGE: u32 = 32_768;
pub const MAX_IMAGE_RAW_PIXELS: u64 = 100_000_000;

/// 校验图像文件头声明的原始尺寸是否处于安全解码边界内（防解压炸弹）。
pub fn is_safe_raw_image_dimensions(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_IMAGE_RAW_EDGE
        && height <= MAX_IMAGE_RAW_EDGE
        && u64::from(width).saturating_mul(u64::from(height)) <= MAX_IMAGE_RAW_PIXELS
}

/// 从完整文件头字节解析宽高。识别不了时返回 `None`，由调用方回退到默认框。
pub fn image_size_of(bytes: &[u8]) -> Option<(u32, u32)> {
    png_size(bytes)
        .or_else(|| gif_size(bytes))
        .or_else(|| webp_size(bytes))
        .or_else(|| jpeg_size(bytes))
        .or_else(|| bmp_size(bytes))
        .filter(|(width, height)| *width > 0 && *height > 0)
}

/// 读取图片文件的原始尺寸。
pub fn image_size(path: &Path) -> Option<(u32, u32)> {
    let bytes = read_header(path)?;
    image_size_of(&bytes)
}

fn read_header(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;

    let mut file = fs::File::open(path).ok()?;
    let mut buffer = vec![0; HEADER_BYTES];
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(_) => return None,
        }
    }
    buffer.truncate(filled);
    Some(buffer)
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at + 4)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn be16(bytes: &[u8], at: usize) -> Option<u16> {
    let slice = bytes.get(at..at + 2)?;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

fn le16(bytes: &[u8], at: usize) -> Option<u16> {
    let slice = bytes.get(at..at + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn le24(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at + 3)?;
    Some(u32::from(slice[0]) | u32::from(slice[1]) << 8 | u32::from(slice[2]) << 16)
}

fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if bytes.get(..8)? != SIGNATURE || bytes.get(12..16)? != b"IHDR" {
        return None;
    }
    Some((be32(bytes, 16)?, be32(bytes, 20)?))
}

fn gif_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..6)? != b"GIF87a" && bytes.get(..6)? != b"GIF89a" {
        return None;
    }
    Some((
        u32::from(le16(bytes, 6)?),
        u32::from(le16(bytes, 8)?),
    ))
}

fn webp_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..4)? != b"RIFF" || bytes.get(8..12)? != b"WEBP" {
        return None;
    }
    match bytes.get(12..16)? {
        // 扩展格式：画布尺寸是 24 位「宽-1 / 高-1」。
        b"VP8X" => Some((le24(bytes, 24)? + 1, le24(bytes, 27)? + 1)),
        // 有损格式：跳过 3 字节帧标签与 3 字节同步码，随后各 14 位宽高。
        b"VP8 " => {
            if bytes.get(23..26)? != [0x9d, 0x01, 0x2a] {
                return None;
            }
            let width = u16::from_le_bytes([*bytes.get(26)?, *bytes.get(27)?]) & 0x3fff;
            let height = u16::from_le_bytes([*bytes.get(28)?, *bytes.get(29)?]) & 0x3fff;
            Some((u32::from(width), u32::from(height)))
        }
        // 无损格式：14 位宽高各减一，紧凑排列。
        b"VP8L" => {
            if *bytes.get(20)? != 0x2f {
                return None;
            }
            let bits = le32_at(bytes, 21)?;
            let width = (bits & 0x3fff) + 1;
            let height = ((bits >> 14) & 0x3fff) + 1;
            Some((width, height))
        }
        _ => None,
    }
}

fn le32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn bmp_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..2)? != b"BM" {
        return None;
    }
    let dib_size = le32_at(bytes, 14)?;
    if dib_size == 12 {
        // BITMAPCOREHEADER：宽高均为 16 位无符号小端整数。
        let width = u32::from(le16(bytes, 18)?);
        let height = u32::from(le16(bytes, 20)?);
        return Some((width, height));
    }
    if dib_size >= 40 {
        // BITMAPINFOHEADER 及后续版本：宽为正 32 位有符号整数，高可为负（自顶向下 DIB）。
        let width = i32::from_le_bytes(bytes.get(18..22)?.try_into().ok()?);
        let height = i32::from_le_bytes(bytes.get(22..26)?.try_into().ok()?);
        if width <= 0 || height == 0 {
            return None;
        }
        return Some((width as u32, height.unsigned_abs()));
    }
    None
}

fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..2)? != [0xff, 0xd8] {
        return None;
    }
    let mut i = 2;
    while i + 3 < bytes.len() {
        if bytes[i] != 0xff {
            i += 1;
            continue;
        }
        let marker = bytes[i + 1];
        // 填充字节与无长度的独立标记。
        if marker == 0xff {
            i += 1;
            continue;
        }
        if matches!(marker, 0xd8 | 0x01) || (0xd0..=0xd7).contains(&marker) {
            i += 2;
            continue;
        }
        let length = usize::from(be16(bytes, i + 2)?);
        if length < 2 {
            return None;
        }
        // SOF0–SOF15，跳过 DHT(C4)、JPG(C8)、DAC(CC)。
        let is_sof = (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc);
        if is_sof {
            let height = u32::from(be16(bytes, i + 5)?);
            let width = u32::from(be16(bytes, i + 7)?);
            return Some((width, height));
        }
        i += 2 + length;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes
    }

    fn gif(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes
    }

    fn jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![0xff, 0xd8];
        // APP0：16 字节负载，用来验证扫描会跳过非 SOF 段。
        bytes.extend_from_slice(&[0xff, 0xe0, 0x00, 0x12]);
        bytes.extend_from_slice(&[0u8; 16]);
        bytes.extend_from_slice(&[0xff, 0xc0, 0x00, 0x11, 0x08]);
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&[0x03, 0, 0, 0, 0, 0, 0, 0, 0]);
        bytes
    }

    fn webp_vp8x(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(b"WEBP");
        bytes.extend_from_slice(b"VP8X");
        bytes.extend_from_slice(&10u32.to_le_bytes());
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        bytes.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
        bytes.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
        bytes
    }

    #[test]
    fn reads_png_gif_jpeg_and_webp_headers() {
        assert_eq!(image_size_of(&png(1920, 1080)), Some((1920, 1080)));
        assert_eq!(image_size_of(&gif(320, 240)), Some((320, 240)));
        assert_eq!(image_size_of(&jpeg(800, 600)), Some((800, 600)));
        assert_eq!(image_size_of(&webp_vp8x(1024, 768)), Some((1024, 768)));
    }

    #[test]
    fn rejects_unknown_or_truncated_input() {
        assert_eq!(image_size_of(b""), None);
        assert_eq!(image_size_of(b"not an image at all"), None);
        // 只有签名、没有 IHDR：不能猜尺寸。
        assert_eq!(image_size_of(&png(10, 10)[..12]), None);
        // 零尺寸不是合法图片。
        assert_eq!(image_size_of(&png(0, 100)), None);
    }

    #[test]
    fn missing_file_yields_no_size() {
        assert_eq!(image_size(Path::new("不存在的图片.png")), None);
    }

    fn bmp_info(width: i32, height: i32) -> Vec<u8> {
        let mut bytes = vec![0u8; 54];
        bytes[0] = b'B';
        bytes[1] = b'M';
        bytes[14..18].copy_from_slice(&40u32.to_le_bytes());
        bytes[18..22].copy_from_slice(&width.to_le_bytes());
        bytes[22..26].copy_from_slice(&height.to_le_bytes());
        bytes
    }

    fn bmp_core(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![0u8; 26];
        bytes[0] = b'B';
        bytes[1] = b'M';
        bytes[14..18].copy_from_slice(&12u32.to_le_bytes());
        bytes[18..20].copy_from_slice(&width.to_le_bytes());
        bytes[20..22].copy_from_slice(&height.to_le_bytes());
        bytes
    }

    #[test]
    fn reads_bmp_headers_and_validates_raw_dimension_guardrails() {
        assert_eq!(image_size_of(&bmp_info(640, 480)), Some((640, 480)));
        assert_eq!(image_size_of(&bmp_info(640, -480)), Some((640, 480)));
        assert_eq!(image_size_of(&bmp_core(320, 200)), Some((320, 200)));
        assert_eq!(image_size_of(&bmp_info(-10, 10)), None);

        // 解压炸弹与极端尺寸拦截。
        assert!(!is_safe_raw_image_dimensions(50_000, 50_000));
        assert!(!is_safe_raw_image_dimensions(MAX_IMAGE_RAW_EDGE + 1, 10));
        assert!(!is_safe_raw_image_dimensions(20_000, 20_000));
        assert!(!is_safe_raw_image_dimensions(0, 100));
        assert!(is_safe_raw_image_dimensions(10_000, 10_000));
        assert!(is_safe_raw_image_dimensions(MAX_IMAGE_RAW_EDGE, 3000));
    }
}
