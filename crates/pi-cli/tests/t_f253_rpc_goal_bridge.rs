//! F253：RPC 扩展命令通过 `sendUserMessage` 启动 run，并能回传 UI 事件。

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct MockGuard(Child);

impl Drop for MockGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn start_mock() -> (MockGuard, String) {
    let binary = repo_root().join("target/debug/mock-provider");
    assert!(binary.exists(), "先构建 mock-provider");
    let mut child = Command::new(binary)
        .current_dir(repo_root())
        .arg("scenarios/S01.json")
        .arg("--port")
        .arg("0")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("mock 可启动");
    let stdout = child.stdout.take().expect("stdout");
    let mut lines = BufReader::new(stdout).lines();
    let port = loop {
        let line = lines.next().expect("listening").expect("读 stdout");
        if let Some(rest) = line.strip_prefix("listening ") {
            break rest
                .rsplit(':')
                .next()
                .expect("端口")
                .parse::<u16>()
                .expect("数字");
        }
    };
    (MockGuard(child), format!("http://127.0.0.1:{port}/v1"))
}

fn extension(agent: &Path) {
    let target = agent.join("extensions/goal-bridge");
    std::fs::create_dir_all(&target).expect("建扩展目录");
    std::fs::write(
        target.join("index.mjs"),
        r#"export default function (pi) {
  let started = false;
  pi.on("session_start", () => { started = true; });
  pi.registerCommand("start", {
    handler: async (args, ctx) => {
      if (!started) {
        ctx.ui.notify("no session_start", "error");
        return;
      }
      ctx.ui.notify("created", "info");
      pi.sendUserMessage(`run:${args}`);
    },
  });
}
"#,
    )
    .expect("写扩展");
}

#[test]
fn rpc_command_starts_a_run_and_emits_ui_request() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    std::fs::create_dir_all(&agent).expect("建 agent");
    extension(&agent);
    let (_mock, base_url) = start_mock();
    std::fs::write(
        agent.join("models.json"),
        serde_json::to_string(&serde_json::json!({
            "providers": { "openai-completions": {
                "baseUrl": base_url, "api": "openai-completions", "apiKey": "k",
                "models": [{ "id": "mock-model" }]
            }}
        }))
        .expect("json"),
    )
    .expect("models");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"openai-completions","defaultModel":"mock-model","retry":{"maxRetries":0}}"#,
    )
    .expect("settings");

    let mut child = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(tmp.path())
        .args([
            "--mode",
            "rpc",
            "--no-session",
            "--provider",
            "openai-completions",
            "--model",
            "mock-model",
        ])
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("HOME", tmp.path().join("home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("启动 rpc");
    let mut stdin = child.stdin.take().expect("stdin");
    writeln!(
        stdin,
        "{{\"id\":\"p1\",\"type\":\"prompt\",\"message\":\"/start hi\"}}"
    )
    .expect("写命令");
    stdin.flush().expect("flush");

    let stdout = child.stdout.take().expect("stdout");
    let lines = BufReader::new(stdout).lines();
    let started = Instant::now();
    let mut events = Vec::new();
    // 不能直接在循环里 `lines.next()`：若子进程不产出新行，20s 超时检查永远轮不到。
    // 用独立读线程 + `recv_timeout(剩余时间)` 保证超时一定触发、随后 kill/wait 收尾。
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in lines {
            match line {
                Ok(line) => {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    while let Some(remaining) = Duration::from_secs(20).checked_sub(started.elapsed()) {
        let Ok(line) = rx.recv_timeout(remaining) else {
            break;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        events.push(value.clone());
        if value.get("type").and_then(serde_json::Value::as_str) == Some("agent_settled") {
            break;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        events.iter().any(|event| {
            event.get("type").and_then(serde_json::Value::as_str) == Some("extension_ui_request")
                && event.get("method").and_then(serde_json::Value::as_str) == Some("notify")
                && event.get("message").and_then(serde_json::Value::as_str) == Some("created")
        }),
        "缺少扩展 notify：{events:?}"
    );
    assert!(
        events.iter().any(|event| {
            event
                .get("message")
                .and_then(|message| message.get("content"))
                .is_some_and(|content| content.to_string().contains("run:hi"))
        }),
        "扩展消息未进入 run：{events:?}"
    );
    assert!(
        events.iter().any(|event| {
            event
                .get("message")
                .and_then(|message| message.get("content"))
                .is_some_and(|content| content.to_string().contains("Hello world"))
        }),
        "run 未完成：{events:?}"
    );
}
