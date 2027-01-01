//! F279：扩展 `ctx.fork()` 与 `ctx.switchSession()`。
//!
//! ref `extensions/types.ts:374-390`；实现在 `agent-session-runtime.ts:262-288`
//! （`fork`：`position` 缺省 `"before"`，`"at"` 以该条目为叶子）与
//! `interactive-mode.ts` 的 `switchSession`（与 `/resume` 同一路径）。
//!
//! 改前 runner 里两者都是 `noteNotImplemented` + `{cancelled:true}`。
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

fn write_agent(agent: &Path, extension: &str) {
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
    std::fs::write(agent.join("extensions/ctx-ext.mjs"), extension).expect("写扩展");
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

struct Run {
    outcome: String,
    screen: String,
}

/// 跑一次：扩展在启动时执行 `body`（一段返回 Promise 的 JS），把结果 JSON 写进标记文件。
fn run_case(body: &str, with_session: bool) -> Option<Run> {
    let node = node_path()?;
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    let sess = tmp.path().join("sessions");
    for dir in [&home, &work, &sess] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    let marker = tmp.path().join("ctx-marker.txt");
    // 第二个会话文件供 `switchSession` 用。
    let other = sess.join("2026-01-01T00-00-00-000Z_other.jsonl");
    write_session(&other, &work);
    let extension = format!(
        r#"import {{ writeFileSync }} from "node:fs";
export default function ctxProbe(pi) {{
  pi.on("session_start", async (event, ctx) => {{
    if (event.reason !== "startup") return;
    let outcome = "unset";
    try {{
      const result = await (async () => {{ {body} }})();
      outcome = JSON.stringify(result ?? null);
    }} catch (error) {{
      outcome = `error:${{error?.message ?? error}}`;
    }}
    try {{ writeFileSync({marker:?}, outcome); }} catch {{}}
  }});
}}
"#,
        body = body,
        marker = marker.display().to_string(),
    );
    write_agent(&agent, &extension);

    let keys_path = tmp.path().join("keys.json");
    // 先 `ctrl+c` 清空编辑器（`switchSession` 不保证编辑器为空），再 `ctrl+d` 退出。
    std::fs::write(
        &keys_path,
        r#"[{"waitStable":{"quietMs":2000,"timeoutMs":30000}},
            {"text":"\u0003"},{"delayMs":400},
            {"text":"\u0004"},{"delayMs":1000}]"#,
    )
    .expect("写 keys");
    let raw_path = tmp.path().join("raw.bin");
    let code_path = tmp.path().join("code.txt");
    let mut command = Command::new("python3");
    command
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
        .arg(env!("CARGO_BIN_EXE_pi-rs"));
    if with_session {
        command.arg("-c");
    }
    let status = command
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("PI_NODE", &node)
        .env("HOME", &home)
        .env("OTHER_SESSION", &other)
        .env("COLORTERM", "")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    Some(Run {
        outcome: std::fs::read_to_string(&marker).unwrap_or_default(),
        screen: screen_of(&raw_path),
    })
}

/// `ctx.fork(entryId, {position:"before"})` 必须真的分叉出**新**会话文件。
#[test]
fn extension_can_fork_before_a_user_message() {
    let Some(run) = run_case(
        r#"return await ctx.fork("u2", { position: "before" });"#,
        true,
    ) else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    assert!(
        run.outcome.contains("\"cancelled\":false"),
        "ctx.fork 没有成功返回：{}",
        run.outcome
    );
    assert!(
        run.screen.contains("Forked to new session"),
        "屏幕没有 `Forked to new session`。屏幕：\n{}",
        run.screen
    );
}

/// `ctx.fork(entryId, {position:"at"})` 以该条目为叶子（任何类型都允许）。
#[test]
fn extension_can_fork_at_an_entry() {
    let Some(run) = run_case(r#"return await ctx.fork("a1", { position: "at" });"#, true) else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    assert!(
        run.outcome.contains("\"cancelled\":false"),
        "position:at 应允许任意条目类型：{}",
        run.outcome
    );
}

/// `ctx.fork` 目标不是用户消息且用默认 `before` ⇒ ref 抛 `Invalid entry ID for forking`。
#[test]
fn fork_before_requires_a_user_message() {
    let Some(run) = run_case(r#"return await ctx.fork("a1", {});"#, true) else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    assert!(
        run.outcome.contains("Invalid entry ID for forking"),
        "assistant 条目用 `before` 分叉应被拒绝：{}",
        run.outcome
    );
}

/// `ctx.switchSession(path)` 切到另一个会话文件并给 `Resumed session`。
#[test]
fn extension_can_switch_session() {
    let Some(run) = run_case(
        r#"return await ctx.switchSession(process.env.OTHER_SESSION);"#,
        false,
    ) else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    assert!(
        run.outcome.contains("\"cancelled\":false"),
        "ctx.switchSession 没有成功返回：{}",
        run.outcome
    );
    assert!(
        run.screen.contains("Resumed session"),
        "屏幕没有 `Resumed session`。屏幕：\n{}",
        run.screen
    );
}
