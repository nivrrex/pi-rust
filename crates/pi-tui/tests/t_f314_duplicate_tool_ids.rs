//! F314：同一个 `toolCallId` 在历史里出现多次时，**每一行**都要拿到扩展的折叠行。
//!
//! 真机现象（`-c` 回放大会话）：`pi-ai-summary` 只折叠了大部分工具行，
//! 有 14 行整段展开——数量正好等于历史里"重复出现"的 toolCallId 个数。
//! 根因是回填按 `id → 单个下标` 建表：重试产生的第二份同 id 行永远拿不到折叠行，
//! 于是按原生渲染（展开）。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use pi_tui::{apply, TranscriptItem, TuiEvent, TuiState};

fn tool_call(id: &str, name: &str) -> TranscriptItem {
    TranscriptItem::ToolCall {
        id: id.to_string(),
        name: name.to_string(),
        summary: String::new(),
        output: Some("out".to_string()),
        is_error: false,
        args_json: Some("{\"command\":\"echo hi\"}".to_string()),
        result_payload: None,
        render_lines: None,
        result_render_lines: None,
        collapsed_row: None,
        tool_known: Some(true),
        started_at: None,
        took: None,
    }
}

/// 两条同 id 的工具行 ⇒ 一次批量回填要给**两行**都写上折叠行。
#[test]
fn duplicate_tool_ids_all_receive_the_collapsed_row() {
    let mut state = TuiState::new("v0.87.1", "/tmp", "");
    state.transcript.push(tool_call("dup-1", "bash"));
    state.transcript.push(tool_call("dup-1", "bash"));
    state.transcript.push(tool_call("solo", "read"));

    let _ = apply(
        &mut state,
        TuiEvent::ToolRowsRendered {
            rows: vec![
                (
                    "dup-1".to_string(),
                    Some(vec!["✓ bash echo hi".to_string()]),
                ),
                ("solo".to_string(), Some(vec!["✓ read x".to_string()])),
            ],
            failed: Vec::new(),
        },
    );

    let collapsed: Vec<Option<Vec<String>>> = state
        .transcript
        .iter()
        .filter_map(|item| match item {
            TranscriptItem::ToolCall { collapsed_row, .. } => Some(collapsed_row.clone()),
            _other => None,
        })
        .collect();
    assert_eq!(collapsed.len(), 3);
    assert_eq!(
        collapsed[0].as_deref(),
        Some(&["✓ bash echo hi".to_string()][..]),
        "第一份同 id 行应有折叠行"
    );
    assert_eq!(
        collapsed[1].as_deref(),
        Some(&["✓ bash echo hi".to_string()][..]),
        "第二份同 id 行（重试写回的那份）同样要有折叠行"
    );
    assert!(collapsed[2].is_some(), "另一条普通行也应回填");
}
