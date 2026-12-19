//! F280：`tui.editor.jumpForward` / `jumpBackward`（`ctrl+]` / `ctrl+alt+]`）。
//!
//! ref `tui/src/components/editor.ts:968-974`（进入跳转模式）+ `:694-715`
//! （下一个可打印按键是目标字符）+ `:2135-2162`（`jumpToChar` 逐行查找）。
//!
//! 改前这两个动作在 pi-rs 里**完全没有实现**：`keybindings.rs` 有定义、
//! `action_event` 没有映射，按键被丢弃。
//!
//! 断言方式：输入 `a-b-c` → `ctrl+a` 回行首 → `ctrl+]` → 目标字符 `-` → 插 `X`。
//! ref 的 `jumpToChar` 把光标**放在目标字符上**（`editor.ts:2157-2159` 的
//! `setCursorCol(idx)`），所以结果是 `aX-b-c`（X 插在 `-` 之前）。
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
fn ctrl_bracket_jumps_to_the_next_character() {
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
    // 输入 `a-b-c` → 行首（`ctrl+a`，让光标不在末尾）→ `ctrl+]` →
    // 目标字符 `-` → 插 `X` 暴露光标位置（ref 把光标放在目标字符上）。
    //
    // ref 的 `jumpToChar`（`editor.ts:2147-2153`）从**光标之后**开始找，
    // 光标在末尾时向前找不到任何字符（这是 ref 的行为，不是缺陷）。
    std::fs::write(
        &keys_path,
        r#"[{"waitStable":{"quietMs":1200,"timeoutMs":30000}},
            {"text":"a-b-c"},{"delayMs":300},
            {"text":"\u0001"},{"delayMs":300},
            {"text":"\u001d"},{"delayMs":800},
            {"text":"-"},{"delayMs":300},
            {"text":"X"},{"delayMs":600},
            {"text":"\u0003"},{"delayMs":300},
            {"text":"\u0004"},{"delayMs":900}]"#,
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

    let screen = screen_of(&raw_path);
    assert!(
        screen.contains("aX-b-c"),
        "`ctrl+]` + `-` 应把光标移到第一个 `-`（得到 `aX-b-c`）。屏幕：\n{screen}"
    );
}
