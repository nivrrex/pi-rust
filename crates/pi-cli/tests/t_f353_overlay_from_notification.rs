//! F353：扩展在**通知处理器**里调用宿主 UI 必须能拿到应答（`ctx.ui.custom` 的 overlay）。
//!
//! 真机/golden 证据：`T95-overlay`（扩展在 `session_start` 里 `ctx.ui.custom(..., {overlay:true})`
//! 画三行 `OVL-A/B/C`）在修复前 `waitScreen("OVL-A")` 40 s 超时，原始流里只有启动屏。
//!
//! 根因：宿主**只在"自己正在等某个请求的应答"时读帧**（`ExtHost::call_with_timeout` 的循环），
//! 而 `session_start` 这类**通知**派发完就没人读了 ⇒ runner 的 `host.ui.custom.open`
//! 永远等不到应答，`ctx.ui.custom` 挂死（`custom:before-send` 之后没有下文）。
//!
//! 修法：actor 线程在空闲窗口（`recv_timeout` 超时）里调用
//! `ExtHost::service_inbound_once`，非阻塞地服务一条入站帧。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn has_node() -> bool {
    Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn screen_of(raw: &Path) -> String {
    let text = String::from_utf8_lossy(&std::fs::read(raw).unwrap_or_default()).to_string();
    let mut out = String::new();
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
        out.push(if ch == '\r' || ch == '\n' { '\n' } else { ch });
    }
    out
}

/// `session_start` 里开一个 overlay（3 秒后自行关闭），屏幕应出现 `OVL-A`。
#[test]
fn overlay_opened_from_session_start_renders() {
    if !has_node() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    let tmp = std::env::temp_dir().join(format!(
        "pi-rs-overlay-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    let agent = tmp.join("agent");
    let ext = agent.join("extensions/ov");
    let sess = tmp.join("sessions");
    let work = tmp.join("work");
    let home = tmp.join("home");
    for dir in [&ext, &sess, &work, &home] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::write(
        ext.join("package.json"),
        r#"{"name":"ov","main":"index.js"}"#,
    )
    .expect("写 package.json");
    std::fs::write(
        ext.join("index.js"),
        r#"export default function ov(pi) {
  pi.on("session_start", (_e, ctx) => {
    void ctx.ui.custom((_tui, theme, _kb, done) => {
      const timer = setTimeout(() => done(undefined), 3000);
      return {
        render: () => [theme.fg("accent", "OVL-A")],
        handleInput() {},
        invalidate() {},
        dispose() { clearTimeout(timer); },
      };
    }, { overlay: true });
  });
}
"#,
    )
    .expect("写扩展");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"openai-completions","defaultModel":"mock-model"}"#,
    )
    .expect("写 settings");
    std::fs::write(
        agent.join("models.json"),
        r#"{"providers":{"openai-completions":{"baseUrl":"http://127.0.0.1:1/v1",
            "api":"openai-completions","apiKey":"k",
            "models":[{"id":"mock-model","input":["text"],"contextWindow":128000}]}}}"#,
    )
    .expect("写 models");
    let keys = tmp.join("keys.json");
    std::fs::write(
        &keys,
        r#"[{"waitStable":{"quietMs":1500,"timeoutMs":30000}},{"delayMs":1500},{"mark":"m1"},
            {"text":"\u001b"},{"delayMs":250},
            {"text":"\u0003"},{"delayMs":300},{"text":"\u0004"},{"delayMs":900}]"#,
    )
    .expect("写 keys");
    let raw = tmp.join("raw.bin");
    let code = tmp.join("code.txt");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("100")
        .arg("--rows")
        .arg("30")
        .arg("--exit-code-file")
        .arg(&code)
        .arg("--out")
        .arg(&raw)
        .arg("--script")
        .arg(&keys)
        .arg("--marks")
        .arg(tmp.join("marks.jsonl"))
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("HOME", &home)
        .env("COLORTERM", "")
        .env("LANG", "zh_CN.UTF-8")
        .env("LC_ALL", "zh_CN.UTF-8")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    let screen = screen_of(&raw);
    let _ = std::fs::remove_dir_all(&tmp);
    assert!(
        screen.contains("OVL-A"),
        "扩展在 session_start 里开的 overlay 必须渲染出来（改前挂死在 host.ui.custom.open）。屏幕：\n{screen}"
    );
}
