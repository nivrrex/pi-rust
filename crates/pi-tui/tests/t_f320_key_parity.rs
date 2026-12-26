//! F320：键名解析与 ref `tui/src/keys.ts` 的 `parseKey` 一致。
//!
//! 期望由 `tools/oracle/parity/ts-keys.mjs` 用 node 直接跑 ref 的 TS 生成
//! （`fixtures/parity-keys/cases.json`），覆盖 legacy 序列、CSI 修饰键、kitty CSI-u
//! 与 modifyOtherKeys 形态。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use serde_json::Value;

fn cases() -> Vec<Value> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/parity-keys/cases.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("有夹具")).expect("JSON")
}

#[test]
fn parse_key_matches_the_typescript_oracle() {
    let all = cases();
    assert!(all.len() >= 100, "夹具数量应 >= 100，实际 {}", all.len());
    let mut mismatched: Vec<String> = Vec::new();
    for case in &all {
        let data = case["data"].as_str().expect("data");
        let kitty = case["kitty"].as_bool().expect("kitty");
        let expected = case["key"].as_str().map(str::to_string);
        let actual = pi_tui::input::parse_key(data, kitty);
        if actual != expected {
            mismatched.push(format!(
                "data={:?} kitty={kitty}: TS={expected:?} RS={actual:?}",
                data
            ));
        }
    }
    assert!(
        mismatched.is_empty(),
        "{} / {} 个键名解析不一致：\n{}",
        mismatched.len(),
        all.len(),
        mismatched.join("\n")
    );
}
