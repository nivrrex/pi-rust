//! F309：`ExtensionUIDialogOptions`（ref `types.ts:102-107`）的 `signal` / `confirm` 正文。
//!
//! - `signal` 中止时**关闭已打开的对话框**并解析成 `undefined`
//!   （真实使用方：`pi-secrets` 远程审批先答则关掉本地框、`pi-interact`）；
//! - `confirm(title, message, opts?)` 的 `message` 要显示在面板里。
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

/// `/abort-dialog`：先开一个 input 对话框，800ms 后 abort signal；把结果写进会话。
const EXT: &str = r#"export default function (pi) {
  pi.registerCommand?.("abort-dialog", {
    description: "signal probe",
    handler: async (_args, ctx) => {
      const controller = new AbortController();
      setTimeout(() => controller.abort(), 800);
      const value = await ctx.ui.input("请输入", "占位", { signal: controller.signal });
      pi.appendEntry("probe", { value: value === undefined ? "undefined" : String(value) });
    },
  });
  pi.registerCommand?.("confirm-dialog", {
    description: "confirm message probe",
    handler: async (_args, ctx) => {
      const answer = await ctx.ui.confirm("确认标题", "正文一行");
      pi.appendEntry("probe", { answer: Boolean(answer) });
    },
  });
}
"#;

fn prepare(agent: &Path) {
    let ext = agent.join("extensions/dialog");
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

fn setup() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("cfg");
    let sess = tmp.path().join("sess");
    let work = tmp.path().join("work");
    for dir in [&agent, &sess, &work] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::create_dir_all(work.join("home")).expect("home");
    prepare(&agent);
    (tmp, agent, sess, work)
}

/// signal 中止 ⇒ 对话框关闭、结果为 `undefined`（不需要用户按键）。
#[test]
fn aborting_the_signal_dismisses_the_dialog() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let (_tmp, agent, sess, work) = setup();
    let raw = run(
        &work,
        &agent,
        &sess,
        r#"[{"waitStable":{"quietMs":2500,"timeoutMs":40000}},
            {"text":"/abort-dialog"},{"delayMs":300},{"text":"\r"},{"delayMs":2500},
            {"text":"\u0004"},{"delayMs":800}]"#,
    );
    assert!(raw.contains("请输入"), "对话框应先打开");
    assert_eq!(
        probe(&sess),
        serde_json::json!({ "value": "undefined" }),
        "signal 中止后应解析为 undefined"
    );
    assert!(node.exists());
}

/// `confirm(title, message)` 的正文要显示。
#[test]
fn confirm_renders_its_message() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let (_tmp, agent, sess, work) = setup();
    let raw = run(
        &work,
        &agent,
        &sess,
        r#"[{"waitStable":{"quietMs":2500,"timeoutMs":40000}},
            {"text":"/confirm-dialog"},{"delayMs":300},{"text":"\r"},{"delayMs":1200},
            {"text":"\r"},{"delayMs":1000},
            {"text":"\u0004"},{"delayMs":800}]"#,
    );
    assert!(raw.contains("确认标题"), "应显示标题");
    assert!(raw.contains("正文一行"), "应显示 message 正文");
    assert_eq!(
        probe(&sess),
        serde_json::json!({ "answer": true }),
        "回车应返回 true"
    );
    assert!(node.exists());
}
