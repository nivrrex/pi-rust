//! F255：`usage.cost` 的整数值按 TS `JSON.stringify` 输出为整数，不能带 `.0`。
//!
//! 实测：pi-rs 会话文件写 `"cost":{"input":0.0,…}`，上游 golden/S01 写 `"input":0`。
//! 这是逐字节差异，来自 serde_json 的 f64 往返表示，不是精度问题。

use pi_ai::{Cost, Usage};

fn cost_text(value: f64) -> String {
    let usage = Usage {
        cost: Cost {
            input: value,
            output: value,
            cache_read: value,
            cache_write: value,
            total: value,
        },
        ..Usage::default()
    };
    serde_json::to_string(&usage).expect("usage 可序列化")
}

fn cost_field(value: f64) -> String {
    let text = cost_text(value);
    let start =
        text.find(r#""cost":{"input":"#).expect("有 cost.input") + r#""cost":{"input":"#.len();
    let rest = &text[start..];
    rest[..rest.find(',').expect("有逗号")].to_string()
}

#[test]
fn integral_cost_values_are_emitted_as_integers() {
    assert_eq!(
        cost_text(0.0),
        r#"{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"totalTokens":0,"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}}"#
    );
}

#[test]
fn fractional_cost_values_keep_their_fraction() {
    assert_eq!(cost_field(0.5), "0.5");
    assert_eq!(cost_field(0.00001), "0.00001");
    assert_eq!(cost_field(0.000001), "0.000001");
    assert_eq!(cost_field(0.0000001), "1e-7");
    assert_eq!(cost_field(1e21), "1e+21");
}

#[test]
fn non_integral_precise_costs_use_ecmascript_number_format() {
    // golden/S01 的真实费率结果：TS `JSON.stringify` 输出小数，不是 `9.999999999999999e-6`。
    assert_eq!(
        cost_field(0.000009999999999999999),
        "0.000009999999999999999"
    );
    assert_eq!(cost_field(0.000004), "0.000004");
}
