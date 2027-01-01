//! F494：恢复会话时，会话里记录的模型（含内置目录 provider）若没有可用凭据，
//! 必须按 ref `sdk.ts:200-224` 回落到可用默认模型并给 warning，而不是报 API key 错误、
//! 显示 `unknown` / `No models available`。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn write_agent(agent: &Path) {
    std::fs::create_dir_all(agent).expect("建 agent");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"theme":"dark","defaultProvider":"live","defaultModel":"live-1","compaction":{"enabled":false}}"#,
    )
    .expect("写 settings");
    std::fs::write(
        agent.join("models.json"),
        r#"{"providers":{"live":{"models":[{"id":"live-1","provider":"live","api":"openai-completions","baseUrl":"http://127.0.0.1:1/v1","contextWindow":128000,"maxTokens":4096}]}}}"#,
    )
    .expect("写 models");
    std::fs::write(
        agent.join("auth.json"),
        r#"{"live":{"type":"api_key","key":"k"}}"#,
    )
    .expect("写 auth");
}

fn write_session(path: &Path, cwd: &Path) {
    let header = serde_json::json!({
        "type": "session",
        "version": 3,
        "id": "s-f494",
        "parentId": serde_json::Value::Null,
        "timestamp": "2026-01-01T00:00:00Z",
        "cwd": cwd.display().to_string(),
    });
    let model_change = serde_json::json!({
        "type": "model_change",
        "id": "m1",
        "parentId": "s-f494",
        "timestamp": "2026-01-01T00:00:01Z",
        "provider": "xiaomi-token-plan-cn",
        "modelId": "mimo-v2.6-flash",
    });
    let user = serde_json::json!({
        "type": "message",
        "id": "u1",
        "parentId": "m1",
        "timestamp": "2026-01-01T00:00:02Z",
        "message": {
            "role": "user",
            "content": [{"type": "text", "text": "previous question"}],
        },
    });
    let assistant = serde_json::json!({
        "type": "message",
        "id": "a1",
        "parentId": "u1",
        "timestamp": "2026-01-01T00:00:03Z",
        "message": {
            "role": "assistant",
            "api": "openai-completions",
            "provider": "xiaomi-token-plan-cn",
            "model": "mimo-v2.6-flash",
            "content": [{"type": "text", "text": "previous answer"}],
            "usage": {
                "input": 10, "output": 5, "cacheRead": 0, "cacheWrite": 0,
                "totalTokens": 15,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}
            },
            "stopReason": "stop",
            "timestamp": 1,
        },
    });
    let lines = [
        header.to_string(),
        model_change.to_string(),
        user.to_string(),
        assistant.to_string(),
    ];
    std::fs::write(path, lines.join("\n") + "\n").expect("写会话");
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(index) = rest.find('\u{1b}') {
        out.push_str(&rest[..index]);
        let after = &rest[index..];
        let mut chars = after.chars();
        let _ = chars.next();
        match chars.next() {
            Some('[') => {
                let mut consumed = 2;
                for ch in after.chars().skip(2) {
                    consumed += ch.len_utf8();
                    if ch.is_ascii_alphabetic() {
                        break;
                    }
                }
                rest = &after[consumed..];
            }
            Some(']') => {
                let end = after.find('\u{7}').map(|i| i + 1).unwrap_or_else(|| {
                    after.find("\u{1b}\\").map(|i| i + 2).unwrap_or(after.len())
                });
                rest = &after[end..];
            }
            _ => rest = &after[1..],
        }
    }
    out.push_str(rest);
    out
}

#[test]
fn resumed_model_without_auth_falls_back_to_available_default() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    let sessions = tmp.path().join("sessions");
    for dir in [&agent, &home, &work, &sessions] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    write_agent(&agent);
    let session = sessions.join("2026-01-01T00-00-00-000Z_s-f494.jsonl");
    write_session(&session, &work);

    let keys = tmp.path().join("keys.json");
    std::fs::write(
        &keys,
        r#"[{"delayMs":1800},{"text":"\u0004"},{"delayMs":500}]"#,
    )
    .expect("写 keys");
    let raw = tmp.path().join("raw.bin");
    let code = tmp.path().join("code.txt");
    let output = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("110")
        .arg("--rows")
        .arg("32")
        .arg("--exit-code-file")
        .arg(&code)
        .arg("--out")
        .arg(&raw)
        .arg("--script")
        .arg(&keys)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("-c")
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sessions)
        .env("HOME", &home)
        .env("PI_OFFLINE", "1")
        .env("COLORTERM", "")
        .env("PI_NODE", "")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("运行 pty-helper");
    assert!(
        output.status.success(),
        "pty-helper 应成功：{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&code).expect("读退出码").trim(),
        "0",
        "TUI 应正常退出"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = strip_ansi(&stderr);
    assert!(
        !stderr.contains("没有可用的 API key"),
        "无凭据的会话模型应回落，不应打印 API key 错误：{stderr}"
    );
    let raw_text = std::fs::read(&raw).unwrap_or_default();
    let screen = strip_ansi(&String::from_utf8_lossy(&raw_text));
    assert!(
        screen.contains(
            "Could not restore model xiaomi-token-plan-cn/mimo-v2.6-flash. Using live/live-1"
        ),
        "应显示恢复失败及回落提示。屏幕：\n{screen}"
    );
    assert!(
        screen.contains("Using live/live-1"),
        "应说明回落到可用模型。屏幕：\n{screen}"
    );
    assert!(
        screen.contains("live-1"),
        "页脚模型应切到 live-1。屏幕：\n{screen}"
    );
    assert!(
        !screen.contains("No models available"),
        "有可用回落模型时不应显示 No models available。屏幕：\n{screen}"
    );
}
