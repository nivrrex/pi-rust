//! F295：图片归一化（移植 ref `utils/image-process.ts` / `image-resize-core.ts` /
//! `exif-orientation.ts` / `tool-result-images.ts`）。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::io::Cursor;

use image::{DynamicImage, ImageFormat, RgbImage};
use pi_core::image_process::{
    apply_exif_orientation, format_dimension_note, normalize_tool_result_images, process_image,
    read_exif_orientation, resize_image_in_process, ImageResizeOptions, ProcessImageResult,
};

/// 确定性伪随机噪声（用来把 PNG 压不进字节上限，逼出收缩循环）。
fn noise_image(width: u32, height: u32) -> DynamicImage {
    let mut state: u32 = 0x1234_5678;
    let mut buffer = RgbImage::new(width, height);
    for pixel in buffer.pixels_mut() {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        *pixel = image::Rgb([
            u8::try_from(state & 0xff).unwrap(),
            u8::try_from((state >> 8) & 0xff).unwrap(),
            u8::try_from((state >> 16) & 0xff).unwrap(),
        ]);
    }
    DynamicImage::ImageRgb8(buffer)
}

fn encode(image: &DynamicImage, format: ImageFormat) -> Vec<u8> {
    let mut buffer = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut buffer), format)
        .unwrap();
    buffer
}

/// 在 JPEG 的 SOI 之后插入 EXIF APP1（只放方向标签）。
fn jpeg_with_orientation(jpeg: &[u8], orientation: u16) -> Vec<u8> {
    // TIFF 小端：`II` + 42 + IFD 偏移 8；IFD 一个条目 `0x0112`（SHORT，值 = orientation）。
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42_u16.to_le_bytes());
    tiff.extend_from_slice(&8_u32.to_le_bytes());
    tiff.extend_from_slice(&1_u16.to_le_bytes());
    tiff.extend_from_slice(&0x0112_u16.to_le_bytes());
    tiff.extend_from_slice(&3_u16.to_le_bytes());
    tiff.extend_from_slice(&1_u32.to_le_bytes());
    tiff.extend_from_slice(&orientation.to_le_bytes());
    tiff.extend_from_slice(&0_u16.to_le_bytes());
    tiff.extend_from_slice(&0_u32.to_le_bytes());

    let mut payload = b"Exif\0\0".to_vec();
    payload.extend_from_slice(&tiff);
    let length = u16::try_from(payload.len() + 2).unwrap();

    let mut out = Vec::new();
    out.extend_from_slice(&jpeg[..2]); // SOI
    out.extend_from_slice(&[0xff, 0xe1]);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}

#[test]
fn small_png_is_passed_through_unchanged() {
    let png = encode(&noise_image(40, 30), ImageFormat::Png);
    let result = resize_image_in_process(&png, "image/png", None).expect("应成功");
    assert!(!result.was_resized, "尺寸与字节都在限内 ⇒ 不缩放");
    assert_eq!((result.width, result.height), (40, 30));
    assert_eq!((result.original_width, result.original_height), (40, 30));
    assert_eq!(result.mime_type, "image/png");
    assert!(
        format_dimension_note(&result).is_none(),
        "没缩放就不该给尺寸映射说明"
    );
}

#[test]
fn oversized_width_is_scaled_to_the_default_limit() {
    let png = encode(&noise_image(3000, 100), ImageFormat::Png);
    let result = resize_image_in_process(&png, "image/png", None).expect("应成功");
    assert!(result.was_resized);
    assert_eq!(result.original_width, 3000);
    assert_eq!(result.width, 2000, "按默认 maxWidth=2000 等比缩放");
    // 2000 * 100 / 3000 = 66.67 → 66（整数除法，与 ref 的 Math.round 差 ±1）。
    assert!(
        (65..=67).contains(&result.height),
        "高度应等比缩放：{}",
        result.height
    );
    let note = format_dimension_note(&result).expect("缩放后应有尺寸说明");
    assert!(note.starts_with("[Image: original 3000x100, displayed at 2000x"));
    assert!(note.ends_with("to map to original image.]"));
}

#[test]
fn byte_limit_forces_progressive_shrinking() {
    let png = encode(&noise_image(400, 400), ImageFormat::Png);
    let options = ImageResizeOptions {
        max_width: 400,
        max_height: 400,
        // 小到只有极小的图才放得下，逼出 0.75 收缩循环。
        max_bytes: 4096,
        jpeg_quality: 80,
    };
    let result = resize_image_in_process(&png, "image/png", Some(options)).expect("应能压到上限内");
    assert!(result.was_resized);
    assert!(
        result.data.len() < options.max_bytes,
        "结果必须低于字节上限：{}",
        result.data.len()
    );
    assert!(
        result.width < 400 || result.height < 400,
        "尺寸必须被缩小：{}x{}",
        result.width,
        result.height
    );
}

#[test]
fn unsupported_mime_is_converted_to_png_with_a_hint() {
    let bmp = encode(&noise_image(20, 20), ImageFormat::Bmp);
    match process_image(&bmp, "image/bmp", true, None) {
        ProcessImageResult::Ok {
            mime_type, hints, ..
        } => {
            assert_eq!(mime_type, "image/png", "不支持的内联格式要转 PNG");
            assert!(
                hints
                    .iter()
                    .any(|hint| hint == "[Image converted from image/bmp to image/png.]"),
                "应带转换说明：{hints:?}"
            );
        }
        ProcessImageResult::Err { message } => panic!("bmp 应能转换：{message}"),
    }
}

#[test]
fn undecodable_bytes_report_the_conversion_failure_message() {
    match process_image(b"not an image", "image/bmp", true, None) {
        ProcessImageResult::Err { message } => assert_eq!(
            message,
            "[Image omitted: could not be converted to a supported inline image format.]"
        ),
        ProcessImageResult::Ok { .. } => panic!("非图片字节不应成功"),
    }
}

#[test]
fn exif_orientation_is_read_and_applied() {
    let jpeg = encode(&noise_image(8, 4), ImageFormat::Jpeg);
    assert_eq!(read_exif_orientation(&jpeg), 1, "无 EXIF ⇒ 方向 1");
    let oriented = jpeg_with_orientation(&jpeg, 6);
    assert_eq!(read_exif_orientation(&oriented), 6, "应读到方向 6");

    // 方向 6 = 顺时针 90°：宽高互换。
    let image = image::load_from_memory(&oriented).unwrap();
    let rotated = apply_exif_orientation(image, 6);
    assert_eq!((rotated.width(), rotated.height()), (4, 8));
    // 方向 3 = 180°，尺寸不变。
    let image = image::load_from_memory(&jpeg).unwrap();
    let flipped = apply_exif_orientation(image, 3);
    assert_eq!((flipped.width(), flipped.height()), (8, 4));
}

#[test]
fn tool_result_images_are_normalized_and_hints_are_appended() {
    // 1×1 PNG（fixtures 同款），不会触发缩放 ⇒ 原样保留、不改历史。
    let base64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let content = vec![
        pi_ai::message::ToolResultContent::Image {
            data: base64.to_string(),
            mime_type: "image/png".to_string(),
            extra: serde_json::Map::new(),
        },
        pi_ai::message::ToolResultContent::Text {
            text: "说明".to_string(),
            extra: serde_json::Map::new(),
        },
    ];
    let (normalized, changed) = normalize_tool_result_images(&content, true, None);
    assert!(!changed, "不需要改写的图片不应触发历史重写");
    assert_eq!(normalized.len(), 2);
}

#[test]
fn oversized_tool_result_image_is_replaced_with_a_dimension_note() {
    let png = encode(&noise_image(64, 32), ImageFormat::Png);
    let data = pi_core::tools::read::base64_encode(&png);
    let content = vec![pi_ai::message::ToolResultContent::Image {
        data: data.clone(),
        mime_type: "image/png".to_string(),
        extra: serde_json::Map::new(),
    }];
    let options = ImageResizeOptions {
        max_width: 16,
        max_height: 16,
        ..ImageResizeOptions::default()
    };
    let (normalized, changed) = normalize_tool_result_images(&content, true, Some(options));
    assert!(changed, "被缩放的图片必须触发历史重写");
    assert_eq!(normalized.len(), 2, "图片块后应追加提示文本块");
    let pi_ai::message::ToolResultContent::Image { data: new_data, .. } = &normalized[0] else {
        panic!("首个块应是图片");
    };
    assert_ne!(*new_data, data);
    let pi_ai::message::ToolResultContent::Text { text, .. } = &normalized[1] else {
        panic!("第二个块应是提示文本");
    };
    assert!(text.contains("original 64x32"), "提示应含原始尺寸：{text}");
}

#[test]
fn undecodable_tool_result_image_is_kept_as_is() {
    let content = vec![pi_ai::message::ToolResultContent::Image {
        data: "!!!not-base64!!!".to_string(),
        mime_type: "image/png".to_string(),
        extra: serde_json::Map::new(),
    }];
    let (normalized, changed) = normalize_tool_result_images(&content, true, None);
    assert!(!changed, "解码失败的图片必须原样保留（不吞工具输出）");
    assert_eq!(normalized.len(), 1);
}
