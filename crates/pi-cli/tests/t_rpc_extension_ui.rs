//! RPC 扩展 UI 对话框（`extension_ui_request` / `extension_ui_response`）与 get_state 动态字段。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn node_path() -> Option<std::path::PathBuf> {
    let output = Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then(|| std::path::PathBuf::from(text))
}

fn write_extension(agent: &Path) {
    let dir = agent.join("extensions/rpc-ui");
    std::fs::create_dir_all(&dir).expect("建扩展目录");
    std::fs::write(
        dir.join("index.mjs"),
        r#"import fs from "node:fs";
export default function rpcUiProbe(pi) {
  pi.on("session_start", async (_event, ctx) => {
    const selected = await ctx.ui.select("Pick a color", ["red", "green", "blue"]);
    const text = await ctx.ui.input("Your name", "type here");
    const ok = await ctx.ui.confirm("Continue?", "with details");
    const edited = await ctx.ui.editor("Edit", "prefill");
    fs.appendFileSync(
      process.env.PI_EXT_TEST_LOG,
      `ui:${String(selected)}:${String(text)}:${String(ok)}:${String(edited)}\n`,
    );
  });
}
"#,
    )
    .expect("写扩展");
}

fn spawn_rpc(agent: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(agent)
        .args([
            "--mode",
            "rpc",
            "--no-session",
            "--provider",
            "openai-completions",
            "--model",
            "ui-model",
        ])
        .env("PI_CODING_AGENT_DIR", agent)
        .env("HOME", agent.join("home"))
        .env("PI_NODE", node_path().expect("需要 node"))
        .env("PI_EXT_TEST_LOG", agent.join("ui.log"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动 rpc")
}

#[test]
fn rpc_extension_dialogs_exchange_extension_ui_requests_and_responses() {
    if node_path().is_none() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    std::fs::create_dir_all(&agent).expect("建 agent");
    write_extension(&agent);
    std::fs::write(
        agent.join("models.json"),
        serde_json::json!({
            "providers": { "openai-completions": {
                "baseUrl": "http://127.0.0.1:9/v1",
                "api": "openai-completions",
                "apiKey": "k",
                "models": [{ "id": "ui-model" }]
            }}
        })
        .to_string(),
    )
    .expect("models.json");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"openai-completions","defaultModel":"ui-model"}"#,
    )
    .expect("settings.json");
    let mut child = spawn_rpc(&agent);
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if seen
            .iter()
            .any(|value: &serde_json::Value| value["method"] == "editor")
        {
            break;
        }
        let mut line = String::new();
        let read = reader.read_line(&mut line).expect("读 stdout");
        assert!(read > 0, "rpc 提前退出；已见：{seen:?}");
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            continue;
        };
        if value.get("type").and_then(|v| v.as_str()) != Some("extension_ui_request") {
            continue;
        }
        let method = value["method"].as_str().unwrap_or_default().to_string();
        let id = value["id"].as_str().expect("id").to_string();
        let response = match method.as_str() {
            "select" => {
                assert_eq!(value["title"], "Pick a color");
                assert_eq!(
                    value["options"],
                    serde_json::json!(["red", "green", "blue"])
                );
                serde_json::json!({"type":"extension_ui_response","id":id,"value":"green"})
            }
            "input" => {
                assert_eq!(value["placeholder"], "type here");
                serde_json::json!({"type":"extension_ui_response","id":id,"value":"tester"})
            }
            "confirm" => {
                assert_eq!(value["message"], "with details");
                serde_json::json!({"type":"extension_ui_response","id":id,"confirmed":true})
            }
            "editor" => {
                assert_eq!(value["prefill"], "prefill");
                serde_json::json!({"type":"extension_ui_response","id":id,"value":"edited"})
            }
            other => panic!("未知 UI 方法：{other}"),
        };
        writeln!(stdin, "{response}").expect("回 UI 应答");
        stdin.flush().expect("flush");
        seen.push(value);
    }
    assert_eq!(
        seen.len(),
        4,
        "四个对话框都应发出 extension_ui_request：{seen:?}"
    );
    let log = agent.join("ui.log");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut text = String::new();
    while Instant::now() < deadline {
        text = std::fs::read_to_string(&log).unwrap_or_default();
        if text.contains("ui:green:tester:true:edited") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(text.trim(), "ui:green:tester:true:edited");

    // 顺带验证 get_state 反映运行时开关而不是写死值。
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"id":"s1","type":"set_auto_compaction","enabled":false})
    )
    .expect("写 set_auto_compaction");
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"id":"s2","type":"get_state"})
    )
    .expect("写 get_state");
    stdin.flush().expect("flush");
    let mut state = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let mut line = String::new();
        let read = reader.read_line(&mut line).expect("读 stdout");
        assert!(read > 0, "rpc 提前退出");
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            continue;
        };
        if value.get("command").and_then(|v| v.as_str()) == Some("get_state") {
            state = Some(value);
            break;
        }
    }
    let state = state.expect("应收到 get_state 响应");
    assert_eq!(state["data"]["autoCompactionEnabled"], false);
    assert_eq!(state["data"]["isCompacting"], false);

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn rpc_new_and_switch_session_emit_lifecycle_events() {
    if node_path().is_none() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let sessions = tmp.path().join("sessions");
    std::fs::create_dir_all(agent.join("extensions/rpc-life")).expect("建扩展目录");
    std::fs::create_dir_all(&sessions).expect("建会话目录");
    let log = agent.join("life.log");
    std::fs::write(
        agent.join("extensions/rpc-life/index.mjs"),
        r#"import fs from "node:fs";
export default function (pi) {
  const write = (line) => fs.appendFileSync(process.env.PI_EXT_TEST_LOG, line + "\n");
  pi.on("session_before_switch", (e) => write(`before_switch:${e.reason}:${String(e.targetSessionFile)}`));
  pi.on("session_shutdown", (e) => write(`shutdown:${e.reason}`));
  pi.on("session_start", (e) => write(`start:${e.reason}:${String(e.previousSessionFile)}`));
}
"#,
    )
    .expect("写扩展");
    std::fs::write(
        agent.join("models.json"),
        serde_json::json!({
            "providers": { "openai-completions": {
                "baseUrl": "http://127.0.0.1:9/v1",
                "api": "openai-completions",
                "apiKey": "k",
                "models": [{ "id": "ui-model" }]
            }}
        })
        .to_string(),
    )
    .expect("models.json");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"openai-completions","defaultModel":"ui-model"}"#,
    )
    .expect("settings");
    let seed = sessions.join("seed.jsonl");
    let header = serde_json::json!({
        "type": "session",
        "version": 3,
        "id": "seed-session",
        "timestamp": "2026-01-01T00:00:00.000Z",
        "cwd": agent.display().to_string()
    });
    std::fs::write(&seed, format!("{header}\n")).expect("写种子会话");

    let mut child = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&agent)
        .args([
            "--mode",
            "rpc",
            "--provider",
            "openai-completions",
            "--model",
            "ui-model",
        ])
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sessions)
        .env("HOME", agent.join("home"))
        .env("PI_NODE", node_path().expect("node"))
        .env("PI_EXT_TEST_LOG", &log)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动 rpc");
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);

    let wait_log = |needle: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            if text.contains(needle) {
                return text;
            }
            assert!(
                Instant::now() < deadline,
                "等待日志 {needle:?} 超时：{text}"
            );
            std::thread::sleep(Duration::from_millis(30));
        }
    };
    let startup_log = wait_log("start:startup:");
    assert!(
        startup_log.contains("start:startup:undefined"),
        "{startup_log}"
    );
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"id":"g0","type":"get_state"})
    )
    .expect("get_state");
    stdin.flush().expect("flush");
    let mut state = None;
    for _ in 0..50 {
        let mut line = String::new();
        let read = reader.read_line(&mut line).expect("读 stdout");
        assert!(read > 0, "rpc 提前退出");
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            continue;
        };
        if value.get("command").and_then(|v| v.as_str()) == Some("get_state") {
            state = Some(value);
            break;
        }
    }
    let old_path = state
        .expect("get_state 响应")
        .pointer("/data/sessionFile")
        .and_then(|v| v.as_str())
        .expect("启动会话路径")
        .to_string();

    writeln!(
        stdin,
        "{}",
        serde_json::json!({"id":"n1","type":"new_session"})
    )
    .expect("new_session");
    stdin.flush().expect("flush");
    let after_new = wait_log("start:new:");
    let lines: Vec<&str> = after_new.lines().collect();
    let before_idx = lines
        .iter()
        .position(|line| *line == "before_switch:new:undefined")
        .expect("应派发 before_switch new");
    let shutdown_idx = lines
        .iter()
        .position(|line| *line == "shutdown:new")
        .expect("应派发 shutdown new");
    let start_idx = lines
        .iter()
        .position(|line| line.starts_with("start:new:"))
        .expect("应派发 start new");
    assert!(
        before_idx < shutdown_idx && shutdown_idx < start_idx,
        "{after_new}"
    );
    assert_eq!(lines[start_idx], format!("start:new:{old_path}"));

    let target = seed.display().to_string();
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"id":"s1","type":"switch_session","sessionPath":target})
    )
    .expect("switch_session");
    stdin.flush().expect("flush");
    let after_switch = wait_log("start:resume:");
    assert!(
        after_switch.contains(&format!("before_switch:resume:{target}")),
        "{after_switch}"
    );
    let lines: Vec<&str> = after_switch.lines().collect();
    let target_idx = lines
        .iter()
        .position(|line| *line == format!("before_switch:resume:{target}"))
        .expect("before switch resume");
    let shutdown_idx = lines
        .iter()
        .rposition(|line| *line == "shutdown:resume")
        .expect("shutdown resume");
    let start_idx = lines
        .iter()
        .rposition(|line| line.starts_with("start:resume:"))
        .expect("start resume");
    assert!(
        target_idx < shutdown_idx && shutdown_idx < start_idx,
        "{after_switch}"
    );
    let _ = reader.read_line(&mut String::new());
    drop(stdin);
    let _ = child.wait();
}
