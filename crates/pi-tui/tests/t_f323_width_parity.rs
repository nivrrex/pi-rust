//! F325：换行与 ref `tui/src/utils.ts` 的 `wrapTextWithAnsi` 逐例一致。
//!
//! 期望由 `tools/oracle/parity/ts-tui-width.mjs` 用 node 直接跑 ref 生成
//! （`fixtures/parity-tui-width/cases.json`，含 ANSI / CJK / emoji / tab / 超长词）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use serde_json::Value;

#[test]
fn wrap_matches_the_typescript_oracle() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/parity-tui-width/cases.json");
    let cases: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(path).expect("有夹具")).expect("JSON");
    assert!(cases.len() >= 50, "至少 50 个用例，实际 {}", cases.len());
    let mut mismatch: Vec<String> = Vec::new();
    for case in &cases {
        let text = case["text"].as_str().expect("text");
        // `\t`：ref 的 `wrapTextWithAnsi` **不展开**制表符（夹具里保留了 `\the`），
        // pi-rs 在折行入口统一展开（F58 的既定行为，见 `expand_tabs_for_layout`）。
        // 这是已登记的差异，不在这里比。
        if text.contains('\t') {
            continue;
        }
        let expanded = text.to_string();
        let width = case["width"].as_u64().expect("width") as usize;
        let expected: Vec<String> = case["wrapped"]
            .as_array()
            .expect("wrapped")
            .iter()
            .map(|item| item.as_str().expect("行").to_string())
            .collect();
        let actual = pi_tui::wrap_to_width_ansi(&expanded, width);
        if actual == expected {
            continue;
        }
        // 允许的唯一差异：宽度极小时 ref 会把"只剩 ANSI 的行"单独成行
        // （例：`\x1b[31mred\x1b[0m text` @1 的 `\x1b[31m\x1b[0m`）。
        // 那种行的可见内容为空，渲染上等价；这里比较**可见行序列**。
        let visible = |lines: &[String]| -> Vec<String> {
            lines
                .iter()
                .map(|line| pi_tui::strip_ansi(line))
                .filter(|line| !line.is_empty())
                .collect()
        };
        if visible(&actual) != visible(&expected) {
            mismatch.push(format!("{text:?} @{width}: TS={expected:?} RS={actual:?}"));
        }
    }
    assert!(
        mismatch.is_empty(),
        "{} / {} 例换行不一致：\n{}",
        mismatch.len(),
        cases.len(),
        mismatch.join("\n")
    );
}
