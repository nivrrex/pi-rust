//! F304：overlay 组件吃键盘 + `nonCapturing` + `visible` 回调。
//!
//! - ref 的 overlay 默认**捕获焦点**（按键转给组件、不进编辑器），
//!   `overlayOptions.nonCapturing: true` 时不捕获；
//! - `overlayOptions.visible(w, h)` 在打开时按真实终端尺寸评估，false 则不显示。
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

/// 扩展：overlay 组件把收到的按键用 `pi.appendEntry` 记进会话（`.mjs` 里没有 `require`，
/// 用 appendEntry 比写文件可靠）；`/ovl-hidden` 用 `visible: () => false`。
const EXT: &str = r#"export default function (pi) {
  pi.registerCommand?.("ovl", {
    description: "overlay input probe",
    handler: async (_args, ctx) => {
      let seen = 0;
      await ctx.ui.custom(
        (ui, _theme, _kb, done) => ({
          render() { return ["OVL"]; },
          handleInput(key) {
            pi.appendEntry("probe", { key: String(key) });
            seen += 1;
            if (seen >= 2) done();
          },
        }),
        { overlay: true },
      );
      pi.appendEntry("probe", { phase: "end" });
    },
  });
  pi.registerCommand?.("ovl-hidden", {
    description: "overlay visible=false probe",
    handler: async (_args, ctx) => {
      await ctx.ui.custom(
        () => ({ render() { return ["SHOULD-NOT-SHOW"]; }, handleInput() {} }),
        { overlay: true, overlayOptions: { visible: () => false } },
      );
    },
  });
}
"#;

fn prepare(agent: &Path) {
    let ext = agent.join("extensions/ovl");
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

fn probe_entries(sess: &Path) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir(sess) else {
        return out;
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
                out.push(value.get("data").cloned().unwrap_or_default());
            }
        }
    }
    out
}

fn run(work: &Path, agent: &Path, sess: &Path, log: &Path, script: &str) -> String {
    let keys = work.join("keys.json");
    std::fs::write(&keys, script).expect("写 keys");
    let out = work.join("raw.bin");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("120")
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
        .env("PI_EXT_TEST_LOG", log)
        .env("HOME", work.join("home"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    std::fs::read_to_string(&out).unwrap_or_default()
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

#[test]
fn overlay_receives_keys_until_escape_closes_it() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let (tmp, agent, sess, work) = setup();
    let log = tmp.path().join("events.log");
    let _raw = run(
        &work,
        &agent,
        &sess,
        &log,
        r#"[{"waitStable":{"quietMs":2500,"timeoutMs":40000}},
            {"text":"/ovl"},{"delayMs":300},{"text":"\r"},{"delayMs":1200},
            {"text":"x"},{"delayMs":400},{"text":"y"},{"delayMs":800},
            {"text":"\u0004"},{"delayMs":800}]"#,
    );
    let entries = probe_entries(&sess);
    let keys: Vec<String> = entries
        .iter()
        .filter_map(|data| {
            data.get("key")
                .and_then(|key| key.as_str())
                .map(str::to_string)
        })
        .collect();
    assert!(
        keys.contains(&"x".to_string()) && keys.contains(&"y".to_string()),
        "overlay 应收到按键：{entries:?}"
    );
    assert!(
        entries
            .iter()
            .any(|data| data.get("phase").and_then(|p| p.as_str()) == Some("end")),
        "两个按键后组件应关闭：{entries:?}"
    );
    assert!(node.exists());
}

#[test]
fn invisible_overlay_is_not_shown() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let (tmp, agent, sess, work) = setup();
    let log = tmp.path().join("events.log");
    let raw = run(
        &work,
        &agent,
        &sess,
        &log,
        r#"[{"waitStable":{"quietMs":2500,"timeoutMs":40000}},
            {"text":"/ovl-hidden"},{"delayMs":300},{"text":"\r"},{"delayMs":2000},
            {"text":"\u0004"},{"delayMs":800}]"#,
    );
    assert!(
        !raw.contains("SHOULD-NOT-SHOW"),
        "`visible: () => false` 时不应显示 overlay"
    );
    // 反向锚点：同一扩展的 `/ovl` 能显示 ⇒ 扩展确实加载了，这里的"不显示"才有意义。
    let shown = run(
        &work,
        &agent,
        &sess,
        &log,
        r#"[{"waitStable":{"quietMs":2500,"timeoutMs":40000}},
            {"text":"/ovl"},{"delayMs":300},{"text":"\r"},{"delayMs":1500},
            {"text":"q"},{"delayMs":400},{"text":"q"},{"delayMs":800},
            {"text":"\u0004"},{"delayMs":800}]"#,
    );
    assert!(shown.contains("OVL"), "对照组应显示 overlay");
    assert!(node.exists());
}
