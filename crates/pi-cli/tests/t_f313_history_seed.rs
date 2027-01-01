//! F313：`-c` / `/resume` 之后 ↑/↓ 要能翻到**会话里的历史输入**。
//!
//! ref `interactive-mode.ts:4060`：`renderInitialMessages()` 调
//! `renderSessionEntries(..., { populateHistory: true })`，其中
//! `editor.addToHistory(textContent)`（`:3818-3819`）把用户消息灌进编辑器历史。
//! pi-rs 此前完全没有这一步 ⇒ `-c` 之后 ↑ 只能翻到本次进程里输入过的内容。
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

fn write_session(path: &Path, cwd: &Path) {
    let lines = [
        serde_json::json!({
            "type": "session", "id": "s1", "parentId": serde_json::Value::Null,
            "timestamp": "2026-01-01T00:00:00Z", "cwd": cwd.display().to_string(), "version": 3,
        }),
        serde_json::json!({
            "type": "message", "id": "u1", "parentId": "s1", "timestamp": "2026-01-01T00:00:01Z",
            "message": { "role": "user", "content": [{ "type": "text", "text": "第一条历史输入" }] },
        }),
        serde_json::json!({
            "type": "message", "id": "a1", "parentId": "u1", "timestamp": "2026-01-01T00:00:02Z",
            "message": {
                "role": "assistant", "content": [{ "type": "text", "text": "ok" }],
                "api": "openai-completions", "provider": "p", "model": "m",
                "usage": { "input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0,
                           "totalTokens": 2,
                           "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0} },
                "stopReason": "stop", "timestamp": 0,
            },
        }),
        serde_json::json!({
            "type": "message", "id": "u2", "parentId": "a1", "timestamp": "2026-01-01T00:00:03Z",
            "message": { "role": "user", "content": [{ "type": "text", "text": "第二条历史输入" }] },
        }),
    ];
    let text = lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(path, text + "\n").expect("写会话");
}

/// 起 TUI，按两次 ↑，返回 `PI_TUI_STYLE_DUMP` 的内容（逐帧的屏幕行）。
fn run(session: &Path, agent: &Path, sess: &Path, work: &Path) -> String {
    let keys = work.join("keys.json");
    // 先等首屏稳定，然后 ↑（翻到最近一条）、再 ↑（更早一条），最后清空退出。
    std::fs::write(
        &keys,
        r#"[{"waitStable":{"quietMs":2000,"timeoutMs":30000}},
            {"raw":"\u001b[A"},{"delayMs":400},
            {"raw":"\u001b[A"},{"delayMs":600},
            {"text":"\u0003"},{"delayMs":300},
            {"text":"\u0004"},{"delayMs":600}]"#,
    )
    .expect("写 keys");
    let out = work.join("raw.bin");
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
        .arg(&out)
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
    let _ = out;
    std::fs::read_to_string(&styles).unwrap_or_default()
}

/// 某一帧里 `needle` 出现的次数（帧之间用 `=== frame …` 分隔）。
fn max_occurrences_in_a_frame(dump: &str, needle: &str) -> usize {
    dump.split("=== frame")
        .map(|frame| frame.matches(needle).count())
        .max()
        .unwrap_or(0)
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

/// 核心回归：`-c`（这里用 `--session`）之后 ↑ 能翻出会话里的最后一条用户输入。
#[test]
fn arrow_up_recalls_session_history_after_resume() {
    let (_tmp, agent, sess, work) = setup();
    let session = sess.join("s.jsonl");
    write_session(&session, &work);

    let dump = run(&session, &agent, &sess, &work);
    // 判别依据：会话区里**本来就有**这条消息（回放），所以只看"出现过"会假通过。
    // 灌进历史后，↑ 会让它**同时**出现在编辑器 → 同一帧里出现 2 次。
    let recalled = max_occurrences_in_a_frame(&dump, "第二条历史输入");
    assert_eq!(
        recalled, 2,
        "↑ 后该文本应同时出现在会话区与编辑器（同帧 2 次），实际 {recalled} 次。\n{dump}"
    );
    let older = max_occurrences_in_a_frame(&dump, "第一条历史输入");
    assert!(
        older >= 1,
        "第二次 ↑ 应能翻到更早的一条（同帧出现即说明进了编辑器）"
    );
}
