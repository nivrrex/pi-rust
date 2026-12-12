//! F297：Kitty 终端只接受 PNG（ref `tool-execution.ts:389-398` + `image-convert.ts:29-46`）。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use pi_core::image_process::{base_mime_type, convert_to_png_base64};
use pi_core::tools::read::base64_encode;

fn read_fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/images")
            .join(name),
    )
    .expect("读夹具")
}

#[test]
fn jpeg_is_converted_to_png_bytes() {
    let jpeg = read_fixture("pic-4x2.jpg");
    let converted = convert_to_png_base64(&base64_encode(&jpeg), "image/jpeg").expect("应能转换");
    let bytes = pi_core::image_process::decode_base64(&converted).expect("合法 base64");
    assert_eq!(
        bytes.get(..8),
        Some(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a][..]),
        "转换结果必须是 PNG 魔数"
    );
    // 尺寸保持 4×2（只换封装，不缩放）。
    let decoded = image::load_from_memory(&bytes).expect("PNG 可解码");
    assert_eq!((decoded.width(), decoded.height()), (4, 2));
}

#[test]
fn png_is_returned_unchanged() {
    let png = read_fixture("pic-1x1.png");
    let data = base64_encode(&png);
    assert_eq!(convert_to_png_base64(&data, "image/png"), Some(data));
    // 带参数的 MIME 也认（`image/png; charset=x`）。
    assert_eq!(base_mime_type("image/png; charset=x"), "image/png");
}

#[test]
fn undecodable_data_returns_none() {
    assert_eq!(
        convert_to_png_base64("!!!not-base64!!!", "image/jpeg"),
        None
    );
    assert_eq!(
        convert_to_png_base64(&base64_encode(b"not an image"), "image/jpeg"),
        None
    );
}
