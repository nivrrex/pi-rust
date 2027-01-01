//! F339：print 模式下扩展事件覆盖（对照 ref `agent-session.ts:1060-1138`）。
//!
//! 审计发现（起于 F338 的 mode 缺口）：
//! - `print`/`rpc` 只派发 `message_end`/`agent_end`，缺 `message_start`/`message_update`/`turn_start`；
//! - `agent_start`/`agent_settled` 只在 TUI 派发；
//! - `tool_execution_start`/`tool_execution_end` **任何模式都没派发过**（只有 JSON 行序列化里有）；
//! - `print` 还重复派发了一次 `agent_end`。
//!
//! 现在四条 sink 共用 `ext_tools::forward_extension_event`，本用例用带工具的场景
//! （`scenarios/S02.json`）把 ref 会在 agent-session 派发的事件逐条钉住。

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
fn print_mode_dispatches_every_agent_session_event() {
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
        .output()
        .expect("pi-rs 可运行");
    assert!(
        output.status.success(),
        "print 应成功：{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let log = std::fs::read_to_string(&event_log).expect("扩展应写出事件日志");
    let events: Vec<&str> = log.lines().filter(|line| !line.is_empty()).collect();
    // ref `agent-session.ts:1060-1138` 会在**所有模式**派发的运行期事件。
    for expected in [
        "session_start",
        "agent_start",
        "turn_start",
        "message_start",
        "message_update",
        "message_end",
        "tool_call",
        "tool_execution_start",
        "tool_execution_end",
        "tool_result",
        "turn_end",
        "agent_end",
        "agent_settled",
        "session_shutdown",
    ] {
        assert!(
            events.contains(&expected),
            "事件 {expected} 没有派发，实际收到：{events:?}"
        );
    }
    // `message_start` / `message_end` 必须**成对**：每条消息各一次。
    // 审计中发现过两种不对称：print/rpc 缺工具结果的 `message_end`；TUI 的 assistant
    // 会派发两次（sink 的 replace 通道 + emit 分支各一次）。统一到
    // `EventSink::message_end` 后两边都只有一个派发点。
    let starts = events
        .iter()
        .filter(|event| **event == "message_start")
        .count();
    let ends = events
        .iter()
        .filter(|event| **event == "message_end")
        .count();
    assert_eq!(
        starts, ends,
        "message_start 与 message_end 数量必须一致（{starts} vs {ends}）：{events:?}"
    );
    // `agent_end` 只能有一次（此前 print 既走 sink 又自己派发一次）。
    assert_eq!(
        events.iter().filter(|event| **event == "agent_end").count(),
        1,
        "agent_end 重复派发：{events:?}"
    );
}

/// rpc 模式单独钉住两条**只在 rpc 路径上容易漏**的事件：
/// - `tool_execution_start` 走 `emit_opening_section`（原子段通道，不是 `emit`）；
/// - `agent_settled` 由 rpc 自己写协议行，必须另外派发给扩展。
#[test]
fn rpc_mode_dispatches_opening_section_and_settled_events() {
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

    let mut child = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .arg("--mode")
        .arg("rpc")
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("HOME", tmp.path().join("home"))
        .env("PI_TEST_EVENT_LOG", &event_log)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动 rpc");
    {
        use std::io::Write as _;
        let stdin = child.stdin.as_mut().expect("stdin");
        stdin
            .write_all(b"{\"id\":1,\"type\":\"prompt\",\"message\":\"read readme.txt\"}\n")
            .expect("写请求");
        stdin.flush().expect("flush");
    }
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if line.contains("agent_settled") {
                let _ = tx.send(());
                break;
            }
        }
    });
    let _ = rx.recv_timeout(std::time::Duration::from_secs(40));
    let _ = child.kill();
    let _ = child.wait();
    std::thread::sleep(std::time::Duration::from_millis(200));

    let log = std::fs::read_to_string(&event_log).expect("扩展应写出事件日志");
    let events: Vec<&str> = log.lines().filter(|line| !line.is_empty()).collect();
    assert!(
        events.contains(&"tool_execution_start"),
        "rpc 下 tool_execution_start 丢了（emit_opening_section 未派发）：{events:?}"
    );
    assert!(
        events.contains(&"agent_settled"),
        "rpc 下 agent_settled 丢了：{events:?}"
    );
}
