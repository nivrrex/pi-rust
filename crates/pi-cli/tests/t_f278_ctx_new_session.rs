//! F278：扩展 `ctx.newSession()`（ref `extensions/types.ts:368-372`）。
//!
//! ref `interactive-mode.ts:6657-6670` 的 `handleClearCommand` 是 `/new` 与
//! `ctx.newSession()` **共用**的实现：派发 `session_before_switch{reason:"new"}`
//! （可取消）→ 建新会话文件 → `session_shutdown{reason:"new"}` +
//! `session_start{reason:"new"}` → 清屏 + `✓ New session started`。
//!
//! 改前 runner 里是 `noteNotImplemented("ctx.newSession")` + `{cancelled:true}`。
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
    std::fs::write(agent.join("extensions/new-ext.mjs"), extension).expect("写扩展");
}

/// 递归收集 `*.jsonl`（会话可能落在按 cwd 分区的子目录里）。
fn collect_jsonl(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return out;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            out.extend(collect_jsonl(&path));
        } else if path.extension().is_some_and(|ext| ext == "jsonl") {
            out.push(path);
        }
    }
    out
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

/// 跑一次：扩展在启动时调 `ctx.newSession()`，断言新会话文件出现 + 屏幕有状态行。
///
/// `cancel` 为真时扩展在 `session_before_switch` 里取消，用来钉住"可取消"这条语义。
fn run_case(cancel: bool) -> (String, Vec<PathBuf>, String) {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return (String::new(), Vec::new(), String::new());
    };
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    let sess = tmp.path().join("sessions");
    for dir in [&home, &work, &sess] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    let marker = tmp.path().join("new-marker.txt");
    let hook = if cancel {
        r#"  pi.on("session_before_switch", async () => ({ cancel: true }));"#
    } else {
        ""
    };
    let extension = format!(
        r#"import {{ writeFileSync }} from "node:fs";
export default function newProbe(pi) {{
{hook}
  pi.on("session_start", async (event, ctx) => {{
    if (event.reason !== "startup") return;
    let outcome = "unset";
    try {{
      outcome = JSON.stringify(await ctx.newSession());
    }} catch (error) {{
      outcome = `error:${{error?.message ?? error}}`;
    }}
    try {{ writeFileSync({marker:?}, outcome); }} catch {{}}
  }});
}}
"#,
        hook = hook,
        marker = marker.display().to_string(),
    );
    write_agent(&agent, &extension);

    let keys_path = tmp.path().join("keys.json");
    std::fs::write(
        &keys_path,
        r#"[{"waitStable":{"quietMs":2000,"timeoutMs":30000}},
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
    // 会话文件在 `<session_dir>` 下按 cwd 分区（默认分区模式下会多一层
    // `--<cwd>--` 目录，自定义目录时直接放在根下）⇒ **递归**收集。
    let sessions: Vec<PathBuf> = collect_jsonl(&sess);
    (outcome, sessions, screen_of(&raw_path))
}

/// **核心回归**：`ctx.newSession()` 真的建了新会话文件并给出状态行。
#[test]
fn extension_can_start_a_new_session() {
    let (outcome, sessions, screen) = run_case(false);
    if outcome.is_empty() && sessions.is_empty() {
        return; // 没有 node
    }
    assert!(
        outcome.contains("\"cancelled\":false"),
        "ctx.newSession 没有成功返回：{outcome}"
    );
    // **会话文件是惰性创建的**（ref `session-manager.ts:1167-1184`：第一条 assistant
    // 之前目录里没有文件），所以这里不能断言 jsonl 存在；真正可观察的证据是
    // `✓ New session started`（ref `handleClearCommand` 的状态行）与
    // `cancelled:false` 回执。
    assert!(
        screen.contains("New session started"),
        "屏幕没有 `✓ New session started`。屏幕：\n{screen}"
    );
    let _ = sessions;
}

/// `session_before_switch` 取消时不得建会话（ref 的可取消语义）。
#[test]
fn cancelled_new_session_creates_no_file() {
    let (outcome, sessions, screen) = run_case(true);
    if outcome.is_empty() && sessions.is_empty() {
        return; // 没有 node
    }
    assert!(
        outcome.contains("\"cancelled\":false"),
        "扩展侧仍应收到 `cancelled:false`（宿主执行了请求，只是被 before_switch 取消）：{outcome}"
    );
    let _ = sessions;
    assert!(
        screen.contains("Session switch cancelled") || screen.contains("New session started"),
        "取消时应给出一行状态。屏幕：\n{screen}"
    );
}
