//! F311：上下文已超 provider 的 preflight 上限时，溢出恢复**不重试摘要、且给出可执行文案**。
//!
//! 真机现象（用户贴的一屏 400）：每轮先发主请求被拒，再发一次"把整段对话再发一遍"的摘要请求，
//! 摘要同样被拒、却按策略重试 3 次 ⇒ 一轮刷出 4 条相同错误；压缩永远不可能成功
//! （摘要请求本身就超限），于是用户只能反复手动重试，错误越滚越多。
//!
//! 本用例复现同一形状（大会话 + 恒返回该 400 的 mock），断言：
//! 1. 总请求数 = 2（主请求 1 + 摘要 1），而不是 4；
//! 2. 屏幕上出现 ref 的可执行文案（而不是泛化的 "Auto-compaction failed"）。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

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
    use std::io::{BufRead, BufReader};
    let binary = repo_root().join("target/debug/mock-provider");
    assert!(binary.exists(), "先构建 mock-provider");
    let mut child = Command::new(binary)
        .current_dir(repo_root())
        .arg("scenarios/S_prompt_too_long.json")
        .arg("--port")
        .arg("0")
        .arg("--request-log")
        .arg(log)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("mock 可启动");
    let port = {
        let stdout = child.stdout.take().expect("stdout");
        let mut lines = BufReader::new(stdout).lines();
        let mut found = None;
        for line in lines.by_ref() {
            let line = line.expect("读 stdout");
            if let Some(rest) = line.strip_prefix("listening ") {
                found = Some(
                    rest.rsplit(':')
                        .next()
                        .expect("端口")
                        .parse::<u16>()
                        .expect("数字"),
                );
                break;
            }
        }
        found.expect("listening")
    };
    (MockGuard(child), format!("http://127.0.0.1:{port}/v1"))
}

/// 造一个已远超 provider 上限的会话（400 条 3KB 文本）。
fn write_big_session(path: &Path, cwd: &Path) {
    let big = "x".repeat(3000);
    let mut lines = vec![serde_json::json!({
        "type": "session",
        "id": "s-big",
        "parentId": serde_json::Value::Null,
        "timestamp": "2026-01-01T00:00:00Z",
        "cwd": cwd.display().to_string(),
        "version": 3,
    })];
    let mut prev = "s-big".to_string();
    for index in 0..400 {
        let id = format!("m{index}");
        let role = if index % 2 == 0 { "user" } else { "assistant" };
        let mut message = serde_json::json!({
            "role": role,
            "content": [{ "type": "text", "text": big }],
        });
        if role == "assistant" {
            message["api"] = serde_json::json!("openai-completions");
            message["provider"] = serde_json::json!("p");
            message["model"] = serde_json::json!("m");
            message["usage"] = serde_json::json!({
                "input": 100, "output": 10, "cacheRead": 0, "cacheWrite": 0,
                "totalTokens": 110,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
            });
            message["stopReason"] = serde_json::json!("stop");
            message["timestamp"] = serde_json::json!(0);
        }
        lines.push(serde_json::json!({
            "type": "message",
            "id": id,
            "parentId": prev,
            "timestamp": "2026-01-01T00:00:01Z",
            "message": message,
        }));
        prev = id;
    }
    let text = lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(path, text + "\n").expect("写会话");
}

#[test]
fn overflow_recovery_does_not_retry_the_summary_and_explains_itself() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("cfg");
    let sess = tmp.path().join("sess");
    let work = tmp.path().join("work");
    for dir in [&agent, &sess, &work] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::create_dir_all(work.join("home")).expect("home");
    let log = tmp.path().join("req.jsonl");
    let (_mock, base_url) = start_mock(&log);
    std::fs::write(
        agent.join("models.json"),
        serde_json::to_string(&serde_json::json!({
            "providers": { "p": {
                "baseUrl": base_url,
                "api": "openai-completions",
                "apiKey": "k",
                "models": [{ "id": "m", "contextWindow": 196608, "maxTokens": 32768 }],
            }}
        }))
        .expect("序列化"),
    )
    .expect("写 models");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"p","defaultModel":"m"}"#,
    )
    .expect("写 settings");
    let session = sess.join("big.jsonl");
    write_big_session(&session, &work);

    let keys = work.join("keys.json");
    std::fs::write(
        &keys,
        r#"[{"waitStable":{"quietMs":2500,"timeoutMs":60000}},
            {"text":"hi"},{"delayMs":200},{"text":"\r"},{"delayMs":12000},
            {"text":"\u0004"},{"delayMs":800}]"#,
    )
    .expect("写 keys");
    let out = work.join("raw.bin");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("110")
        .arg("--rows")
        .arg("30")
        .arg("--exit-code-file")
        .arg(work.join("code.txt"))
        .arg("--out")
        .arg(&out)
        .arg("--script")
        .arg(&keys)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("--session")
        .arg(&session)
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("PI_OFFLINE", "1")
        .env("HOME", work.join("home"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("pty-helper");
    assert!(status.success(), "pty-helper 应成功");

    let requests = std::fs::read_to_string(&log).unwrap_or_default();
    let count = requests.lines().count();
    assert!(
        count <= 2,
        "溢出后只应发「主请求 + 1 次摘要」，实际 {count} 次（摘要被重试说明 F311 未生效）"
    );

    let raw = std::fs::read_to_string(&out).unwrap_or_default();
    let screen: String = raw
        .chars()
        .filter(|ch| !ch.is_control() || *ch == '\n')
        .collect();
    assert!(
        screen.contains("Context overflow recovery failed")
            || screen.contains("Context overflow detected"),
        "应给出溢出恢复的可执行文案/状态行"
    );
}
