//! 项目 `.pi/prompts` 必须服从调用方统一 trust 裁决（`-a`/`-na` 不能被
//! 内部重新读取 trust.json 绕过）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn write_agent(agent: &Path) {
    std::fs::create_dir_all(agent).expect("建 agent");
    std::fs::write(
        agent.join("models.json"),
        r#"{"providers":{"openai-completions":{"baseUrl":"http://127.0.0.1:9/v1","api":"openai-completions","apiKey":"k","models":[{"id":"ui-model"}]}}}"#,
    )
    .expect("models");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"openai-completions","defaultModel":"ui-model"}"#,
    )
    .expect("settings");
}

fn write_project(work: &Path) {
    let dir = work.join(".pi/prompts");
    std::fs::create_dir_all(&dir).expect("建 prompts");
    std::fs::write(
        dir.join("foo.md"),
        "---\ndescription: Project foo\n---\nHello $ARGUMENTS\n",
    )
    .expect("prompt");
}

fn prompt_commands(agent: &Path, work: &Path, flags: &[&str]) -> Vec<String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pi-rs"));
    command
        .current_dir(work)
        .args([
            "--mode",
            "rpc",
            "--no-session",
            "--provider",
            "openai-completions",
            "--model",
            "ui-model",
        ])
        .args(flags)
        .env("PI_CODING_AGENT_DIR", agent)
        .env("HOME", work.join("home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child: Child = command.spawn().expect("启动 rpc");
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"id":"g","type":"get_commands"})
    )
    .expect("write");
    stdin.flush().expect("flush");
    let deadline = Instant::now() + Duration::from_secs(10);
    let commands = loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).expect("read");
        assert!(read > 0, "rpc 提前退出");
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            continue;
        };
        if value.get("command").and_then(|v| v.as_str()) == Some("get_commands") {
            break value
                .pointer("/data/commands")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|item| {
                    item.get("name")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                })
                .collect::<Vec<_>>();
        }
        assert!(Instant::now() < deadline, "等待 get_commands 超时");
    };
    drop(stdin);
    let _ = child.wait();
    commands
}

#[test]
fn no_approve_blocks_project_prompts_even_when_trust_json_says_trusted() {
    let tmp = tempfile::tempdir().expect("tmp");
    let agent = tmp.path().join("agent");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    write_agent(&agent);
    write_project(&work);
    let key = pi_core::trust::normalize_path(&work);
    std::fs::write(
        agent.join("trust.json"),
        serde_json::json!({ key: true }).to_string(),
    )
    .expect("trust.json");
    let commands = prompt_commands(&agent, &work, &["-na"]);
    assert!(
        !commands.iter().any(|name| name == "foo"),
        "-na 必须覆盖 trust.json：{commands:?}"
    );
}

#[test]
fn approve_loads_project_prompts_without_trust_json() {
    let tmp = tempfile::tempdir().expect("tmp");
    let agent = tmp.path().join("agent");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).expect("work");
    write_agent(&agent);
    write_project(&work);
    let commands = prompt_commands(&agent, &work, &["-a"]);
    assert!(
        commands.iter().any(|name| name == "foo"),
        "-a 应启用项目 prompt 模板：{commands:?}"
    );
}
