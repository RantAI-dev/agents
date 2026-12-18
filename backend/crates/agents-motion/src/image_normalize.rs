//! Bounded image verification and normalization for Prism assets (spec §5).
//!
//! PNG is decoded and re-encoded in-process through the existing `tiny-skia` PNG codec. JPEG and
//! WebP use the same fixed ffmpeg argument template as the Motion render boundary, then pass the
//! decoded pixels through the same bounded PNG encoder. Metadata is never copied, orientation is
//! applied from EXIF, alpha is preserved, and dimensions are verified before any pixel allocation.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Inclusive decoded-pixel ceiling for one still (spec §5).
pub const MAX_STILL_PIXELS: u64 = 16_000_000;
/// Inclusive source-byte ceiling for a chat upload (spec §5).
pub const MAX_CHAT_IMAGE_BYTES: usize = 15 * 1024 * 1024;
/// Inclusive source-byte ceiling for a project file / promotion (spec §5).
pub const MAX_PROJECT_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// Longest side of the generated thumbnail.
pub const THUMBNAIL_MAX_SIDE: u32 = 512;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(debug_assertions)]
const DEV_DIRECT_FFMPEG: bool = true;
#[cfg(not(debug_assertions))]
const DEV_DIRECT_FFMPEG: bool = false;

/// Whether this build may decode JPEG/WebP with a plain host ffmpeg child. Production builds
/// always route untrusted codecs through the isolated render container instead.
#[must_use]
pub const fn dev_direct_ffmpeg_enabled() -> bool {
    DEV_DIRECT_FFMPEG
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedImage {
    pub width: u32,
    pub height: u32,
    pub canonical_png: Vec<u8>,
    pub thumbnail_png: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NormalizeError {
    Unsupported,
    Malformed,
    Animated,
    TooLarge,
    DecodeFailed,
    EncodeFailed,
    SandboxUnavailable,
}

impl NormalizeError {
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported_media_type",
            Self::Malformed => "malformed_media",
            Self::Animated => "animated_media",
            Self::TooLarge => "payload_too_large",
            Self::DecodeFailed => "decode_failed",
            Self::EncodeFailed => "encode_failed",
            Self::SandboxUnavailable => "sandbox_unavailable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Webp,
}

impl ImageFormat {
    #[must_use]
    pub const fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageHeader {
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
    pub orientation: u16,
}

/// Inspects bytes without decoding pixels, enforcing the supported format and pilot limits.
///
/// # Errors
/// Returns a typed normalization error for unsupported, malformed, animated or oversized media.
pub fn inspect_image(bytes: &[u8]) -> Result<ImageHeader, NormalizeError> {
    let header = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        parse_png(bytes)?
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        parse_jpeg(bytes)?
    } else if bytes.len() >= 12
        && bytes.get(..4) == Some(b"RIFF")
        && bytes.get(8..12) == Some(b"WEBP")
    {
        parse_webp(bytes)?
    } else {
        return Err(NormalizeError::Unsupported);
    };
    if header.width == 0 || header.height == 0 {
        return Err(NormalizeError::Malformed);
    }
    let pixels = u64::from(header.width)
        .checked_mul(u64::from(header.height))
        .ok_or(NormalizeError::TooLarge)?;
    if pixels > MAX_STILL_PIXELS {
        return Err(NormalizeError::TooLarge);
    }
    Ok(header)
}

/// Verifies, orients, strips metadata and produces a canonical PNG plus thumbnail.
///
/// # Errors
/// Returns a typed error when the bytes are unsupported, animated, malformed or over a limit.
pub fn normalize_image(bytes: &[u8]) -> Result<NormalizedImage, NormalizeError> {
    if bytes.is_empty() || bytes.len() > MAX_CHAT_IMAGE_BYTES {
        return Err(if bytes.is_empty() {
            NormalizeError::Malformed
        } else {
            NormalizeError::TooLarge
        });
    }
    let header = inspect_image(bytes)?;
    let png_bytes = match header.format {
        ImageFormat::Png => bytes.to_vec(),
        ImageFormat::Jpeg | ImageFormat::Webp => ffmpeg_to_png(bytes, header.format)?,
    };
    normalize_png_rendition(&png_bytes, header.orientation)
}

/// Turns a bounded decoded PNG produced by the isolated decoder (or a PNG upload) into the
/// canonical oriented rendition and its thumbnail, with metadata stripped.
///
/// # Errors
/// Returns a typed error when the PNG cannot be decoded, oriented or encoded within the limits.
pub fn normalize_png_rendition(
    png_bytes: &[u8],
    orientation: u16,
) -> Result<NormalizedImage, NormalizeError> {
    let decoded =
        tiny_skia::Pixmap::decode_png(png_bytes).map_err(|_| NormalizeError::DecodeFailed)?;
    if decoded.width() == 0 || decoded.height() == 0 {
        return Err(NormalizeError::Malformed);
    }
    let oriented = apply_orientation(&decoded, orientation)?;
    if u64::from(oriented.width()) * u64::from(oriented.height()) > MAX_STILL_PIXELS {
        return Err(NormalizeError::TooLarge);
    }
    let canonical_png = oriented
        .encode_png()
        .map_err(|_| NormalizeError::EncodeFailed)?;
    let thumbnail = downscale(&oriented)?;
    let thumbnail_png = thumbnail
        .encode_png()
        .map_err(|_| NormalizeError::EncodeFailed)?;
    Ok(NormalizedImage {
        width: oriented.width(),
        height: oriented.height(),
        canonical_png,
        thumbnail_png,
    })
}

fn read_u16_be(bytes: &[u8], offset: usize) -> Option<u16> {
    let chunk: [u8; 2] = bytes.get(offset..offset.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_be_bytes(chunk))
}

fn read_u32_be(bytes: &[u8], offset: usize) -> Option<u32> {
    let chunk: [u8; 4] = bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_be_bytes(chunk))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let chunk: [u8; 4] = bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(chunk))
}

fn parse_orientation_from_exif(data: &[u8]) -> u16 {
    let tiff = data
        .strip_prefix(b"Exif\x00\x00")
        .or_else(|| data.strip_prefix(b"Exif\x00"))
        .unwrap_or(data);
    let Some(endian) = tiff.get(..2) else {
        return 1;
    };
    let little = endian == b"II";
    let read_u16 = |offset: usize| -> Option<u16> {
        let chunk: [u8; 2] = tiff.get(offset..offset.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(chunk)
        } else {
            u16::from_be_bytes(chunk)
        })
    };
    let read_u32 = |offset: usize| -> Option<u32> {
        let chunk: [u8; 4] = tiff.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(chunk)
        } else {
            u32::from_be_bytes(chunk)
        })
    };
    if read_u16(2) != Some(42) {
        return 1;
    }
    let Some(ifd_offset) = read_u32(4).and_then(|value| usize::try_from(value).ok()) else {
        return 1;
    };
    let Some(count) = read_u16(ifd_offset) else {
        return 1;
    };
    for index in 0..usize::from(count) {
        let Some(entry) = ifd_offset
            .checked_add(2)
            .and_then(|start| start.checked_add(index.checked_mul(12)?))
        else {
            break;
        };
        let Some(tag) = read_u16(entry) else {
            break;
        };
        if tag == 0x0112 {
            let Some(value_offset) = entry.checked_add(8) else {
                break;
            };
            let Some(value) = read_u16(value_offset) else {
                break;
            };
            if (1..=8).contains(&value) {
                return value;
            }
            return 1;
        }
    }
    1
}

fn parse_png(bytes: &[u8]) -> Result<ImageHeader, NormalizeError> {
    if bytes.len() < 33 {
        return Err(NormalizeError::Malformed);
    }
    let mut offset = 8usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut saw_ihdr = false;
    let mut orientation = 1u16;
    while let Some(length) = read_u32_be(bytes, offset).map(|value| value as usize) {
        let chunk_type_offset = offset.checked_add(4).ok_or(NormalizeError::Malformed)?;
        let chunk_type = bytes
            .get(
                chunk_type_offset
                    ..chunk_type_offset
                        .checked_add(4)
                        .ok_or(NormalizeError::Malformed)?,
            )
            .ok_or(NormalizeError::Malformed)?;
        let data_offset = chunk_type_offset
            .checked_add(4)
            .ok_or(NormalizeError::Malformed)?;
        let data_end = data_offset
            .checked_add(length)
            .ok_or(NormalizeError::Malformed)?;
        let next = data_end.checked_add(4).ok_or(NormalizeError::Malformed)?;
        if next > bytes.len() {
            return Err(NormalizeError::Malformed);
        }
        let data = bytes
            .get(data_offset..data_end)
            .ok_or(NormalizeError::Malformed)?;
        match chunk_type {
            b"IHDR" => {
                if saw_ihdr || length < 13 {
                    return Err(NormalizeError::Malformed);
                }
                width = read_u32_be(data, 0).ok_or(NormalizeError::Malformed)?;
                height = read_u32_be(data, 4).ok_or(NormalizeError::Malformed)?;
                saw_ihdr = true;
            }
            b"acTL" | b"fcTL" | b"fdAT" => return Err(NormalizeError::Animated),
            b"eXIf" => orientation = parse_orientation_from_exif(data),
            b"IEND" => break,
            _ => {}
        }
        offset = next;
    }
    if !saw_ihdr {
        return Err(NormalizeError::Malformed);
    }
    Ok(ImageHeader {
        format: ImageFormat::Png,
        width,
        height,
        orientation,
    })
}

fn parse_jpeg(bytes: &[u8]) -> Result<ImageHeader, NormalizeError> {
    let mut offset = 2usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut orientation = 1u16;
    let mut saw_sof = false;
    while offset < bytes.len() {
        let Some(byte) = bytes.get(offset) else {
            break;
        };
        if *byte != 0xFF {
            return Err(NormalizeError::Malformed);
        }
        offset = offset.checked_add(1).ok_or(NormalizeError::Malformed)?;
        while bytes.get(offset) == Some(&0xFF) {
            offset = offset.checked_add(1).ok_or(NormalizeError::Malformed)?;
        }
        let marker = *bytes.get(offset).ok_or(NormalizeError::Malformed)?;
        offset = offset.checked_add(1).ok_or(NormalizeError::Malformed)?;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if matches!(marker, 0xD0..=0xD7 | 0x01) {
            continue;
        }
        let length = usize::from(read_u16_be(bytes, offset).ok_or(NormalizeError::Malformed)?);
        if length < 2 {
            return Err(NormalizeError::Malformed);
        }
        let payload_start = offset.checked_add(2).ok_or(NormalizeError::Malformed)?;
        let payload_end = offset
            .checked_add(length)
            .ok_or(NormalizeError::Malformed)?;
        if payload_end > bytes.len() {
            return Err(NormalizeError::Malformed);
        }
        let payload = bytes
            .get(payload_start..payload_end)
            .ok_or(NormalizeError::Malformed)?;
        if marker == 0xE1 && payload.starts_with(b"Exif\x00\x00") {
            orientation = parse_orientation_from_exif(payload);
        }
        if marker == 0xE2 && payload.starts_with(b"MPF\x00") {
            return Err(NormalizeError::Animated);
        }
        if matches!(
            marker,
            0xC0 | 0xC1
                | 0xC2
                | 0xC3
                | 0xC5
                | 0xC6
                | 0xC7
                | 0xC9
                | 0xCA
                | 0xCB
                | 0xCD
                | 0xCE
                | 0xCF
        ) {
            if saw_sof || payload.len() < 5 {
                return Err(NormalizeError::Malformed);
            }
            height = u32::from(read_u16_be(payload, 1).ok_or(NormalizeError::Malformed)?);
            width = u32::from(read_u16_be(payload, 3).ok_or(NormalizeError::Malformed)?);
            saw_sof = true;
        }
        offset = payload_end;
    }
    if !saw_sof {
        return Err(NormalizeError::Malformed);
    }
    Ok(ImageHeader {
        format: ImageFormat::Jpeg,
        width,
        height,
        orientation,
    })
}

fn parse_webp(bytes: &[u8]) -> Result<ImageHeader, NormalizeError> {
    let mut offset = 12usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut orientation = 1u16;
    let mut image_chunks = 0u8;
    let mut canvas: Option<(u32, u32)> = None;
    while offset.checked_add(8).is_some_and(|end| end <= bytes.len()) {
        let fourcc = bytes
            .get(offset..offset + 4)
            .ok_or(NormalizeError::Malformed)?;
        let length = read_u32_le(bytes, offset + 4).ok_or(NormalizeError::Malformed)?;
        let length_usize = usize::try_from(length).map_err(|_| NormalizeError::Malformed)?;
        let data_start = offset.checked_add(8).ok_or(NormalizeError::Malformed)?;
        let data_end = data_start
            .checked_add(length_usize)
            .ok_or(NormalizeError::Malformed)?;
        if data_end > bytes.len() {
            return Err(NormalizeError::Malformed);
        }
        let data = bytes
            .get(data_start..data_end)
            .ok_or(NormalizeError::Malformed)?;
        match fourcc {
            b"VP8X" => {
                if data.len() < 10 {
                    return Err(NormalizeError::Malformed);
                }
                let byte = |index: usize| -> Result<u32, NormalizeError> {
                    data.get(index)
                        .map(|value| u32::from(*value))
                        .ok_or(NormalizeError::Malformed)
                };
                let flags = byte(0)?;
                if flags & 0x02 != 0 {
                    return Err(NormalizeError::Animated);
                }
                let w = 1 + byte(4)? + (byte(5)? << 8) + (byte(6)? << 16);
                let h = 1 + byte(7)? + (byte(8)? << 8) + (byte(9)? << 16);
                canvas = Some((w, h));
            }
            b"ANIM" | b"ANMF" => return Err(NormalizeError::Animated),
            b"VP8 " => {
                if data.len() < 10 || data.get(3..6) != Some([0x9D, 0x01, 0x2A].as_slice()) {
                    return Err(NormalizeError::Malformed);
                }
                let w_bits = read_u16_le(data, 6).ok_or(NormalizeError::Malformed)?;
                let h_bits = read_u16_le(data, 8).ok_or(NormalizeError::Malformed)?;
                width = u32::from(w_bits & 0x3FFF);
                height = u32::from(h_bits & 0x3FFF);
                image_chunks = image_chunks.saturating_add(1);
            }
            b"VP8L" => {
                if data.len() < 5 || *data.first().ok_or(NormalizeError::Malformed)? != 0x2F {
                    return Err(NormalizeError::Malformed);
                }
                let bits = read_u32_le(data, 1).ok_or(NormalizeError::Malformed)?;
                width = (bits & 0x3FFF) + 1;
                height = ((bits >> 14) & 0x3FFF) + 1;
                image_chunks = image_chunks.saturating_add(1);
            }
            b"EXIF" => orientation = parse_orientation_from_exif(data),
            _ => {}
        }
        if image_chunks > 1 {
            return Err(NormalizeError::Animated);
        }
        let padded = length_usize
            .checked_add(length_usize & 1)
            .ok_or(NormalizeError::Malformed)?;
        offset = data_start
            .checked_add(padded)
            .ok_or(NormalizeError::Malformed)?;
    }
    if image_chunks == 0 {
        return Err(NormalizeError::Malformed);
    }
    if let Some((canvas_width, canvas_height)) = canvas
        && (canvas_width != width || canvas_height != height)
    {
        return Err(NormalizeError::Malformed);
    }
    Ok(ImageHeader {
        format: ImageFormat::Webp,
        width,
        height,
        orientation,
    })
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let chunk: [u8; 2] = bytes.get(offset..offset.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(chunk))
}

fn apply_orientation(
    source: &tiny_skia::Pixmap,
    orientation: u16,
) -> Result<tiny_skia::Pixmap, NormalizeError> {
    if orientation == 1 {
        return Ok(source.clone());
    }
    let (src_w, src_h) = (source.width(), source.height());
    let (dst_w, dst_h) = if (5..=8).contains(&orientation) {
        (src_h, src_w)
    } else {
        (src_w, src_h)
    };
    let mut dest = tiny_skia::Pixmap::new(dst_w, dst_h).ok_or(NormalizeError::DecodeFailed)?;
    let src_data = source.data();
    let dest_data = dest.data_mut();
    for dy in 0..dst_h {
        for dx in 0..dst_w {
            let (sx, sy) = match orientation {
                2 => (src_w - 1 - dx, dy),
                3 => (src_w - 1 - dx, src_h - 1 - dy),
                4 => (dx, src_h - 1 - dy),
                5 => (dy, dx),
                6 => (dy, src_h - 1 - dx),
                7 => (src_w - 1 - dy, src_h - 1 - dx),
                8 => (src_w - 1 - dy, dx),
                _ => (dx, dy),
            };
            let src_offset = (sy * src_w + sx) as usize * 4;
            let dst_offset = (dy * dst_w + dx) as usize * 4;
            if let (Some(src_px), Some(dst_px)) = (
                src_data.get(src_offset..src_offset + 4),
                dest_data.get_mut(dst_offset..dst_offset + 4),
            ) {
                dst_px.copy_from_slice(src_px);
            }
        }
    }
    Ok(dest)
}

fn downscale(source: &tiny_skia::Pixmap) -> Result<tiny_skia::Pixmap, NormalizeError> {
    let (w, h) = (source.width(), source.height());
    let longest = w.max(h);
    if longest <= THUMBNAIL_MAX_SIDE {
        return Ok(source.clone());
    }
    let scale = f64::from(THUMBNAIL_MAX_SIDE) / f64::from(longest);
    let dst_w = (f64::from(w) * scale).round().max(1.0) as u32;
    let dst_h = (f64::from(h) * scale).round().max(1.0) as u32;
    let mut dest = tiny_skia::Pixmap::new(dst_w, dst_h).ok_or(NormalizeError::DecodeFailed)?;
    let src_data = source.data();
    let dest_data = dest.data_mut();
    for dy in 0..dst_h {
        let y0 = (u64::from(dy) * u64::from(h)) / u64::from(dst_h);
        let y1 = (((u64::from(dy) + 1) * u64::from(h)) / u64::from(dst_h)).max(y0 + 1);
        for dx in 0..dst_w {
            let x0 = (u64::from(dx) * u64::from(w)) / u64::from(dst_w);
            let x1 = (((u64::from(dx) + 1) * u64::from(w)) / u64::from(dst_w)).max(x0 + 1);
            let mut sum = [0u64; 4];
            let mut count = 0u64;
            for sy in y0.min(u64::from(h - 1))..=((y1 - 1).min(u64::from(h - 1))) {
                for sx in x0.min(u64::from(w - 1))..=((x1 - 1).min(u64::from(w - 1))) {
                    let offset = (sy as u32 * w + sx as u32) as usize * 4;
                    if let Some(px) = src_data.get(offset..offset + 4) {
                        for (index, value) in px.iter().enumerate() {
                            if let Some(slot) = sum.get_mut(index) {
                                *slot += u64::from(*value);
                            }
                        }
                        count += 1;
                    }
                }
            }
            let denom = count.max(1);
            let dst_offset = (dy * dst_w + dx) as usize * 4;
            if let Some(px) = dest_data.get_mut(dst_offset..dst_offset + 4) {
                for (index, value) in px.iter_mut().enumerate() {
                    *value =
                        u8::try_from(sum.get(index).copied().unwrap_or(0) / denom).unwrap_or(0);
                }
            }
        }
    }
    Ok(dest)
}

fn temp_dir() -> Result<PathBuf, NormalizeError> {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "rantai-asset-normalize-{}-{nanos}-{counter}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).map_err(|_| NormalizeError::EncodeFailed)?;
    Ok(dir)
}

fn ffmpeg_binary() -> String {
    std::env::var("RANTAI_ASSET_FFMPEG")
        .or_else(|_| std::env::var("MOTION_RENDER_FFMPEG"))
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "ffmpeg".to_owned())
}

fn ffmpeg_to_png(bytes: &[u8], format: ImageFormat) -> Result<Vec<u8>, NormalizeError> {
    ffmpeg_to_png_with_mode(bytes, format, DEV_DIRECT_FFMPEG)
}

fn ffmpeg_to_png_with_mode(
    bytes: &[u8],
    format: ImageFormat,
    dev_mode: bool,
) -> Result<Vec<u8>, NormalizeError> {
    if !dev_mode {
        return Err(NormalizeError::SandboxUnavailable);
    }
    let dir = temp_dir()?;
    let result = (|| {
        let input = dir.join(match format {
            ImageFormat::Jpeg => "source.jpg",
            ImageFormat::Webp => "source.webp",
            ImageFormat::Png => "source.png",
        });
        let output = dir.join("out.png");
        let mut file = std::fs::File::create(&input).map_err(|_| NormalizeError::DecodeFailed)?;
        file.write_all(bytes)
            .map_err(|_| NormalizeError::DecodeFailed)?;
        drop(file);
        let mut child = std::process::Command::new(ffmpeg_binary())
            .args([
                "-hide_banner",
                "-nostdin",
                "-loglevel",
                "error",
                "-noautorotate",
                "-i",
            ])
            .arg(&input)
            .args([
                "-frames:v",
                "1",
                "-map_metadata",
                "-1",
                "-vf",
                "format=rgba",
                "-c:v",
                "png",
                "-f",
                "image2",
            ])
            .arg(&output)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|_| NormalizeError::DecodeFailed)?;
        let deadline = Instant::now() + Duration::from_secs(15);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        let Some(status) = status else {
            return Err(NormalizeError::DecodeFailed);
        };
        if !status.success() {
            return Err(NormalizeError::DecodeFailed);
        }
        let metadata = std::fs::metadata(&output).map_err(|_| NormalizeError::DecodeFailed)?;
        if metadata.len() > 64 * 1024 * 1024 {
            return Err(NormalizeError::TooLarge);
        }
        std::fs::read(&output).map_err(|_| NormalizeError::DecodeFailed)
    })();
    let _ = remove_dir_bounded(&dir);
    result
}

fn remove_dir_bounded(dir: &Path) -> Result<(), std::io::Error> {
    std::fs::remove_dir_all(dir)
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::unwrap_used,
        reason = "unit tests assert fixed local PNG fixtures"
    )]
    use super::*;

    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(b"IHDR");
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&[8, 6, 0, 0, 0]);
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(b"IEND");
        out.extend_from_slice(&[0; 4]);
        out
    }

    #[test]
    fn still_pixel_limit_is_exact_and_fails_one_over() {
        let at_limit = png_header(4000, 4000);
        let header = inspect_image(&at_limit).expect("16,000,000 pixels accepted");
        assert_eq!(header.width, 4000);
        assert_eq!(header.height, 4000);
        assert_eq!(header.orientation, 1);

        let over = png_header(4000, 4001);
        assert_eq!(inspect_image(&over), Err(NormalizeError::TooLarge));
    }

    #[test]
    fn animation_and_unsupported_media_are_rejected_before_decode() {
        let mut animated = Vec::new();
        animated.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        animated.extend_from_slice(&13u32.to_be_bytes());
        animated.extend_from_slice(b"IHDR");
        animated.extend_from_slice(&1u32.to_be_bytes());
        animated.extend_from_slice(&1u32.to_be_bytes());
        animated.extend_from_slice(&[8, 6, 0, 0, 0]);
        animated.extend_from_slice(&[0; 4]);
        animated.extend_from_slice(&8u32.to_be_bytes());
        animated.extend_from_slice(b"acTL");
        animated.extend_from_slice(&[0; 8]);
        animated.extend_from_slice(&[0; 4]);
        assert_eq!(inspect_image(&animated), Err(NormalizeError::Animated));
        assert_eq!(inspect_image(b"GIF89a"), Err(NormalizeError::Unsupported));
    }

    #[test]
    fn animated_webp_and_mpo_jpeg_are_rejected() {
        // VP8X with the animation flag set.
        let mut webp = Vec::new();
        webp.extend_from_slice(b"RIFF");
        webp.extend_from_slice(&22u32.to_le_bytes());
        webp.extend_from_slice(b"WEBP");
        webp.extend_from_slice(b"VP8X");
        webp.extend_from_slice(&10u32.to_le_bytes());
        webp.push(0x02);
        webp.extend_from_slice(&[0; 3]);
        webp.extend_from_slice(&[0; 6]);
        assert_eq!(inspect_image(&webp), Err(NormalizeError::Animated));

        // JPEG APP2 MPF marker means a multi-picture (multi-frame) file.
        let mut jpeg = Vec::new();
        jpeg.extend_from_slice(&[0xFF, 0xD8]);
        jpeg.extend_from_slice(&[0xFF, 0xE2, 0x00, 0x07]);
        jpeg.extend_from_slice(b"MPF\x00");
        jpeg.push(0);
        assert_eq!(inspect_image(&jpeg), Err(NormalizeError::Animated));
    }

    #[test]
    fn jpeg_and_webp_normalize_through_the_bounded_ffmpeg_template() {
        let mut pixmap = tiny_skia::Pixmap::new(2, 2).expect("pixmap");
        pixmap.data_mut().copy_from_slice(&[
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ]);
        let png = pixmap.encode_png().expect("png");
        let dir = temp_dir().expect("temp");
        let input = dir.join("in.png");
        std::fs::write(&input, &png).expect("input");
        for (name, ext) in [("out.jpg", "jpg"), ("out.webp", "webp")] {
            let output = dir.join(name);
            let status = std::process::Command::new(ffmpeg_binary())
                .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y", "-i"])
                .arg(&input)
                .args(["-frames:v", "1"])
                .arg(&output)
                .status();
            let Ok(status) = status else {
                let _ = remove_dir_bounded(&dir);
                return;
            };
            if !status.success() {
                let _ = remove_dir_bounded(&dir);
                return;
            }
            let bytes = std::fs::read(&output).expect("encoded fixture");
            let header = inspect_image(&bytes).expect("header");
            assert_eq!(
                header.format,
                if ext == "jpg" {
                    ImageFormat::Jpeg
                } else {
                    ImageFormat::Webp
                }
            );
            let normalized = normalize_image(&bytes).expect("normalize");
            assert_eq!((normalized.width, normalized.height), (2, 2));
            assert!(normalized.canonical_png.starts_with(b"\x89PNG"));
        }
        let _ = remove_dir_bounded(&dir);
    }

    #[test]
    fn direct_ffmpeg_is_refused_outside_dev_mode() {
        let error = ffmpeg_to_png_with_mode(&[0xFF, 0xD8, 0xFF], ImageFormat::Jpeg, false)
            .expect_err("release mode must refuse host ffmpeg");
        assert_eq!(error, NormalizeError::SandboxUnavailable);
        assert_eq!(error.code(), "sandbox_unavailable");
        let webp_error = ffmpeg_to_png_with_mode(b"RIFF", ImageFormat::Webp, false)
            .expect_err("release mode must refuse host ffmpeg for WebP");
        assert_eq!(webp_error.code(), "sandbox_unavailable");
    }

    #[test]
    fn png_normalization_strips_metadata_and_keeps_alpha() {
        let mut pixmap = tiny_skia::Pixmap::new(2, 2).expect("pixmap");
        pixmap
            .data_mut()
            .copy_from_slice(&[255, 0, 0, 255, 128, 0, 0, 128, 0, 255, 0, 255, 0, 0, 0, 0]);
        let raw = pixmap.encode_png().expect("png");
        let normalized = normalize_image(&raw).expect("normalize");
        assert_eq!((normalized.width, normalized.height), (2, 2));
        let decoded = tiny_skia::Pixmap::decode_png(&normalized.canonical_png).expect("decoded");
        assert_eq!(decoded.data(), pixmap.data());
        assert!(normalized.thumbnail_png.len() > 8);
        // No accidental metadata chunks survive re-encoding.
        assert!(!normalized.canonical_png.windows(4).any(|w| w == b"eXIf"));
    }
}
