//! F283：`message_end` 处理器返回 `{message}` 时**替换**这条消息。
//!
//! ref `agent-session.ts:1093-1099`：`emitMessageEnd` 的返回值经 `_replaceMessageInPlace`
//! 原地替换，之后的落盘与后续判定都用替换后的消息。
//! 真实使用方 `pi-agent-resilience`：把网关的通用 400 文本改写成 pi 认识的 overflow
//! 文案，宿主据此压缩+重试；替换不生效时该扩展等于失效。
//!
//! 改前 pi-rs 的 `message_end` 是 fire-and-forget（`enqueue_emit`），返回值被丢弃，
//! 屏幕与会话里仍是原文本。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::io::{Read, Write};
use std::net::TcpListener;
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

/// 一个最小假 provider：回一段带 `ORIGINAL_TEXT` 的 assistant 回复。
fn spawn_mock(listener: TcpListener) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buffer = [0u8; 16384];
            let _ = stream.read(&mut buffer);
            let body = concat!(
                "data: {\"id\":\"m\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
                "\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},",
                "\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"m\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
                "\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ORIGINAL_TEXT\"},",
                "\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"m\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
                "\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],",
                "\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":12}}\n\n",
                "data:",
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
}

fn write_agent(agent: &Path, port: u16) {
    std::fs::create_dir_all(agent.join("extensions")).expect("建目录");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"theme":"dark","defaultProvider":"p","defaultModel":"m"}"#,
    )
    .expect("写 settings");
    std::fs::write(
        agent.join("models.json"),
        format!(
            r#"{{"providers":{{"p":{{"baseUrl":"http://127.0.0.1:{port}/v1","api":"openai-completions","apiKey":"DUMMY","models":[{{"id":"m"}}]}}}}}}"#
        ),
    )
    .expect("写 models");
    std::fs::write(
        agent.join("auth.json"),
        r#"{"p":{"type":"api_key","key":"DUMMY"}}"#,
    )
    .expect("写 auth");
    std::fs::copy(
        repo_root().join("tools/ext-host/fixtures/message-end-replace-ext.mjs"),
        agent.join("extensions/message-end-replace.mjs"),
    )
    .expect("复制扩展");
}

fn collect_jsonl(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return out;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            out.extend(collect_jsonl(&path));
        } else if path.extension().is_some_and(|ext| ext == "jsonl") {
            out.push(path);
        }
    }
    out
}

/// **核心回归**：扩展改写后的正文进入输出与会话（而不是原文）。
#[test]
fn message_end_handler_can_replace_the_message() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定 loopback 端口");
    let port = listener.local_addr().expect("本地地址").port();
    spawn_mock(listener);

    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    let sess = tmp.path().join("sessions");
    for dir in [&home, &work, &sess] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    write_agent(&agent, port);

    let output = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("-p")
        .arg("say hi")
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("PI_NODE", &node)
        .env("HOME", &home)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("运行 pi-rs");
    assert!(output.status.success(), "pi-rs 应成功退出");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("REPLACED_TEXT"),
        "print 输出应是替换后的正文。stdout：\n{stdout}"
    );
    assert!(
        !stdout.contains("ORIGINAL_TEXT"),
        "原文不应出现在输出里。stdout：\n{stdout}"
    );

    // 会话文件里也必须是替换后的正文（ref 在替换**之后**才落盘）。
    let sessions = collect_jsonl(&sess);
    assert!(!sessions.is_empty(), "应有会话文件");
    let text = std::fs::read_to_string(&sessions[0]).expect("读会话");
    assert!(
        text.contains("REPLACED_TEXT"),
        "会话里应是替换后的正文：{text}"
    );
    assert!(
        !text.contains("ORIGINAL_TEXT"),
        "会话里不应保留原文：{text}"
    );
    assert!(
        text.contains("REPLACED_ERROR"),
        "替换后的 errorMessage 也应落盘：{text}"
    );
}
