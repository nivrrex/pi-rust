//! F300：`models.json` 的 `inputLimits.images.resize` 要能解析到 `ResolvedModel`。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use pi_ai::config::ModelsConfig;

#[test]
fn input_limits_are_parsed_and_resolved() {
    let config: ModelsConfig = serde_json::from_str(
        r#"{
            "providers": {
                "p": {
                    "baseUrl": "http://localhost/v1",
                    "api": "openai-completions",
                    "models": [{
                        "id": "m",
                        "input": ["text", "image"],
                        "inputLimits": {
                            "maxRequestBytes": 1048576,
                            "images": {
                                "resize": {
                                    "maxWidth": 1024,
                                    "maxHeight": 768,
                                    "maxBytes": 2097152,
                                    "jpegQuality": 70
                                },
                                "maxPerMessage": 4,
                                "maxPerRequest": 12
                            }
                        }
                    }]
                }
            }
        }"#,
    )
    .expect("应能解析");

    let resolved = config.resolve("p", "m").expect("应能解析出模型");
    let limits = resolved.input_limits.expect("inputLimits 应被保留");
    assert_eq!(limits.max_request_bytes, Some(1_048_576));
    let images = limits.images.expect("images 段");
    assert_eq!(images.max_per_message, Some(4));
    assert_eq!(images.max_per_request, Some(12));
    let resize = images.resize.expect("resize 段");
    assert_eq!(resize.max_width, Some(1024));
    assert_eq!(resize.max_height, Some(768));
    assert_eq!(resize.max_bytes, Some(2_097_152));
    assert_eq!(resize.jpeg_quality, Some(70));
}

#[test]
fn missing_input_limits_stay_none() {
    let config: ModelsConfig = serde_json::from_str(
        r#"{"providers":{"p":{"baseUrl":"http://localhost/v1","api":"openai-completions",
            "models":[{"id":"m"}]}}}"#,
    )
    .expect("应能解析");
    let resolved = config.resolve("p", "m").expect("模型");
    assert!(resolved.input_limits.is_none());
}
