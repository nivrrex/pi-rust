//! F493/F497：`-c` 恢复会话的启动首屏顺序对齐 ref 实际可见行为。
//!
//! ref `interactive-mode.ts:899-1035`：`Model scope:` 在 `ui.start()` 之前输出；正常启动中
//! JS 事件循环的启动链在首个渲染定时器前完成 `renderInitialMessages()`，因此首屏不会出现
//! 只有空编辑器边框的中间帧（T80 dark golden 的中间帧属于定时器竞态产物）。F493 曾主动画
//! 一帧“编辑器+页脚”，实际使用时肉眼会先看到空框架；F497 移除该同步早帧。
//!
//! 判据：`Model scope:` 在 TUI 启动序列之前；TUI 第一个同步帧关闭前已包含会话正文，
//! 且 TUI 内容中仍包含页脚模型名。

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
        r#"{"theme":"dark","defaultProvider":"p","defaultModel":"MODEL_MARKER_F493","compaction":{"enabled":false},"enabledModels":["p/MODEL_MARKER_F493"]}"#,
    )
    .expect("写 settings");
    std::fs::write(
        agent.join("models.json"),
        r#"{"providers":{"p":{"baseUrl":"http://127.0.0.1:9/v1","api":"openai-completions","apiKey":"DUMMY","models":[{"id":"MODEL_MARKER_F493","contextWindow":128000,"maxTokens":4096}]}}}"#,
    )
    .expect("写 models");
    std::fs::write(
        agent.join("auth.json"),
        r#"{"p":{"type":"api_key","key":"DUMMY"}}"#,
    )
    .expect("写 auth");
}

fn write_session(path: &Path, cwd: &Path) {
    let header = serde_json::json!({
        "type": "session",
        "version": 3,
        "id": "s-f493",
        "parentId": serde_json::Value::Null,
        "timestamp": "2026-01-01T00:00:00Z",
        "cwd": cwd.display().to_string(),
    });
    let usage = serde_json::json!({
        "input": 10, "output": 5, "cacheRead": 0, "cacheWrite": 0,
        "totalTokens": 15,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}
    });
    let mut lines = vec![
        header.to_string(),
        serde_json::json!({
            "type": "model_change",
            "id": "m1",
            "parentId": "s-f493",
            "timestamp": "2026-01-01T00:00:01Z",
            "provider": "p",
            "modelId": "MODEL_MARKER_F493",
        })
        .to_string(),
    ];
    let mut parent = "m1".to_string();
    for turn in 1..=4 {
        let user_id = format!("u{turn}");
        lines.push(
            serde_json::json!({
                "type": "message",
                "id": user_id,
                "parentId": parent,
                "timestamp": "2026-01-01T00:00:02Z",
                "message": {
                    "role": "user",
                    "content": [{"type": "text", "text": format!("QUESTION_{turn}")}],
                },
            })
            .to_string(),
        );
        let assistant_id = format!("a{turn}");
        lines.push(
            serde_json::json!({
                "type": "message",
                "id": assistant_id,
                "parentId": user_id,
                "timestamp": "2026-01-01T00:00:03Z",
                "message": {
                    "role": "assistant",
                    "api": "openai-completions",
                    "provider": "p",
                    "model": "MODEL_MARKER_F493",
                    "content": [{"type": "text", "text": format!("BODY_MARKER_F493 turn {turn}")}],
                    "usage": usage,
                    "stopReason": "stop",
                    "timestamp": 1,
                },
            })
            .to_string(),
        );
        parent = assistant_id;
    }
    std::fs::write(path, lines.join("\n") + "\n").expect("写会话");
}

#[test]
fn continue_startup_does_not_emit_empty_editor_frame_before_body() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    let sessions = tmp.path().join("sessions");
    for dir in [&agent, &home, &work, &sessions] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    write_agent(&agent);
    let session = sessions.join("2026-01-01T00-00-00-000Z_s-f493.jsonl");
    write_session(&session, &work);

    let keys = tmp.path().join("keys.json");
    std::fs::write(
        &keys,
        r#"[{"delayMs":2500},{"text":"\u0004"},{"delayMs":500}]"#,
    )
    .expect("写 keys");
    let raw = tmp.path().join("raw.bin");
    let code = tmp.path().join("code.txt");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("110")
        .arg("--rows")
        .arg("40")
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
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    assert_eq!(
        std::fs::read_to_string(&code).expect("读退出码").trim(),
        "0",
        "TUI 应正常退出"
    );
    let bytes = std::fs::read(&raw).expect("读 raw");
    let scope_text = b"Model scope: MODEL_MARKER_F493";
    let scope_pos = bytes
        .windows(scope_text.len())
        .position(|window| window == scope_text)
        .expect("raw 中应先输出 Model scope 模型信息");
    let tui_start = bytes
        .windows(8)
        .position(|window| window == b"\x1b[?2004h")
        .expect("raw 中应出现 TUI 启动序列");
    assert!(
        scope_pos < tui_start,
        "Model scope 应在 TUI 启动序列/首帧（编辑器框架）之前输出；scope_pos={scope_pos} tui_start={tui_start}"
    );
    // TUI 启动后不能先关闭一个不含会话正文的同步帧（空框架首屏）。
    let after_start = bytes.get(tui_start..).unwrap_or_default();
    let body_rel = after_start
        .windows(b"BODY_MARKER_F493".len())
        .position(|window| window == b"BODY_MARKER_F493")
        .expect("TUI 首帧中应包含会话正文");
    let first_sync_close = after_start
        .windows(8)
        .position(|window| window == b"\x1b[?2026l")
        .expect("TUI 应输出同步帧关闭序列");
    assert!(
        first_sync_close > body_rel,
        "首个同步帧必须包含会话正文，不能先显示空编辑器框架；first_sync_close={first_sync_close} body_rel={body_rel}"
    );
    assert!(
        after_start
            .windows(b"MODEL_MARKER_F493".len())
            .any(|window| window == b"MODEL_MARKER_F493"),
        "TUI 帧中仍应包含页脚模型名"
    );
}
