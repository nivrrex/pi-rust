//! F277：扩展 `ctx.navigateTree()`（ref `extensions/types.ts:380-385`）。
//!
//! ref `interactive-mode.ts:1941-1959`：`navigateTree` 之后
//! `chatContainer.clear()` + `renderInitialMessages()`，把目标用户消息回填编辑器，
//! 并给一行 `Navigated to selected point`；规则在 `agent-session.ts:3711-3726`
//! （目标是 user 消息 ⇒ 新叶子是它的 parent，正文进编辑器）。
//!
//! 改前 runner 里是 `noteNotImplemented("ctx.navigateTree")` + `{cancelled:true}`：
//! 调用方看不出任何差别，会话也没动。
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

fn node_path() -> Option<PathBuf> {
    let output = Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

/// 两问两答的会话（一行一个 entry，父链连续）。
fn write_session(path: &Path, cwd: &Path) {
    let header = serde_json::json!({
        "type": "session",
        "id": "s0",
        "parentId": serde_json::Value::Null,
        "timestamp": "2026-01-01T00:00:00Z",
        "cwd": cwd.display().to_string(),
        "version": 3,
    });
    let mut lines = vec![header.to_string()];
    let mut parent = "s0".to_string();
    for turn in 1..=2 {
        let user_id = format!("u{turn}");
        lines.push(
            serde_json::json!({
                "type": "message",
                "id": user_id,
                "parentId": parent,
                "timestamp": "2026-01-01T00:00:00Z",
                "message": { "role": "user", "content": [{ "type": "text", "text": format!("第{turn}问") }] },
            })
            .to_string(),
        );
        let assistant_id = format!("a{turn}");
        lines.push(
            serde_json::json!({
                "type": "message",
                "id": assistant_id,
                "parentId": user_id,
                "timestamp": "2026-01-01T00:00:00Z",
                "message": {
                    "role": "assistant",
                    "content": [{ "type": "text", "text": format!("第{turn}答") }],
                    "api": "openai-completions",
                    "provider": "p",
                    "model": "m",
                    "usage": { "input": 10, "output": 5, "cacheRead": 0, "cacheWrite": 0,
                               "totalTokens": 15,
                               "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0 } },
                    "stopReason": "stop",
                    "timestamp": 0,
                },
            })
            .to_string(),
        );
        parent = assistant_id;
    }
    std::fs::write(path, lines.join("\n") + "\n").expect("写会话");
}

fn write_agent(agent: &Path) {
    std::fs::create_dir_all(agent.join("extensions")).expect("建目录");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"theme":"dark","defaultProvider":"p","defaultModel":"m"}"#,
    )
    .expect("写 settings");
    std::fs::write(
        agent.join("models.json"),
        r#"{"providers":{"p":{"baseUrl":"http://127.0.0.1:1/v1","api":"openai-completions","apiKey":"DUMMY","models":[{"id":"m"}]}}}"#,
    )
    .expect("写 models");
    std::fs::write(
        agent.join("auth.json"),
        r#"{"p":{"type":"api_key","key":"DUMMY"}}"#,
    )
    .expect("写 auth");
}

fn screen_of(raw: &Path) -> String {
    let bytes = std::fs::read(raw).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                let _ = chars.next();
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            } else if chars.peek() == Some(&']') {
                let _ = chars.next();
                for next in chars.by_ref() {
                    if next == '\u{7}' {
                        break;
                    }
                }
            }
            continue;
        }
        if ch == '\r' || ch == '\n' {
            out.push('\n');
            continue;
        }
        out.push(ch);
    }
    out
}

/// **核心回归**：扩展调 `ctx.navigateTree("u2")` 后，编辑器里出现 `第2问`
/// （ref 的 `editorText`），屏幕出现 `Navigated to selected point`。
#[test]
fn extension_can_navigate_the_tree() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    let sess = tmp.path().join("sessions");
    for dir in [&home, &work, &sess] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    write_agent(&agent);
    let session_path = sess.join("2026-01-01T00-00-00-000Z_nav.jsonl");
    write_session(&session_path, &work);
    let marker = tmp.path().join("nav-marker.txt");
    std::fs::write(
        agent.join("extensions/nav-ext.mjs"),
        format!(
            r#"import {{ writeFileSync }} from "node:fs";
export default function navProbe(pi) {{
  pi.on("session_start", async (event, ctx) => {{
    if (event.reason !== "startup") return;
    let outcome = "unset";
    try {{
      const result = await ctx.navigateTree("u2", {{ summarize: false }});
      outcome = JSON.stringify(result);
    }} catch (error) {{
      outcome = `error:${{error?.message ?? error}}`;
    }}
    try {{ writeFileSync({marker:?}, outcome); }} catch {{}}
  }});
}}
"#,
            marker = marker.display().to_string(),
        ),
    )
    .expect("写扩展");

    let keys_path = tmp.path().join("keys.json");
    std::fs::write(
        &keys_path,
        // `ctrl+c` 先清空编辑器：导航会把目标用户消息回填进来，
        // 而 `ctrl+d` 在输入非空时是"向后删字符"而不是退出。
        r#"[{"waitStable":{"quietMs":2000,"timeoutMs":30000}},
            {"text":"\u0003"},{"delayMs":400},
            {"text":"\u0004"},{"delayMs":1000}]"#,
    )
    .expect("写 keys");
    let raw_path = tmp.path().join("raw.bin");
    let code_path = tmp.path().join("code.txt");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("110")
        .arg("--rows")
        .arg("40")
        .arg("--exit-code-file")
        .arg(&code_path)
        .arg("--out")
        .arg(&raw_path)
        .arg("--script")
        .arg(&keys_path)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("-c")
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("PI_NODE", &node)
        .env("HOME", &home)
        .env("COLORTERM", "")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");

    let outcome = std::fs::read_to_string(&marker).unwrap_or_default();
    assert!(
        outcome.contains("\"cancelled\":false"),
        "ctx.navigateTree 没有成功返回：{outcome}"
    );
    let screen = screen_of(&raw_path);
    assert!(
        screen.contains("Navigated to selected point"),
        "屏幕没有导航状态行。屏幕：\n{screen}"
    );
    assert!(
        screen.contains("第2问"),
        "目标用户消息没有回填编辑器。屏幕：\n{screen}"
    );
}
