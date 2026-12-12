//! F305：窗口尺寸变化时，活动的自定义组件/overlay 按新宽度重排
//! （ref 每帧按当前宽度渲染组件）。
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

/// 扩展：overlay 用 `width: "50%"`，每次渲染把宽度记进会话（`pi.appendEntry`）。
/// 50% ⇒ 100 列时 50、60 列时 30（ref 的百分比按"终端宽 - 边距"算）。
const EXT: &str = r#"export default function (pi) {
  pi.registerCommand?.("ovl", {
    description: "overlay resize probe",
    handler: async (_args, ctx) => {
      let seen = 0;
      await ctx.ui.custom(
        (ui, _theme, _kb, done) => ({
          render(width) {
            pi.appendEntry("probe", { width });
            return ["OVL"];
          },
          handleInput() {
            seen += 1;
            if (seen >= 1) done();
          },
        }),
        { overlay: true, overlayOptions: { width: "50%" } },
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

fn probe_widths(sess: &Path) -> Vec<u64> {
    let mut widths = Vec::new();
    let Ok(dir) = std::fs::read_dir(sess) else {
        return widths;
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
            if value.get("customType").and_then(|kind| kind.as_str()) != Some("probe") {
                continue;
            }
            if let Some(width) = value
                .get("data")
                .and_then(|data| data.get("width"))
                .and_then(serde_json::Value::as_u64)
            {
                widths.push(width);
            }
        }
    }
    widths
}

#[test]
fn overlay_is_rerendered_at_the_new_width_after_resize() {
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

    let keys = work.join("keys.json");
    std::fs::write(
        &keys,
        r#"[{"waitStable":{"quietMs":2500,"timeoutMs":40000}},
            {"text":"/ovl"},{"delayMs":300},{"text":"\r"},{"delayMs":1500},
            {"resize":{"cols":60,"rows":30}},{"delayMs":1500},
            {"text":"q"},{"delayMs":400},{"text":"\u0004"},{"delayMs":800}]"#,
    )
    .expect("写 keys");
    let out = work.join("raw.bin");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("100")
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
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("HOME", work.join("home"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("pty-helper");
    assert!(status.success(), "pty-helper 应成功");

    let widths = probe_widths(&sess);
    assert!(widths.contains(&50), "100 列时 50% ⇒ 50：{widths:?}");
    assert!(widths.contains(&30), "缩到 60 列后应重排成 30：{widths:?}");
    assert!(node.exists());
}
