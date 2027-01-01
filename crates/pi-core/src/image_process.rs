//! 图片归一化：把进入会话历史的图片压到 provider 的内联上限内。
//!
//! 对应上游四个文件（`ref <文件>:<行号>` 均指 `ref/pi-0.87.1/packages/coding-agent/src/utils/`）：
//! - `image-process.ts`（`processImage`：格式归一 + 缩放 + 提示语）；
//! - `image-resize-core.ts`（`resizeImageInProcess`：尺寸/字节双上限的收缩策略）；
//! - `exif-orientation.ts`（`applyExifOrientation`：JPEG/WebP 的 EXIF 方向矫正）；
//! - `tool-result-images.ts`（`normalizeToolResultImages`：工具结果里的图片统一归一）。
//!
//! 上游用 Photon（Rust/WASM）做解码/缩放/编码；这里直接用 `image` crate，
//! **策略与阈值照抄**，像素重采样的具体实现必然不同（Lanczos3 同名滤波器）。
//!
//! 已知偏离：上游允许模型级覆盖 `model.inputLimits.images.resize`
//! （`image-process.ts:42` / `read.ts:117`）。本仓 `models.json` 尚未解析 `inputLimits`，
//! 因此这里只用内置默认值；见 `LIMITATIONS.md`。

use std::io::Cursor;

use image::{DynamicImage, ImageFormat, RgbImage};

/// `settings.images.autoResize`（ref `settings-manager.ts:1306-1308`，默认 `true`）。
///
/// 生命周期：**进程级**，CLI 启动/设置变更时单点写入，其余线程只读；原子量读写无锁。
static AUTO_RESIZE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// 写入 `autoResize` 开关。
pub fn set_auto_resize(enabled: bool) {
    AUTO_RESIZE.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// 读 `autoResize` 开关（默认 `true`）。
#[must_use]
pub fn auto_resize() -> bool {
    AUTO_RESIZE.load(std::sync::atomic::Ordering::Relaxed)
}

/// 模型级缩放档位（`models.json` 的 `inputLimits.images.resize`，ref
/// `image-process.ts:42` / `read.ts:117`）。`None` = 该模型没声明，用内置默认值。
///
/// 生命周期：进程级，模型解析/切换时单点写入，其余线程只读（原子量）。
static MODEL_MAX_WIDTH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static MODEL_MAX_HEIGHT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static MODEL_MAX_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MODEL_JPEG_QUALITY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// 当前模型是否接受图片输入：-1 = 未知，0 = 不接受，1 = 接受。
static MODEL_SUPPORTS_IMAGES: std::sync::atomic::AtomicI8 = std::sync::atomic::AtomicI8::new(-1);

/// 模型级缩放档位的原始声明（字段全为 `Option` ⇒ "没声明就用默认值"）。
#[derive(Clone, Copy, Debug, Default)]
pub struct ModelResizeOverride {
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    pub max_bytes: Option<usize>,
    pub jpeg_quality: Option<u8>,
}

/// 写入模型级缩放档位（`None` = 全部回默认值）。
pub fn set_model_image_resize(resize: Option<ModelResizeOverride>) {
    use std::sync::atomic::Ordering;
    let resize = resize.unwrap_or_default();
    MODEL_MAX_WIDTH.store(resize.max_width.unwrap_or(0), Ordering::Relaxed);
    MODEL_MAX_HEIGHT.store(resize.max_height.unwrap_or(0), Ordering::Relaxed);
    MODEL_MAX_BYTES.store(
        resize
            .max_bytes
            .and_then(|value| u64::try_from(value).ok())
            .unwrap_or(0),
        Ordering::Relaxed,
    );
    MODEL_JPEG_QUALITY.store(resize.jpeg_quality.unwrap_or(0), Ordering::Relaxed);
}

/// 写入"当前模型是否接受图片输入"（`None` = 未知，read 工具据此决定要不要提示）。
pub fn set_model_supports_images(supports: Option<bool>) {
    let value = match supports {
        None => -1,
        Some(false) => 0,
        Some(true) => 1,
    };
    MODEL_SUPPORTS_IMAGES.store(value, std::sync::atomic::Ordering::Relaxed);
}

/// 当前模型是否接受图片输入（`None` = 未知）。
#[must_use]
pub fn model_supports_images() -> Option<bool> {
    match MODEL_SUPPORTS_IMAGES.load(std::sync::atomic::Ordering::Relaxed) {
        -1 => None,
        0 => Some(false),
        1 => Some(true),
        _other => None,
    }
}

/// 生效的缩放档位：模型级覆盖逐字段压过默认值（ref `image-resize-core.ts:23`：
/// `{ ...DEFAULT_OPTIONS, ...options }`）。
#[must_use]
pub fn resize_options() -> ImageResizeOptions {
    use std::sync::atomic::Ordering;
    let defaults = ImageResizeOptions::default();
    let width = MODEL_MAX_WIDTH.load(Ordering::Relaxed);
    let height = MODEL_MAX_HEIGHT.load(Ordering::Relaxed);
    let bytes = MODEL_MAX_BYTES.load(Ordering::Relaxed);
    let quality = MODEL_JPEG_QUALITY.load(Ordering::Relaxed);
    ImageResizeOptions {
        max_width: if width == 0 {
            defaults.max_width
        } else {
            width
        },
        max_height: if height == 0 {
            defaults.max_height
        } else {
            height
        },
        max_bytes: if bytes == 0 {
            defaults.max_bytes
        } else {
            usize::try_from(bytes).unwrap_or(defaults.max_bytes)
        },
        jpeg_quality: if quality == 0 {
            defaults.jpeg_quality
        } else {
            quality
        },
    }
}

/// 缩放选项（ref `image-resize-core.ts:5-12` 的 `ImageResizeOptions`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageResizeOptions {
    /// 最大宽度（像素），默认 2000。
    pub max_width: u32,
    /// 最大高度（像素），默认 2000。
    pub max_height: u32,
    /// base64 载荷的字节上限，默认 4.5 MB（低于 Anthropic 的 5 MB 限制）。
    pub max_bytes: usize,
    /// JPEG 编码质量，默认 80。
    pub jpeg_quality: u8,
}

impl Default for ImageResizeOptions {
    fn default() -> Self {
        Self {
            max_width: 2000,
            max_height: 2000,
            // ref `:19`：`4.5 * 1024 * 1024`（精确整数 4718592）。
            max_bytes: 4_718_592,
            jpeg_quality: 80,
        }
    }
}

/// 缩放结果（ref `image-resize-core.ts:14-23` 的 `ResizedImage`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResizedImage {
    /// base64 载荷。
    pub data: String,
    pub mime_type: String,
    pub original_width: u32,
    pub original_height: u32,
    pub width: u32,
    pub height: u32,
    pub was_resized: bool,
}

/// `processImage` 的结果（ref `image-process.ts:12-20`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessImageResult {
    Ok {
        data: String,
        mime_type: String,
        /// 追加到图片**之前**文本块里的提示（转换说明 / 尺寸映射说明）。
        hints: Vec<String>,
    },
    Err {
        message: String,
    },
}

/// 去掉 MIME 参数并小写（ref `image-process.ts:28-30` 的 `baseMimeType`）。
#[must_use]
pub fn base_mime_type(mime_type: &str) -> String {
    mime_type
        .split(';')
        .next()
        .unwrap_or(mime_type)
        .trim()
        .to_lowercase()
}

/// 只放行可以直接内联的四种格式（ref `normalizeSupportedImageMimeType`，`:32-45`）。
#[must_use]
pub fn normalize_supported_image_mime_type(mime_type: &str) -> Option<&'static str> {
    let base = base_mime_type(mime_type);
    match base.as_str() {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/gif" => Some("image/gif"),
        "image/webp" => Some("image/webp"),
        _other => None,
    }
}

/// 读大端/小端的 16 位整数（ref `exif-orientation.ts:9-14`）。
fn read16(bytes: &[u8], pos: usize, little_endian: bool) -> Option<u16> {
    let low = *bytes.get(pos)?;
    let high = *bytes.get(pos + 1)?;
    Some(if little_endian {
        u16::from(low) | (u16::from(high) << 8)
    } else {
        (u16::from(low) << 8) | u16::from(high)
    })
}

/// 读 32 位整数（ref `:16-20`）。
fn read32(bytes: &[u8], pos: usize, little_endian: bool) -> Option<u32> {
    let first = *bytes.get(pos)?;
    let second = *bytes.get(pos + 1)?;
    let third = *bytes.get(pos + 2)?;
    let fourth = *bytes.get(pos + 3)?;
    Some(if little_endian {
        u32::from(first)
            | (u32::from(second) << 8)
            | (u32::from(third) << 16)
            | (u32::from(fourth) << 24)
    } else {
        (u32::from(first) << 24)
            | (u32::from(second) << 16)
            | (u32::from(third) << 8)
            | u32::from(fourth)
    })
}

/// 从 TIFF 头读方向标签（ref `readOrientationFromTiff`，`:7-40`）；任何越界都退回 1。
fn read_orientation_from_tiff(bytes: &[u8], tiff_start: usize) -> u8 {
    let byte_order = bytes
        .get(tiff_start)
        .zip(bytes.get(tiff_start + 1))
        .map(|(first, second)| (u16::from(*first) << 8) | u16::from(*second));
    // 0x4949 = "II"（小端），0x4D4D = "MM"（大端）。
    let Some(byte_order) = byte_order else {
        return 1;
    };
    let little_endian = byte_order == 0x4949;
    let Some(ifd_offset) = read32(bytes, tiff_start + 4, little_endian) else {
        return 1;
    };
    let ifd_start = tiff_start.saturating_add(ifd_offset as usize);
    let Some(entry_count) = read16(bytes, ifd_start, little_endian) else {
        return 1;
    };
    for index in 0..entry_count {
        let entry_pos = ifd_start + 2 + usize::from(index) * 12;
        if entry_pos + 12 > bytes.len() {
            return 1;
        }
        if read16(bytes, entry_pos, little_endian) == Some(0x0112) {
            let value = read16(bytes, entry_pos + 8, little_endian).unwrap_or(1);
            return if (1..=8).contains(&value) {
                u8::try_from(value).unwrap_or(1)
            } else {
                1
            };
        }
    }
    1
}

/// `Exif\0\0` 前缀（ref `hasExifHeader`）。
fn has_exif_header(bytes: &[u8], start: usize) -> bool {
    bytes.get(start..start + 6) == Some(b"Exif\0\0")
}

/// JPEG 的 TIFF 起点（ref `findJpegTiffOffset`，`:42-66`）。
fn find_jpeg_tiff_offset(bytes: &[u8]) -> Option<usize> {
    let mut offset = 2_usize;
    while offset + 1 < bytes.len() {
        if bytes[offset] != 0xff {
            return None;
        }
        let marker = bytes[offset + 1];
        if marker == 0xff {
            offset += 1;
            continue;
        }
        if marker == 0xe1 {
            let segment_start = offset + 4;
            if segment_start + 6 > bytes.len() {
                return None;
            }
            if has_exif_header(bytes, segment_start) {
                return Some(segment_start + 6);
            }
        }
        let length = (u16::from(*bytes.get(offset + 2)?) << 8) | u16::from(*bytes.get(offset + 3)?);
        offset += 2 + usize::from(length);
    }
    None
}

/// WebP 的 TIFF 起点（ref `findWebpTiffOffset`，`:68-90`）。
fn find_webp_tiff_offset(bytes: &[u8]) -> Option<usize> {
    let mut offset = 12_usize;
    while offset + 8 <= bytes.len() {
        let chunk_id = bytes.get(offset..offset + 4)?;
        let chunk_size = i32::from_le_bytes([
            *bytes.get(offset + 4)?,
            *bytes.get(offset + 5)?,
            *bytes.get(offset + 6)?,
            *bytes.get(offset + 7)?,
        ]);
        let data_start = offset + 8;
        if chunk_id == b"EXIF" {
            let chunk_size = usize::try_from(chunk_size.max(0)).unwrap_or(0);
            if data_start + chunk_size > bytes.len() {
                return None;
            }
            // 部分 WebP 在 TIFF 头之前带 `Exif\0\0`。
            return Some(if chunk_size >= 6 && has_exif_header(bytes, data_start) {
                data_start + 6
            } else {
                data_start
            });
        }
        let chunk_size = usize::try_from(chunk_size.max(0)).unwrap_or(0);
        // RIFF 块按偶数长度对齐。
        offset = data_start + chunk_size + (chunk_size % 2);
    }
    None
}

/// 读 EXIF 方向（ref `getExifOrientation`，`:92-115`）；无法识别时 1。
#[must_use]
pub fn read_exif_orientation(bytes: &[u8]) -> u8 {
    let tiff_offset = if bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] == 0xd8 {
        find_jpeg_tiff_offset(bytes)
    } else if bytes.len() >= 12
        && bytes.get(0..4) == Some(b"RIFF")
        && bytes.get(8..12) == Some(b"WEBP")
    {
        find_webp_tiff_offset(bytes)
    } else {
        None
    };
    match tiff_offset {
        Some(offset) => read_orientation_from_tiff(bytes, offset),
        None => 1,
    }
}

/// 按方向矫正像素（ref `applyExifOrientation`，`:131-175`）。
#[must_use]
pub fn apply_exif_orientation(image: DynamicImage, orientation: u8) -> DynamicImage {
    match orientation {
        2 => image.fliph(),
        3 => image.rotate180(),
        4 => image.flipv(),
        // 5 = 主对角线镜像；7 = 副对角线镜像（标准 EXIF 定义，等价于
        // 上游 `rotate90(...)` + `fliph`）。
        5 => image.rotate90().fliph(),
        6 => image.rotate90(),
        7 => image.rotate270().fliph(),
        8 => image.rotate270(),
        // 1 与未识别的取值（含 > 8）都不动。
        ref _other => image,
    }
}

/// 解码 + 方向矫正。
fn decode_oriented(bytes: &[u8]) -> Option<DynamicImage> {
    let image = image::load_from_memory(bytes).ok()?;
    Some(apply_exif_orientation(image, read_exif_orientation(bytes)))
}

/// 编码成 PNG 字节。
fn encode_png(image: &DynamicImage) -> Option<Vec<u8>> {
    let mut buffer = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut buffer), ImageFormat::Png)
        .ok()?;
    Some(buffer)
}

/// 编码成 JPEG 字节（`image` crate 的 JPEG 编码器不接受带 alpha 的像素）。
fn encode_jpeg(image: &DynamicImage, quality: u8) -> Option<Vec<u8>> {
    let rgb: RgbImage = image.to_rgb8();
    let mut buffer = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buffer, quality);
    encoder.encode_image(&DynamicImage::ImageRgb8(rgb)).ok()?;
    Some(buffer)
}

/// 尺寸/字节双上限收缩（ref `resizeImageInProcess`，`image-resize-core.ts:52-171`）。
///
/// 策略完全照抄：先按 `maxWidth`/`maxHeight` 等比缩放，再对每个尺寸同时试
/// PNG 与若干 JPEG 质量，取第一个低于 `max_bytes` 的候选；都超限就乘 0.75
/// 继续缩，直到 1×1；仍超限返回 `None`（调用方据此判定"无法压到上限内"）。
#[must_use]
pub fn resize_image_in_process(
    input_bytes: &[u8],
    mime_type: &str,
    options: Option<ImageResizeOptions>,
) -> Option<ResizedImage> {
    let opts = options.unwrap_or_default();
    // ref `:54`：base64 后的字节数。
    let input_base64_size = input_bytes.len().div_ceil(3) * 4;

    let image = decode_oriented(input_bytes)?;
    let original_width = image.width();
    let original_height = image.height();
    let format = mime_type
        .split('/')
        .nth(1)
        .filter(|part| !part.is_empty())
        .unwrap_or("png");
    let resolved_mime_type = if mime_type.is_empty() {
        format!("image/{format}")
    } else {
        mime_type.to_string()
    };

    // 尺寸与编码大小都在限内 ⇒ 原样返回（不重编码，ref `:72-82`）。
    if original_width <= opts.max_width
        && original_height <= opts.max_height
        && input_base64_size < opts.max_bytes
    {
        return Some(ResizedImage {
            data: crate::tools::read::base64_encode(input_bytes),
            mime_type: resolved_mime_type,
            original_width,
            original_height,
            width: original_width,
            height: original_height,
            was_resized: false,
        });
    }

    // 初始目标尺寸（ref `:86-96`）。
    let mut target_width = original_width;
    let mut target_height = original_height;
    if target_width > opts.max_width {
        target_height = ((u64::from(target_height) * u64::from(opts.max_width))
            / u64::from(target_width)) as u32;
        target_width = opts.max_width;
    }
    if target_height > opts.max_height {
        target_width = ((u64::from(target_width) * u64::from(opts.max_height))
            / u64::from(target_height)) as u32;
        target_height = opts.max_height;
    }
    let target_width = target_width.max(1);
    let target_height = target_height.max(1);

    // ref `:122`：质量档位去重后按给定顺序尝试。
    let mut qualities: Vec<u8> = Vec::new();
    for quality in [opts.jpeg_quality, 85, 70, 55, 40] {
        if !qualities.contains(&quality) {
            qualities.push(quality);
        }
    }

    let mut current_width = target_width;
    let mut current_height = target_height;
    loop {
        let resized = image.resize_exact(
            current_width,
            current_height,
            image::imageops::FilterType::Lanczos3,
        );
        let mut candidates: Vec<(String, String)> = Vec::new();
        if let Some(png) = encode_png(&resized) {
            candidates.push((
                crate::tools::read::base64_encode(&png),
                "image/png".to_string(),
            ));
        }
        for quality in &qualities {
            if let Some(jpeg) = encode_jpeg(&resized, *quality) {
                candidates.push((
                    crate::tools::read::base64_encode(&jpeg),
                    "image/jpeg".to_string(),
                ));
            }
        }
        if let Some((data, mime_type)) = candidates
            .into_iter()
            .find(|(data, _mime_type)| data.len() < opts.max_bytes)
        {
            return Some(ResizedImage {
                data,
                mime_type,
                original_width,
                original_height,
                width: current_width,
                height: current_height,
                was_resized: true,
            });
        }

        if current_width == 1 && current_height == 1 {
            break;
        }
        let next_width = if current_width == 1 {
            1
        } else {
            (current_width * 3 / 4).max(1)
        };
        let next_height = if current_height == 1 {
            1
        } else {
            (current_height * 3 / 4).max(1)
        };
        if next_width == current_width && next_height == current_height {
            break;
        }
        current_width = next_width;
        current_height = next_height;
    }
    None
}

/// 尺寸说明（ref `formatDimensionNote`，`image-resize.ts:103-110`）：
/// 只在真正缩放时给出，方便模型把坐标映射回原图。
#[must_use]
pub fn format_dimension_note(result: &ResizedImage) -> Option<String> {
    if !result.was_resized {
        return None;
    }
    let scale = f64::from(result.original_width) / f64::from(result.width);
    Some(format!(
        "[Image: original {}x{}, displayed at {}x{}. Multiply coordinates by {scale:.2} to map to original image.]",
        result.original_width, result.original_height, result.width, result.height
    ))
}

/// 转换提示（ref `conversionHint`，`image-process.ts:61-64`）。
fn conversion_hint(from: Option<&str>, to: &str) -> Option<String> {
    let from = from?;
    if from == to {
        return None;
    }
    Some(format!("[Image converted from {from} to {to}.]"))
}

/// 归一化 + 按上限缩放（ref `processImage`，`image-process.ts:66-120`）。
#[must_use]
pub fn process_image(
    bytes: &[u8],
    mime_type: &str,
    auto_resize_images: bool,
    options: Option<ImageResizeOptions>,
) -> ProcessImageResult {
    // 格式归一：四种内联格式直接过；其余（bmp 等）转 PNG（ref `:47-59`）。
    let (normalized_bytes, normalized_mime_type, converted_from) =
        match normalize_supported_image_mime_type(mime_type) {
            Some(supported) => (bytes.to_vec(), supported.to_string(), None),
            None => {
                let Some(image) = decode_oriented(bytes) else {
                    return ProcessImageResult::Err {
                        message: "[Image omitted: could not be converted to a supported inline image format.]"
                            .to_string(),
                    };
                };
                let Some(png) = encode_png(&image) else {
                    return ProcessImageResult::Err {
                        message: "[Image omitted: could not be converted to a supported inline image format.]"
                            .to_string(),
                    };
                };
                (
                    png,
                    "image/png".to_string(),
                    Some(base_mime_type(mime_type)),
                )
            }
        };

    if auto_resize_images {
        let Some(resized) =
            resize_image_in_process(&normalized_bytes, &normalized_mime_type, options)
        else {
            return ProcessImageResult::Err {
                message: "[Image omitted: could not be resized below the inline image size limit.]"
                    .to_string(),
            };
        };
        let mut hints = Vec::new();
        if let Some(hint) = conversion_hint(converted_from.as_deref(), &resized.mime_type) {
            hints.push(hint);
        }
        if let Some(note) = format_dimension_note(&resized) {
            hints.push(note);
        }
        return ProcessImageResult::Ok {
            data: resized.data,
            mime_type: resized.mime_type,
            hints,
        };
    }

    let mut hints = Vec::new();
    if let Some(hint) = conversion_hint(converted_from.as_deref(), &normalized_mime_type) {
        hints.push(hint);
    }
    ProcessImageResult::Ok {
        data: crate::tools::read::base64_encode(&normalized_bytes),
        mime_type: normalized_mime_type,
        hints,
    }
}

/// 转成 PNG 的 base64（ref `utils/image-convert.ts:29-46` 的 `convertToPng`）。
///
/// Kitty 协议只接受 PNG（`f=100`），终端展示前必须转换；已经是 PNG 的原样返回。
/// 转换失败返回 `None`（调用方据此**跳过**这张图，与 ref 的行为一致）。
#[must_use]
pub fn convert_to_png_base64(data: &str, mime_type: &str) -> Option<String> {
    if base_mime_type(mime_type) == "image/png" {
        return Some(data.to_string());
    }
    let bytes = decode_base64(data)?;
    let image = decode_oriented(&bytes)?;
    let png = encode_png(&image)?;
    Some(crate::tools::read::base64_encode(&png))
}

/// 工具结果图片归一（ref `normalizeToolResultImages`，`tool-result-images.ts:24-67`）。
///
/// 与上游一致的两处细节：
/// - **失败保留原块**（工具已经产出了这张图，删掉等于吞掉工具输出）；
/// - 只有数据/MIME 真变了或产生了提示才替换，否则返回 `changed = false`，
///   调用方据此跳过重写历史。
#[must_use]
pub fn normalize_tool_result_images(
    content: &[pi_ai::message::ToolResultContent],
    auto_resize_images: bool,
    options: Option<ImageResizeOptions>,
) -> (Vec<pi_ai::message::ToolResultContent>, bool) {
    if !content
        .iter()
        .any(|block| matches!(block, pi_ai::message::ToolResultContent::Image { .. }))
    {
        return (content.to_vec(), false);
    }

    let mut normalized: Vec<pi_ai::message::ToolResultContent> = Vec::with_capacity(content.len());
    let mut changed = false;
    for block in content {
        let pi_ai::message::ToolResultContent::Image {
            data, mime_type, ..
        } = block
        else {
            normalized.push(block.clone());
            continue;
        };
        let Some(bytes) = crate::image_process::decode_base64(data) else {
            normalized.push(block.clone());
            continue;
        };
        match process_image(&bytes, mime_type, auto_resize_images, options) {
            ProcessImageResult::Err { .. } => normalized.push(block.clone()),
            ProcessImageResult::Ok {
                data: processed_data,
                mime_type: processed_mime,
                hints,
            } => {
                if processed_data == *data && processed_mime == *mime_type && hints.is_empty() {
                    normalized.push(block.clone());
                    continue;
                }
                normalized.push(pi_ai::message::ToolResultContent::Image {
                    data: processed_data.clone(),
                    mime_type: processed_mime.clone(),
                    extra: block_extra(block),
                });
                if !hints.is_empty() {
                    normalized.push(pi_ai::message::ToolResultContent::Text {
                        text: hints.join("\n"),
                        extra: serde_json::Map::new(),
                    });
                }
                changed = true;
            }
        }
    }
    if changed {
        (normalized, true)
    } else {
        (content.to_vec(), false)
    }
}

/// 原块的 `extra`（保留上游扩展塞进来的字段）。
fn block_extra(
    block: &pi_ai::message::ToolResultContent,
) -> serde_json::Map<String, serde_json::Value> {
    match block {
        pi_ai::message::ToolResultContent::Image { extra, .. } => extra.clone(),
        _other => serde_json::Map::new(),
    }
}

/// 标准 base64 解码（失败返回 `None`）。
#[must_use]
pub fn decode_base64(input: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut lookup = [255_u8; 256];
    for (index, byte) in ALPHABET.iter().enumerate() {
        lookup[usize::from(*byte)] = u8::try_from(index).unwrap_or(0);
    }
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    let mut accumulator: u32 = 0;
    let mut bits: u32 = 0;
    for byte in input.bytes() {
        match byte {
            b'=' => break,
            b'\n' | b'\r' | b' ' | b'\t' => continue,
            other => {
                let value = lookup[usize::from(other)];
                if value == 255 {
                    return None;
                }
                accumulator = (accumulator << 6) | u32::from(value);
                bits += 6;
                if bits >= 8 {
                    bits -= 8;
                    out.push(u8::try_from((accumulator >> bits) & 0xff).ok()?);
                }
            }
        }
    }
    Some(out)
}
