//! F368：`terminal.clearOnShrink` 解析（ref `settings-manager.ts:1235-1241`：
//! 设置优先、其次 `PI_CLEAR_ON_SHRINK === "1"`、默认 false）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "测试代码允许直接 unwrap/expect/panic"
)]

use pi_cli::settings::parse;

/// 设置里写 `true` / `false` 都能读出来（`null`/缺省 = 未设置，交给环境变量兜底）。
#[test]
fn terminal_clear_on_shrink_is_parsed_from_settings() {
    let enabled = parse(r#"{"terminal":{"clearOnShrink":true}}"#).expect("解析失败");
    assert_eq!(
        enabled
            .terminal
            .and_then(|terminal| terminal.clear_on_shrink),
        Some(true)
    );
    let disabled = parse(r#"{"terminal":{"clearOnShrink":false}}"#).expect("解析失败");
    assert_eq!(
        disabled
            .terminal
            .and_then(|terminal| terminal.clear_on_shrink),
        Some(false)
    );
    let absent = parse(r#"{"terminal":{}}"#).expect("解析失败");
    assert_eq!(
        absent
            .terminal
            .and_then(|terminal| terminal.clear_on_shrink),
        None
    );
}
