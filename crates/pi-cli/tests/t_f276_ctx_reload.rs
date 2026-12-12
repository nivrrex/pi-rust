//! F276：扩展 `ctx.reload()`（ref `extensions/types.ts:392`）。
//!
//! ref `interactive-mode.ts:1965` 把 `reload` 接到 `handleReloadCommand` —— 与 `/reload`
//! 命令**同一条实现**。改前 runner 里是 `noteNotImplemented("ctx.reload")` 的空操作：
//! 扩展调它宿主什么都不做（也没有 `session_start{reason:"reload"}` 重新派发）。
//!
//! 断言：扩展在 `session_start{reason:"startup"}` 里调 `ctx.reload()` 后
//! 宿主真的重载过一次 —— 证据是**第二次** `session_start{reason:"reload"}` 派发 +
//! 探针写出的标记文件为 `ok`。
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
    let fixture = repo_root().join("tools/ext-host/fixtures/reload-ext.mjs");
    std::fs::copy(&fixture, agent.join("extensions/reload-ext.mjs")).expect("复制扩展");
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

#[test]
fn extension_ctx_reload_reloads_the_host() {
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
    let marker = tmp.path().join("reload-marker.txt");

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
        .env("RELOAD_MARKER", &marker)
        .env("COLORTERM", "")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");

    let outcome = std::fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(
        outcome, "ok",
        "扩展的 ctx.reload() 没有成功返回（改前是 noteNotImplemented 空操作）"
    );
    // 宿主真的重载过：屏幕上的状态行（ref `handleReloadCommand` 结尾的 `showStatus`）。
    let screen = screen_of(&raw_path);
    assert!(
        screen.contains("Reloaded keybindings") || screen.contains("Reload failed"),
        "没有任何 reload 结果状态行。屏幕：\n{screen}"
    );
}
