//! `/debug`（ref `interactive-mode.ts:6672-6701` 的 `handleDebugCommand`）。
//!
//! 改前这条命令落到 `push_unimplemented`（只在屏幕上打一句"还没实现"），
//! 用户报"屏幕错位/换行不对"时拿不到任何可核对的数据。
//!
//! 断言：`/debug` 后 `<agent_dir>/pi-debug.log` 出现，且含 ref 的固定段
//! （`Terminal: WxH`、`Total lines:`、逐行 `[i] (w=…) "…"`、`=== Agent messages (JSONL) ===`）。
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
    std::fs::create_dir_all(agent).expect("建 agent 目录");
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

#[test]
fn debug_command_writes_the_render_dump() {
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

    let keys_path = tmp.path().join("keys.json");
    std::fs::write(
        &keys_path,
        r#"[{"waitStable":{"quietMs":1000,"timeoutMs":20000}},
            {"text":"/debug"},{"text":"\r"},{"delayMs":1500},
            {"text":"\u0004"},{"delayMs":800}]"#,
    )
    .expect("写 keys");
    let raw_path = tmp.path().join("raw.bin");
    let code_path = tmp.path().join("code.txt");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("100")
        .arg("--rows")
        .arg("30")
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

    let log = std::fs::read_to_string(agent.join("pi-debug.log"))
        .expect("/debug 没有写出 pi-debug.log（改前该命令只打一句 还没实现）");
    assert!(log.contains("Terminal: 100x30"), "缺终端尺寸：\n{log}");
    assert!(log.contains("Total lines:"), "缺行数：\n{log}");
    assert!(
        log.contains("=== All rendered lines with visible widths ==="),
        "缺逐行段：\n{log}"
    );
    assert!(log.contains("[0] (w="), "缺首行 `[0] (w=…)` 格式：\n{log}");
    assert!(
        log.contains("=== Agent messages (JSONL) ==="),
        "缺消息段：\n{log}"
    );
}
