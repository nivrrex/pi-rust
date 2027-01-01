//! `app.editor.external`（`ctrl+g`）的端到端验证。
//!
//! ref `interactive-mode.ts:3006` → `handleOpenExternalEditor` `:4436-4448`：
//! 把当前输入写进临时 `prompt.md`、起配置的编辑器、退出码 0 时读回内容。
//!
//! 改前 `ctrl+g` 在 TUI 里**什么都不做**（动作没有实现，按键被丢弃）。
//!
//! 用假编辑器（`sh <script>`，脚本把 `$1` 改写成固定文本）验证：
//! 1. 编辑器真的被启动（脚本写了一个标记文件）；
//! 2. 编辑器改过的内容进入了输入框（屏幕上出现该文本）。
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

/// 去 ANSI 的可见屏幕。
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

/// **核心回归**：`ctrl+g` 起外部编辑器并把内容读回编辑器。
#[test]
fn ctrl_g_opens_the_external_editor_and_reads_it_back() {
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

    // 假编辑器：记录"被启动"的标记，并把 prompt.md 改写成固定文本。
    let marker = tmp.path().join("editor-ran.txt");
    let script = tmp.path().join("fake-editor.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf 'ran' > {}\nprintf 'EXTERNALLY_EDITED' > \"$1\"\n",
            marker.display()
        ),
    )
    .expect("写脚本");
    // settings 里指定编辑器命令（ref `getExternalEditorCommand` 的**最高优先级**）。
    let mut settings: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(agent.join("settings.json")).expect("读 settings"),
    )
    .expect("解析 settings");
    settings["externalEditor"] = serde_json::Value::String(format!("sh {}", script.display()));
    std::fs::write(
        agent.join("settings.json"),
        serde_json::to_string(&settings).expect("序列化"),
    )
    .expect("写 settings");

    let keys_path = tmp.path().join("keys.json");
    // `ctrl+c` 先清空编辑器：`ctrl+d` 在输入非空时是"向后删字符"
    // （ref `tui/src/keybindings.ts:120-122`），只有空编辑器才退出。
    std::fs::write(
        &keys_path,
        r#"[{"waitStable":{"quietMs":1200,"timeoutMs":60000}},
            {"text":"hello"},{"delayMs":300},
            {"text":"\u0007"},{"delayMs":2500},
            {"text":"\u0003"},{"delayMs":400},
            {"text":"\u0004"},{"delayMs":1000}]"#,
    )
    .expect("写 keys");
    let raw_path = tmp.path().join("raw.bin");
    let code_path = tmp.path().join("code.txt");
    let dump = tmp.path().join("steps");
    std::fs::create_dir_all(&dump).expect("建 dump");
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
        .arg("--marks")
        .arg(dump.join("marks.jsonl"))
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("PI_NODE", &node)
        .env("HOME", &home)
        // 确认 `settings.externalEditor` 真的优先于环境变量：给它一个必然失败的 `$EDITOR`。
        .env("EDITOR", "false")
        .env("VISUAL", "false")
        .env("COLORTERM", "")
        .env("LANG", "zh_CN.UTF-8")
        .env("LC_ALL", "zh_CN.UTF-8")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");

    assert!(
        marker.is_file(),
        "外部编辑器没有被启动（ctrl+g 没有实现或 settings.externalEditor 没生效）"
    );
    let screen = screen_of(&raw_path);
    assert!(
        screen.contains("EXTERNALLY_EDITED"),
        "编辑器改过的内容没有回到输入框。屏幕：\n{screen}"
    );
}

/// `app.models.reorderDown`（`alt+down`）必须能到达 `/scoped-models` 面板。
///
/// 改前 `alt+down` 落到 `HistoryNext`（历史下一条），面板按 `app.models.*` 的默认键
/// 重排**没有键可用**（只有 `ctrl+left/right` 这条非 ref 默认键）。
///
/// 这里断言**按键映射层**：`alt+↓` 产生 `ReorderDown`，而 `alt+↑` 仍是 `Dequeue`
/// （ref `keybindings.ts:137-139` 与 `:202-205` 各管一件事）。
#[test]
fn alt_down_maps_to_reorder_down() {
    use pi_cli::tui::map_key_sequence;
    assert_eq!(
        map_key_sequence("\u{1b}[1;3B"),
        Some(pi_tui::TuiEvent::ReorderDown),
        "alt+↓ 应映射成 app.models.reorderDown"
    );
    assert_eq!(
        map_key_sequence("\u{1b}[1;3A"),
        Some(pi_tui::TuiEvent::Dequeue),
        "alt+↑ 仍是 app.message.dequeue"
    );
}
