//! F318：`settings.retry` 的解析与退避算术（ref `settings-manager.ts:930-970` +
//! `retry.ts:113-117`）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use pi_cli::settings::{parse, RetrySettings};

#[test]
fn defaults_match_the_typescript_settings() {
    let settings = parse("{}").expect("空 settings 可解析");
    let retry = settings.retry_settings();
    assert!(retry.enabled, "默认启用（ref `getRetryEnabled` ?? true）");
    assert_eq!(retry.max_retries, 3);
    assert_eq!(retry.base_delay_ms, 2000);
    assert_eq!(retry.max_agent_delay_ms, 60_000);
}

#[test]
fn overrides_are_read_from_the_retry_block() {
    let settings = parse(
        r#"{"retry":{"enabled":false,"maxRetries":5,"baseDelayMs":100,"maxAgentDelayMs":250}}"#,
    )
    .expect("可解析");
    let retry = settings.retry_settings();
    assert!(!retry.enabled);
    assert_eq!(retry.max_retries, 5);
    assert_eq!(retry.base_delay_ms, 100);
    assert_eq!(retry.max_agent_delay_ms, 250);
}

#[test]
fn delay_doubles_per_attempt_and_saturates_at_the_cap() {
    let retry = RetrySettings::default();
    assert_eq!(retry.delay_ms(1), 2000);
    assert_eq!(retry.delay_ms(2), 4000);
    assert_eq!(retry.delay_ms(3), 8000);
    // 上限封顶（ref `Math.min(delay, maxAgentDelayMs ?? 60000)`）。
    assert_eq!(retry.delay_ms(10), 60_000);
    // attempt=0 不能下溢（第一项 2^0）。
    assert_eq!(retry.delay_ms(0), 2000);

    let capped = RetrySettings {
        base_delay_ms: 100,
        max_agent_delay_ms: 150,
        ..RetrySettings::default()
    };
    assert_eq!(capped.delay_ms(1), 100);
    assert_eq!(capped.delay_ms(2), 150);
}
