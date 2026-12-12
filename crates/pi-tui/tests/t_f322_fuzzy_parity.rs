//! F322：模糊匹配分值与 ref `tui/src/fuzzy.ts` 一致。
//!
//! 期望由 `tools/oracle/parity/ts-tui-text.mjs` 用 node 直接跑 ref 生成。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use serde_json::Value;

#[test]
fn fuzzy_scores_match_the_typescript_oracle() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/parity-tui-text/cases.json");
    let cases: Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("有夹具")).expect("JSON");
    let list = cases["fuzzy"].as_array().expect("fuzzy 数组");
    assert!(list.len() >= 10, "至少 10 个用例");
    let mut mismatched: Vec<String> = Vec::new();
    for case in list {
        let query = case["query"].as_str().expect("query");
        let text = case["text"].as_str().expect("text");
        let expected = &case["result"];
        let actual = pi_tui::fuzzy::fuzzy_match(query, text);
        let expected_matches = expected["matches"].as_bool().expect("matches");
        let expected_score = expected["score"].as_f64().expect("score");
        let close = (actual.score - expected_score).abs() < 0.000_1;
        if actual.matches != expected_matches || (actual.matches && !close) {
            mismatched.push(format!(
                "query={query:?} text={text:?}: TS=({expected_matches},{expected_score}) RS=({},{})",
                actual.matches, actual.score
            ));
        }
    }
    assert!(
        mismatched.is_empty(),
        "{} / {} 个模糊匹配用例不一致：\n{}",
        mismatched.len(),
        list.len(),
        mismatched.join("\n")
    );
}
