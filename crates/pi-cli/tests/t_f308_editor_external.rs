//! F308：编辑器对话框里的 `ctrl+g` 外部编辑器（ref `extension-editor.ts:124-128`）。
//!
//! 与主编辑器同一条"交还终端 → 起编辑器 → 读回内容"的路径，改的是面板里的多行缓冲。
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

const EXT: &str = r#"export default function (pi) {
  pi.registerCommand?.("edit", {
    description: "editor probe",
    handler: async (_args, ctx) => {
      const value = await ctx.ui.editor("编辑目标", "OLD");
      pi.appendEntry("probe", { value: value ?? null });
    },
  });
}
"#;

#[test]
fn ctrl_g_edits_the_dialog_buffer() {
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
    let ext = agent.join("extensions/editor");
    std::fs::create_dir_all(&ext).expect("建扩展目录");
    std::fs::write(ext.join("index.mjs"), EXT).expect("写扩展");

    // 假编辑器：把文件改写成固定文本，并留下"被启动"的标记。
    let marker = tmp.path().join("editor-ran.txt");
    let script = tmp.path().join("fake-editor.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf 'ran' > {}\nprintf 'FROM_FAKE_EDITOR' > \"$1\"\n",
            marker.display()
        ),
    )
    .expect("写脚本");
    let external = format!("sh {}", script.display());
    std::fs::write(
        agent.join("settings.json"),
        serde_json::to_string(&serde_json::json!({
            "defaultProvider": "p",
            "defaultModel": "m",
            "externalEditor": external,
        }))
        .expect("序列化"),
    )
    .expect("写 settings");
    std::fs::write(
        agent.join("models.json"),
        r#"{"providers":{"p":{"baseUrl":"http://127.0.0.1:1/v1","api":"openai-completions","apiKey":"k","models":[{"id":"m"}]}}}"#,
    )
    .expect("写 models");

    let keys = work.join("keys.json");
    std::fs::write(
        &keys,
        r#"[{"waitStable":{"quietMs":2500,"timeoutMs":40000}},
            {"text":"/edit"},{"delayMs":300},{"text":"\r"},{"delayMs":1200},
            {"text":"\u0007"},{"delayMs":2500},
            {"text":"\r"},{"delayMs":1200},
            {"text":"\u0004"},{"delayMs":800}]"#,
    )
    .expect("写 keys");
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
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("HOME", work.join("home"))
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("pty-helper");
    assert!(status.success(), "pty-helper 应成功");

    assert!(
        marker.exists(),
        "外部编辑器应被启动（`ctrl+g` 在面板里生效）"
    );
    let mut value = serde_json::Value::Null;
    let Ok(dir) = std::fs::read_dir(&sess) else {
        panic!("会话目录");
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
            let Ok(parsed) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if parsed.get("customType").and_then(|kind| kind.as_str()) == Some("probe") {
                value = parsed
                    .get("data")
                    .and_then(|data| data.get("value"))
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
            }
        }
    }
    assert_eq!(
        value,
        serde_json::Value::String("FROM_FAKE_EDITOR".to_string()),
        "提交值应是外部编辑器改写后的内容"
    );
    assert!(node.exists());
    assert!(Path::new("/bin/sh").exists());
}
