//! F297：JPEG 工具结果在 Kitty 终端上先转 PNG 再画（ref `tool-execution.ts:215-241`）。
//!
//! 验证整条链路：会话里的 `toolResult` 图片块 → `TranscriptItem::Image` → 按能力渲染：
//! - `PI_IMAGE_PROTOCOL=kitty` ⇒ 终端字节流里出现 `ESC_G a=T,f=100,q=2,…` 且带 `i=`；
//! - `PI_IMAGE_PROTOCOL=none` ⇒ 出现 ref 的文字回退 `[Image: [image/png] 1x1]`。
//!
//! 本机没有 Kitty/iTerm2 终端，所以用**环境覆盖**强制走图形分支，断言的是编码层与
//! 行数（目视效果无法在本机验证，见 `LIMITATIONS.md`）。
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

/// 4×2 JPEG（fixtures/images/pic-4x2.jpg）的 base64。
fn jpeg_base64() -> String {
    use std::io::Read as _;
    let path = repo_root().join("fixtures/images/pic-4x2.jpg");
    let mut bytes = Vec::new();
    std::fs::File::open(&path)
        .expect("打开 JPEG 夹具")
        .read_to_end(&mut bytes)
        .expect("读 JPEG 夹具");
    pi_core::tools::read::base64_encode(&bytes)
}

/// 会话：user → assistant（带一个 read 工具调用）→ toolResult（图片）。
fn write_session(path: &Path, cwd: &Path) {
    let header = serde_json::json!({
        "type": "session",
        "id": "s0",
        "parentId": serde_json::Value::Null,
        "timestamp": "2026-01-01T00:00:00Z",
        "cwd": cwd.display().to_string(),
        "version": 3,
    });
    let user = serde_json::json!({
        "type": "message",
        "id": "u1",
        "parentId": "s0",
        "timestamp": "2026-01-01T00:00:00Z",
        "message": { "role": "user", "content": [{ "type": "text", "text": "看图" }] },
    });
    let assistant = serde_json::json!({
        "type": "message",
        "id": "a1",
        "parentId": "u1",
        "timestamp": "2026-01-01T00:00:00Z",
        "message": {
            "role": "assistant",
            "content": [{
                "type": "toolCall",
                "id": "call_img",
                "name": "read",
                "arguments": { "path": "pic.png" },
            }],
            "api": "openai-completions",
            "provider": "p",
            "model": "m",
            "usage": { "input": 10, "output": 5, "cacheRead": 0, "cacheWrite": 0,
                       "totalTokens": 15,
                       "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0 } },
            "stopReason": "toolUse",
            "timestamp": 0,
        },
    });
    let result = serde_json::json!({
        "type": "message",
        "id": "r1",
        "parentId": "a1",
        "timestamp": "2026-01-01T00:00:00Z",
        "message": {
            "role": "toolResult",
            "toolCallId": "call_img",
            "toolName": "read",
            "content": [{
                "type": "image",
                "data": jpeg_base64(),
                "mimeType": "image/jpeg",
            }],
            "isError": false,
            "timestamp": 0,
        },
    });
    let lines = [header, user, assistant, result]
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    std::fs::write(path, lines.join("\n") + "\n").expect("写会话");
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

fn run(protocol: &str) -> Option<String> {
    let node = node_path()?;
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    let sess = tmp.path().join("sessions");
    for dir in [&home, &work, &sess] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    write_agent(&agent);
    write_session(&sess.join("s.jsonl"), &work);

    let keys = tmp.path().join("keys.json");
    // 只等首屏稳定，然后退出（重放路径不需要发消息）。
    std::fs::write(
        &keys,
        r#"[{"waitStable":{"quietMs":2500,"timeoutMs":30000}},
            {"text":"\u0004"},{"delayMs":800}]"#,
    )
    .expect("写 keys");
    let raw_path = tmp.path().join("raw.bin");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("100")
        .arg("--rows")
        .arg("30")
        .arg("--exit-code-file")
        .arg(tmp.path().join("code.txt"))
        .arg("--out")
        .arg(&raw_path)
        .arg("--script")
        .arg(&keys)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("-c")
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("PI_NODE", &node)
        .env("HOME", &home)
        .env("PI_IMAGE_PROTOCOL", protocol)
        .env("COLORTERM", "")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    Some(std::fs::read_to_string(&raw_path).unwrap_or_default())
}

/// JPEG 工具结果：Kitty 分支必须先转 PNG，转换后仍应画出（`f=100` 序列存在）。
#[test]
fn replayed_jpeg_is_converted_and_drawn_on_kitty() {
    let Some(raw) = run("kitty") else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    assert!(
        raw.contains("\u{1b}_Ga=T,f=100,q=2"),
        "应输出 Kitty 传输序列（PI_IMAGE_PROTOCOL=kitty）"
    );
    assert!(raw.contains(",i="), "Kitty 序列应带 image id");
    assert!(
        !raw.contains("[Image: [image/jpeg]"),
        "有图形能力时不应出现文字回退"
    );
}

/// 无图形能力：JPEG 原样回退成文字（不做转换）。
#[test]
fn replayed_jpeg_falls_back_to_text_without_images() {
    let Some(raw) = run("none") else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    assert!(
        raw.contains("[Image: [image/jpeg] 4x2]"),
        "无图形能力时应回落 `[Image: [image/jpeg] 4x2]`"
    );
    assert!(
        !raw.contains("\u{1b}_Ga=T,f=100,q=2"),
        "无图形能力时不应输出 Kitty 序列"
    );
}
