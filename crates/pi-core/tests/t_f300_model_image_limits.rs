//! F300：模型级 `inputLimits.images.resize` 与非视觉模型的省略提示。
//!
//! 参照 ref `image-process.ts:42` / `read.ts:59-64,117`：
//! - 缩放档位按模型覆盖（逐字段压过默认值）；
//! - 只有**明确知道**模型不接受图片时，`read` 才追加省略提示。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::sync::Mutex;

use pi_core::image_process::{
    model_supports_images, resize_options, set_model_image_resize, set_model_supports_images,
    ImageResizeOptions, ModelResizeOverride,
};
use pi_core::tools::read::ReadTool;
use pi_core::tools::tool::{Tool, ToolContext};
use serde_json::json;

/// 这些开关是进程级的；两个同步测试串行，避免互相覆盖
/// （`read` 那条是 async，测试进程本身独立，不共享这里的锁）。
static SERIAL: Mutex<()> = Mutex::new(());

fn ctx(dir: &std::path::Path) -> ToolContext {
    ToolContext {
        cwd: dir.to_path_buf(),
        ..ToolContext::default()
    }
}

#[test]
fn resize_options_are_overridden_field_by_field() {
    let _guard = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
    set_model_image_resize(None);
    let defaults = resize_options();
    assert_eq!(defaults.max_width, 2000);
    assert_eq!(defaults.max_height, 2000);
    assert_eq!(defaults.max_bytes, 4_718_592);
    assert_eq!(defaults.jpeg_quality, 80);

    // 只覆盖 maxWidth 与质量，其余沿用默认。
    set_model_image_resize(Some(ModelResizeOverride {
        max_width: Some(1024),
        jpeg_quality: Some(70),
        ..ModelResizeOverride::default()
    }));
    let overridden = resize_options();
    assert_eq!(overridden.max_width, 1024);
    assert_eq!(overridden.max_height, 2000, "未声明的字段沿用默认值");
    assert_eq!(overridden.jpeg_quality, 70);
    assert_eq!(overridden.max_bytes, defaults.max_bytes);

    set_model_image_resize(None);
    assert_eq!(resize_options(), ImageResizeOptions::default());
}

#[test]
fn supports_images_state_round_trips() {
    let _guard = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
    set_model_supports_images(None);
    assert_eq!(model_supports_images(), None, "未知状态");
    set_model_supports_images(Some(false));
    assert_eq!(model_supports_images(), Some(false));
    set_model_supports_images(Some(true));
    assert_eq!(model_supports_images(), Some(true));
    set_model_supports_images(None);
}

/// 非视觉模型：`read` 的文本块末尾追加 ref 的省略提示。
#[tokio::test]
async fn non_vision_model_gets_the_omitted_note() {
    let dir = tempfile::tempdir().expect("临时目录");
    let png = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/pic-1x1.png"),
    )
    .expect("读夹具");
    std::fs::write(dir.path().join("pic.png"), png).expect("写图片");

    set_model_supports_images(Some(false));
    set_model_image_resize(None);
    let result = ReadTool
        .invoke(
            json!({"path": "pic.png"}),
            &ctx(dir.path()),
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;
    let pi_core::tools::tool::ToolResultBlock::Text { text } = &result.content[0] else {
        panic!("首个块应是文本");
    };
    assert!(
        text.contains(
            "[Current model does not support images. The image will be omitted from this request.]"
        ),
        "非视觉模型应给出省略提示：{text}"
    );

    // 视觉模型：没有这条提示。
    set_model_supports_images(Some(true));
    let result = ReadTool
        .invoke(
            json!({"path": "pic.png"}),
            &ctx(dir.path()),
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;
    let pi_core::tools::tool::ToolResultBlock::Text { text } = &result.content[0] else {
        panic!("首个块应是文本");
    };
    assert!(
        !text.contains("does not support images"),
        "视觉模型不应有省略提示：{text}"
    );
    set_model_supports_images(None);
}
