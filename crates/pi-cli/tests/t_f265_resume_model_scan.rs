//! F265：`-c` 恢复时模型快照不能对每个模型重复扫描注册表。
//!
//! 回归前 `all_available_models` 的 JSON 构造对每个 ModelChoice 调
//! `model_is_reasoning`（内部重新读 models.json + 目录 + collect_models），
//! 28 个模型就把 `pre_writer → writer_open_begin` 拖到约 11 秒。
//! 本用例用 100 个模型把该段限制在 3 秒内。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::path::{Path, PathBuf};
use std::process::Command;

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

fn prepare(agent: &Path, work: &Path) {
    for dir in [agent, work, &agent.join("sessions")] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::write(
        agent.join("settings.json"),
        r#"{"theme":"dark","defaultProvider":"p","defaultModel":"m0"}"#,
    )
    .expect("写 settings");
    let models: Vec<serde_json::Value> = (0..100)
        .map(|index| {
            serde_json::json!({
                "id": format!("m{index}"),
                "name": format!("model {index}"),
                "contextWindow": 200000,
                "maxTokens": 1024,
            })
        })
        .collect();
    std::fs::write(
        agent.join("models.json"),
        serde_json::to_string(&serde_json::json!({
            "providers": { "p": {
                "baseUrl": "http://127.0.0.1:1/v1",
                "api": "openai-completions",
                "apiKey": "DUMMY",
                "models": models,
            }}
        }))
        .expect("序列化"),
    )
    .expect("写 models");
    let session = concat!(
        "{\"type\":\"session\",\"version\":3,\"id\":\"s-f265\",\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"cwd\":\"<CWD>\"}\n",
        "{\"type\":\"model_change\",\"id\":\"e1\",\"parentId\":null,\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"provider\":\"p\",\"modelId\":\"m0\"}\n"
    )
    .replace("<CWD>", &work.to_string_lossy().replace('\\', "\\\\"));
    std::fs::write(agent.join("sessions/s.jsonl"), session).expect("写会话");
}

#[test]
fn resume_with_many_models_does_not_rescan_registry_per_model() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    prepare(&agent, &work);
    std::fs::create_dir_all(&home).expect("建 home");
    let stages = tmp.path().join("stages.log");
    let keys = tmp.path().join("keys.json");
    std::fs::write(
        &keys,
        r#"[{"delayMs":5000},{"raw":"\u0004"},{"delayMs":500}]"#,
    )
    .expect("写 keys");
    let raw = tmp.path().join("raw.bin");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("100")
        .arg("--rows")
        .arg("30")
        .arg("--exit-code-file")
        .arg(tmp.path().join("code.txt"))
        .arg("--out")
        .arg(&raw)
        .arg("--script")
        .arg(&keys)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("-c")
        .arg("-ne")
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", agent.join("sessions"))
        .env("PI_NODE", &node)
        .env("HOME", &home)
        .env("PI_TUI_STAGES", &stages)
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    let text = std::fs::read_to_string(stages).expect("读阶段日志");
    let mut pre = None;
    let mut open = None;
    for line in text.lines() {
        let mut parts = line.split('\t');
        let name = parts.next().unwrap_or_default();
        let ms = parts.next().and_then(|value| value.parse::<u64>().ok());
        match name {
            "pre_writer" => pre = ms,
            "writer_open_begin" => open = ms,
            _other => {}
        }
    }
    let pre = pre.expect("pre_writer 阶段");
    let open = open.expect("writer_open_begin 阶段");
    assert!(
        open.saturating_sub(pre) < 3000,
        "模型快照构造耗时 {}ms（pre={pre}, open={open}），疑似逐模型重扫注册表",
        open.saturating_sub(pre)
    );
}
