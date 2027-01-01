//! F307：`ctx.ui.editor(title, prefill?)` 多行编辑器对话框（ref `types.ts:228`）。
//!
//! 真实使用方是已装的 `pi-handoff-gate`（`index.ts:761`：编辑目标描述）。
//! 此前 runner 里显式 `noteNotImplemented("ctx.ui.editor")` 并返回 `undefined`
//! ⇒ 扩展的"编辑"动作静默无效。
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

/// 扩展：`/edit` 打开编辑器（预填 `旧目标`），把返回值写进会话；
/// 按键脚本先输入内容再回车提交。`/edit-cancel` 走 Esc 取消。
const EXT: &str = r#"export default function (pi) {
  pi.registerCommand?.("edit", {
    description: "editor probe",
    handler: async (_args, ctx) => {
      const value = await ctx.ui.editor("编辑目标", "旧目标");
      pi.appendEntry("probe", { value: value ?? null });
    },
  });
  pi.registerCommand?.("edit-cancel", {
    description: "editor cancel probe",
    handler: async (_args, ctx) => {
      const value = await ctx.ui.editor("编辑目标", "旧目标");
      pi.appendEntry("probe", { cancelled: value === undefined });
    },
  });
}
"#;

fn prepare(agent: &Path) {
    let ext = agent.join("extensions/editor");
    std::fs::create_dir_all(&ext).expect("建扩展目录");
    std::fs::write(ext.join("index.mjs"), EXT).expect("写扩展");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"p","defaultModel":"m"}"#,
    )
    .expect("写 settings");
    std::fs::write(
        agent.join("models.json"),
        r#"{"providers":{"p":{"baseUrl":"http://127.0.0.1:1/v1","api":"openai-completions","apiKey":"k","models":[{"id":"m"}]}}}"#,
    )
    .expect("写 models");
}

fn run(work: &Path, agent: &Path, sess: &Path, script: &str) -> String {
    let keys = work.join("keys.json");
    std::fs::write(&keys, script).expect("写 keys");
    let out = work.join("raw.bin");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("110")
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
        .current_dir(work)
        .env("PI_CODING_AGENT_DIR", agent)
        .env("PI_CODING_AGENT_SESSION_DIR", sess)
        .env("HOME", work.join("home"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    std::fs::read_to_string(&out).unwrap_or_default()
}

fn probe(sess: &Path) -> serde_json::Value {
    let mut found = serde_json::Value::Null;
    let Ok(dir) = std::fs::read_dir(sess) else {
        return found;
    };
    for entry in dir.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "jsonl") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in text.lines() {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if value.get("customType").and_then(|kind| kind.as_str()) == Some("probe") {
                found = value.get("data").cloned().unwrap_or_default();
            }
        }
    }
    found
}

#[test]
fn editor_submits_multiline_text() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("cfg");
    let sess = tmp.path().join("sess");
    let work = tmp.path().join("work");
    for dir in [&agent, &sess, &work] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::create_dir_all(work.join("home")).expect("home");
    prepare(&agent);

    // 预填 `旧目标` 后追加 `X`，再 ctrl+j 换行写入 `Y`，回车提交 ⇒ "旧目标X\nY"。
    let raw = run(
        &work,
        &agent,
        &sess,
        r#"[{"waitStable":{"quietMs":2500,"timeoutMs":40000}},
            {"text":"/edit"},{"delayMs":300},{"text":"\r"},{"delayMs":1200},
            {"text":"X"},{"delayMs":300},{"raw":"\n"},{"delayMs":300},
            {"text":"Y"},{"delayMs":300},{"text":"\r"},{"delayMs":1200},
            {"text":"\u0004"},{"delayMs":800}]"#,
    );
    assert!(
        raw.contains("编辑目标"),
        "面板应显示标题（ref 的 `ExtensionEditorComponent`）"
    );
    assert_eq!(
        probe(&sess),
        serde_json::json!({ "value": "旧目标X\nY" }),
        "多行提交应带上预填内容与换行"
    );
    assert!(node.exists());
}

#[test]
fn editor_escape_cancels() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("cfg");
    let sess = tmp.path().join("sess");
    let work = tmp.path().join("work");
    for dir in [&agent, &sess, &work] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::create_dir_all(work.join("home")).expect("home");
    prepare(&agent);

    let raw = run(
        &work,
        &agent,
        &sess,
        r#"[{"waitStable":{"quietMs":2500,"timeoutMs":40000}},
            {"text":"/edit-cancel"},{"delayMs":300},{"text":"\r"},{"delayMs":1200},
            {"text":"\u001b"},{"delayMs":800},
            {"text":"\u0004"},{"delayMs":800}]"#,
    );
    assert!(raw.contains("编辑目标"), "面板应显示标题");
    assert_eq!(
        probe(&sess),
        serde_json::json!({ "cancelled": true }),
        "Esc 应取消并返回 undefined"
    );
    assert!(node.exists());
}
