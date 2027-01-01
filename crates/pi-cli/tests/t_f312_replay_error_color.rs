//! F312：**回放**路径（`-c`/`/resume`/`/fork`）里助手失败提示要用 `error` 色。
//!
//! ref `assistant-message.ts:182-199`：`error` / `aborted` / `length` 的提示是
//! `Spacer(1)` + `Text(theme.fg("error", …))`。实时路径一直是这样
//! （`TuiEvent::AssistantNotice` → `TranscriptItem::Notice`），但回放路径把它拼进
//! 助手正文 ⇒ 渲染成终端默认色（实测 `fg=None`），看起来和普通文字一样。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// dark 主题的 `error` 色（`palette.error` → `(204,102,102)`）。
const ERROR_RGB: &str = "fg=Some((204, 102, 102))";

fn write_session(path: &Path, cwd: &Path, stop_reason: &str, error_message: &str) {
    let lines = [
        serde_json::json!({
            "type": "session", "id": "s1", "parentId": serde_json::Value::Null,
            "timestamp": "2026-01-01T00:00:00Z", "cwd": cwd.display().to_string(), "version": 3,
        }),
        serde_json::json!({
            "type": "message", "id": "u1", "parentId": "s1", "timestamp": "2026-01-01T00:00:01Z",
            "message": { "role": "user", "content": [{ "type": "text", "text": "hi" }] },
        }),
        serde_json::json!({
            "type": "message", "id": "a1", "parentId": "u1", "timestamp": "2026-01-01T00:00:02Z",
            "message": {
                "role": "assistant", "content": [],
                "api": "openai-completions", "provider": "p", "model": "m",
                "usage": { "input": 1, "output": 0, "cacheRead": 0, "cacheWrite": 0,
                           "totalTokens": 1,
                           "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0} },
                "stopReason": stop_reason, "errorMessage": error_message, "timestamp": 0,
            },
        }),
    ];
    let text = lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(path, text + "\n").expect("写会话");
}

/// 回放该会话并返回 `PI_TUI_STYLE_DUMP` 的内容。
fn dump(session: &Path, agent: &Path, sess: &Path, work: &Path) -> String {
    let keys = work.join("keys.json");
    std::fs::write(
        &keys,
        r#"[{"waitStable":{"quietMs":2000,"timeoutMs":30000}},
            {"text":"\u0004"},{"delayMs":600}]"#,
    )
    .expect("写 keys");
    let styles = work.join("styles.log");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("100")
        .arg("--rows")
        .arg("30")
        .arg("--exit-code-file")
        .arg(work.join("code.txt"))
        .arg("--out")
        .arg(work.join("raw.bin"))
        .arg("--script")
        .arg(&keys)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("--session")
        .arg(session)
        .current_dir(work)
        .env("PI_CODING_AGENT_DIR", agent)
        .env("PI_CODING_AGENT_SESSION_DIR", sess)
        .env("PI_OFFLINE", "1")
        .env("PI_TUI_STYLE_DUMP", &styles)
        .env("HOME", work.join("home"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    std::fs::read_to_string(&styles).unwrap_or_default()
}

fn setup() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("cfg");
    let sess = tmp.path().join("sess");
    let work = tmp.path().join("work");
    for dir in [&agent, &sess, &work] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::create_dir_all(work.join("home")).expect("home");
    std::fs::write(
        agent.join("models.json"),
        r#"{"providers":{"p":{"baseUrl":"http://127.0.0.1:1/v1","api":"openai-completions","apiKey":"k","models":[{"id":"m"}]}}}"#,
    )
    .expect("写 models");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"p","defaultModel":"m"}"#,
    )
    .expect("写 settings");
    (tmp, agent, sess, work)
}

/// 关键回归：回放 `Error: …` 的行必须是 `error` 色（此前是 `fg=None`）。
#[test]
fn replayed_assistant_error_uses_the_error_color() {
    let (_tmp, agent, sess, work) = setup();
    let session = sess.join("s.jsonl");
    write_session(
        &session,
        &work,
        "error",
        "400 preflight rejected: prompt is too long",
    );

    let styles = dump(&session, &agent, &sess, &work);
    let line = styles
        .lines()
        .find(|line| line.contains("Error: 400 preflight rejected"))
        .unwrap_or_else(|| panic!("回放帧里应有错误行：{styles}"));
    assert!(
        line.contains(ERROR_RGB),
        "回放的错误行应使用 error 色（{ERROR_RGB}），实际：{line}"
    );
}

/// `aborted` / `length` 的提示同样是 `error` 色（ref 三者同一 `Text` 分支）。
#[test]
fn replayed_abort_and_truncation_notices_are_colored() {
    let (_tmp, agent, sess, work) = setup();
    let aborted = sess.join("aborted.jsonl");
    write_session(&aborted, &work, "aborted", "Request was aborted");
    let styles = dump(&aborted, &agent, &sess, &work);
    let line = styles
        .lines()
        .find(|line| line.contains("Operation aborted"))
        .unwrap_or_else(|| panic!("回放帧里应有中止提示：{styles}"));
    assert!(line.contains(ERROR_RGB), "中止提示应是 error 色：{line}");

    let truncated = sess.join("truncated.jsonl");
    write_session(&truncated, &work, "length", "");
    let styles = dump(&truncated, &agent, &sess, &work);
    let line = styles
        .lines()
        .find(|line| line.contains("Response was truncated"))
        .unwrap_or_else(|| panic!("回放帧里应有截断提示：{styles}"));
    assert!(line.contains(ERROR_RGB), "截断提示应是 error 色：{line}");
}
