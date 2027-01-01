//! F340：钩子与通知事件**走同一条串行队列**，顺序稳定。
//!
//! 审计发现的顺序问题：钩子（`tool_call`/`tool_result`/`context`/`before_provider_*`）
//! 是同步直连，通知（`message_*`/`tool_execution_*`/`agent_*`）是队列线程 ⇒ 两条通道之间
//! 没有顺序保证。实测过 `tool_call → tool_result → tool_execution_start`，与 ref 相反。
//!
//! ref 每个工具调用的顺序（`agent-loop.ts:538-570`）：
//! `tool_execution_start` → `tool_call`（prepareToolCall 内）→ `tool_execution_end`
//! → `tool_result`。
//!
//! 本用例钉住：start 必须在 tool_call 之前，且 `tool_call`/`tool_result` 与
//! `tool_execution_*` 的相对位置固定（不再出现 result 早于 start 这种跨通道乱序）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct MockGuard(Child);
impl Drop for MockGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_mock(log: &Path) -> (MockGuard, String) {
    let binary = repo_root().join("target/debug/mock-provider");
    assert!(binary.exists(), "先构建 mock-provider");
    let mut child = Command::new(binary)
        .current_dir(repo_root())
        .arg("scenarios/S02.json")
        .arg("--port")
        .arg("0")
        .arg("--request-log")
        .arg(log)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("mock 可启动");
    let stdout = child.stdout.take().expect("mock stdout");
    let mut port = None;
    for line in BufReader::new(stdout).lines() {
        let line = line.expect("读 mock stdout");
        if let Some(rest) = line.strip_prefix("listening ") {
            port = Some(
                rest.rsplit(':')
                    .next()
                    .expect("端口")
                    .parse::<u16>()
                    .expect("数字"),
            );
            break;
        }
    }
    let port = port.expect("mock 应打印 listening");
    (MockGuard(child), format!("http://127.0.0.1:{port}/v1"))
}

#[test]
fn hook_and_notification_events_share_one_ordered_channel() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("cfg");
    let sess = tmp.path().join("sess");
    let work = tmp.path().join("work");
    for dir in [&agent, &sess, &work] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    let event_log = tmp.path().join("events.log");
    let ext_dir = agent.join("extensions/audit");
    std::fs::create_dir_all(&ext_dir).expect("建扩展目录");
    std::fs::write(
        ext_dir.join("index.mjs"),
        std::fs::read_to_string(repo_root().join("tools/ext-host/fixtures/event-audit-ext.mjs"))
            .expect("读夹具"),
    )
    .expect("写扩展");
    std::fs::write(
        ext_dir.join("package.json"),
        r#"{"name":"audit","main":"index.mjs"}"#,
    )
    .expect("写 package.json");
    std::fs::write(work.join("readme.txt"), "hello file\n").expect("写被读文件");

    let request_log = tmp.path().join("requests.jsonl");
    let (_mock, base_url) = start_mock(&request_log);
    std::fs::write(
        agent.join("models.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "providers": { "openai-completions": {
                "baseUrl": base_url,
                "api": "openai-completions",
                "apiKey": "k",
                "models": [{ "id": "mock-model", "input": ["text"] }],
            }}
        }))
        .expect("序列化"),
    )
    .expect("写 models.json");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"openai-completions","defaultModel":"mock-model"}"#,
    )
    .expect("写 settings.json");

    let output = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .arg("--print")
        .arg("read readme.txt")
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("HOME", tmp.path().join("home"))
        .env("PI_TEST_EVENT_LOG", &event_log)
        // `message_end` 的 handler 先睡 400 ms 再写日志：若钩子仍走直连，
        // `tool_call` 会旁路超车、出现在 message_end 之前 ⇒ 用例失败。
        // 同一条队列时，`tool_execution_start`/`tool_call` 都排在它后面。
        .env("PI_TEST_SLOW_EVENT", "message_end")
        .env("PI_TEST_SLOW_EVENT_MS", "400")
        .output()
        .expect("pi-rs 可运行");
    assert!(
        output.status.success(),
        "print 应成功：{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let log = std::fs::read_to_string(&event_log).expect("扩展应写出事件日志");
    let events: Vec<&str> = log.lines().filter(|line| !line.is_empty()).collect();
    let position = |name: &str| {
        events
            .iter()
            .position(|event| *event == name)
            .unwrap_or_else(|| panic!("事件 {name} 没有派发：{events:?}"))
    };
    let start = position("tool_execution_start");
    let call = position("tool_call");
    let result = position("tool_result");
    let end = position("tool_execution_end");

    let message_end = position("message_end");
    assert!(
        message_end < start && message_end < call,
        "message_end 的慢 handler 期间，后续事件必须排队而不是旁路超车：{events:?}"
    );
    // ref：`tool_execution_start` 先于 `tool_call`（agent-loop 先 emit start，
    // 再在 prepareToolCall 里跑 tool_call 钩子）。
    assert!(
        start < call,
        "tool_execution_start 应早于 tool_call（ref agent-loop.ts:538-546）：{events:?}"
    );
    // 钩子与通知现在同一条队列 ⇒ call 必须早于 result，且两者都落在 start 与 end 之间
    // 或相邻（不能出现 result 早于 start 的跨通道乱序）。
    assert!(call < result, "tool_call 应早于 tool_result：{events:?}");
    assert!(
        start < result && call < end,
        "钩子与工具执行事件不应跨通道乱序：{events:?}"
    );
}
