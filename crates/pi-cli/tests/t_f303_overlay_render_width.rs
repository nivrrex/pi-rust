//! F303：overlay 组件按**解析后的盒宽**渲染（ref `tui.ts:1299-1310`）。
//!
//! 之前 runner 固定 `component.render(80)`，`overlayOptions.width` 只影响合成时的
//! 裁剪/补齐；现在渲染前先问宿主拿终端宽度，按
//! `width ?? min(80, availWidth)` → `minWidth` → 夹到可用宽 解析后渲染。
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

/// 扩展：`custom` 组件把收到的渲染宽度写进日志（`PI_EXT_TEST_LOG`）。
const EXT: &str = r#"export default function (pi) {
  pi.registerCommand?.("ovl", {
    description: "overlay width probe",
    handler: async (_args, ctx) => {
      await ctx.ui.custom(
        () => ({
          render(width) {
            const line = `W=${width}`;
            return [line];
          },
          handleInput() {},
        }),
        { overlay: true, overlayOptions: { width: 40 } },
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

/// 在 pty 里跑 TUI，输入 `/ovl` 触发 overlay，返回原始字节流。
fn run(work: &Path, agent: &Path, sess: &Path, log: &Path) -> String {
    let keys = work.join("keys.json");
    std::fs::write(
        &keys,
        r#"[{"waitStable":{"quietMs":2500,"timeoutMs":40000}},
            {"text":"/ovl"},{"delayMs":300},{"text":"\r"},{"delayMs":1500},
            {"text":"\u001b"},{"delayMs":300},{"text":"\u0004"},{"delayMs":800}]"#,
    )
    .expect("写 keys");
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

#[test]
fn overlay_renders_at_the_resolved_width() {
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
    let log = tmp.path().join("events.log");

    let raw = run(&work, &agent, &sess, &log);
    // 组件收到的是 `overlayOptions.width = 40`，而不是固定 80。
    assert!(
        raw.contains("W=40"),
        "overlay 组件应按解析宽度 40 渲染：{}",
        &raw[..raw.len().min(400)]
    );
    assert!(!raw.contains("W=80"), "不应再固定按 80 列渲染");
    assert!(node.exists());
}
