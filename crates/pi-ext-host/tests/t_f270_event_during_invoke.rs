//! F270：长工具调用期间 `ext.event` 不能被 actor 队列堵到 2s 超时。
//!
//! 修前：`Cmd::Invoke` 在 actor 线程 `block_on`，`Cmd::Emit` 只能排队；
//! 主程序 2s 超时后报 `timeout waiting for host actor`，事件永久丢失。
//! 修后：actor 忙时事件走 `Wire::call_direct` 并发通道。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::path::PathBuf;
use std::time::Duration;

use pi_ext_host::{HostHandle, HostOptions};
use serde_json::json;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn node_path() -> Option<PathBuf> {
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

#[test]
fn event_is_delivered_while_long_invoke_is_in_flight() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let host = HostHandle::start(HostOptions {
        node,
        runner: repo_root().join("tools/ext-host/runner.mjs"),
        extensions: vec![repo_root().join("tools/ext-host/fixtures/event_during_invoke-ext.mjs")],
        cwd: repo_root(),
        env: Vec::new(),
        log_path: None,
        log_sink: None,
    })
    .expect("宿主应能启动");
    host.set_ctx(json!({"cwd": repo_root().display().to_string(), "mode": "tui", "hasUI": true}));

    let invoker = {
        let host = host.clone();
        std::thread::spawn(move || host.invoke("ext_wait", json!({}), Duration::from_secs(10)))
    };
    std::thread::sleep(Duration::from_millis(200));
    host.emit(
        "message_end",
        json!({"type": "message_end", "message": {"role": "assistant", "content": []}}),
        Duration::from_secs(1),
    )
    .expect("长工具期间 message_end 应成功，而不是 actor 超时");
    let rewritten = host
        .emit_value(
            "tool_result",
            json!({
                "type": "tool_result",
                "toolCallId": "call_1",
                "toolName": "read",
                "content": [{"type": "text", "text": "original"}],
                "isError": false
            }),
            Duration::from_secs(1),
        )
        .expect("长工具期间 tool_result 应成功")
        .expect("tool_result 处理器应返回替换结果");
    assert_eq!(
        rewritten["content"][0]["text"].as_str(),
        Some("rewritten-by-event"),
        "tool_result 的返回值必须带回：{rewritten}"
    );
    invoker.join().expect("线程应结束").expect("工具应成功");

    let result = host
        .invoke("ext_saw_message_end", json!({}), Duration::from_secs(5))
        .expect("探测工具应成功");
    assert_eq!(
        result["content"][0]["text"].as_str(),
        Some("saw:true:true"),
        "message_end 必须在长工具期间送达：{result}"
    );
    host.shutdown();
}
