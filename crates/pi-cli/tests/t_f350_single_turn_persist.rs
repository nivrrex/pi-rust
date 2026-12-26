//! F350：TUI 回合**只落盘一次**（会话里不出现重复的 user/assistant）。
//!
//! 真机/golden 证据：golden `T01` 单轮问答的页脚是 `↑10 ↓2`，而改前 pi-rs 是 `↑20 ↓4`；
//! 会话文件里整轮 `user`+`assistant` 各出现两份（id 不同、内容相同）。
//!
//! 根因：回合收尾处有两条落盘路径——"自动压缩前置落盘"（`if !persisted`，写一次并置
//! `persisted = true`）与随后的"settle 前落盘"（无条件再写一次）。`persisted` 标记只保护了
//! 前者，后者把同一批新消息又写了一遍。
//!
//! 修法：settle 前的落盘同样受 `persisted` 保护；`persisted` 在**每次重试尝试开始时复位**
//! （重试会产出不同的 assistant，不能被上一轮的"已落盘"挡住）。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn has_node() -> bool {
    Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// 一轮成功回复：usage `prompt=10 / completion=2`（与 golden T01 同口径）。
const SSE_BODY: &str = concat!(
    "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
    "\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello world\"},",
    "\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
    "\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],",
    "\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":12}}\n\n",
    "data: [DONE]\n\n",
);

fn spawn_mock(listener: TcpListener) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buffer = [0u8; 8192];
            let _ = stream.read(&mut buffer);
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                SSE_BODY.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(SSE_BODY.as_bytes());
            let _ = stream.flush();
        }
    });
}

fn screen_of(raw: &Path) -> String {
    let text = String::from_utf8_lossy(&std::fs::read(raw).unwrap_or_default()).to_string();
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                let _ = chars.next();
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            } else if chars.peek() == Some(&']') {
                let _ = chars.next();
                for next in chars.by_ref() {
                    if next == '\u{7}' {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(if ch == '\r' || ch == '\n' { '\n' } else { ch });
    }
    out
}

/// 跑一轮 TUI 对话，返回 `(屏幕, 会话文件里的 role 序列)`。
fn run_one_turn() -> Option<(String, Vec<String>)> {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定 loopback");
    let port = listener.local_addr().expect("本地地址").port();
    spawn_mock(listener);

    let tmp = std::env::temp_dir().join(format!(
        "pi-rs-once-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    let agent = tmp.join("agent");
    let sess = tmp.join("sessions");
    let work = tmp.join("work");
    let home = tmp.join("home");
    for dir in [&agent, &sess, &work, &home] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"openai-completions","defaultModel":"mock-model"}"#,
    )
    .expect("写 settings");
    std::fs::write(
        agent.join("models.json"),
        format!(
            r#"{{"providers":{{"openai-completions":{{"baseUrl":"http://127.0.0.1:{port}/v1",
                "api":"openai-completions","apiKey":"k",
                "models":[{{"id":"mock-model","input":["text"],"contextWindow":128000}}]}}}}}}"#
        ),
    )
    .expect("写 models");
    let keys = tmp.join("keys.json");
    std::fs::write(
        &keys,
        r#"[{"waitStable":{"quietMs":1200,"timeoutMs":60000}},
            {"text":"say hi"},{"delayMs":300},{"text":"\r"},{"delayMs":3000},{"mark":"after"},
            {"text":"\u001b"},{"delayMs":250},
            {"text":"\u0003"},{"delayMs":300},{"text":"\u0004"},{"delayMs":900}]"#,
    )
    .expect("写 keys");
    let raw = tmp.join("raw.bin");
    let code = tmp.join("code.txt");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("100")
        .arg("--rows")
        .arg("30")
        .arg("--exit-code-file")
        .arg(&code)
        .arg("--out")
        .arg(&raw)
        .arg("--script")
        .arg(&keys)
        .arg("--marks")
        .arg(tmp.join("marks.jsonl"))
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("HOME", &home)
        .env("COLORTERM", "")
        .env("LANG", "zh_CN.UTF-8")
        .env("LC_ALL", "zh_CN.UTF-8")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    let screen = screen_of(&raw);
    // 会话文件（懒创建：本轮落盘后才有）。
    let mut roles = Vec::new();
    for entry in std::fs::read_dir(&sess).expect("读 sessions") {
        let path = entry.expect("目录项").path();
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in text.lines() {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if value.get("type").and_then(serde_json::Value::as_str) != Some("message") {
                continue;
            }
            if let Some(role) = value
                .get("message")
                .and_then(|message| message.get("role"))
                .and_then(serde_json::Value::as_str)
            {
                roles.push(role.to_string());
            }
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
    Some((screen, roles))
}

/// 单轮问答在会话文件里只能各写一次，页脚的用量也不能翻倍（golden T01：`↑10 ↓2`）。
#[test]
fn one_turn_is_persisted_exactly_once() {
    if !has_node() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    let Some((screen, roles)) = run_one_turn() else {
        eprintln!("跳过：pty 未产出");
        return;
    };
    let users = roles.iter().filter(|role| *role == "user").count();
    let assistants = roles.iter().filter(|role| *role == "assistant").count();
    assert_eq!(
        users, 1,
        "一轮对话只应有 1 条 user（改前会写两遍）。实际 role 序列：{roles:?}"
    );
    assert_eq!(
        assistants, 1,
        "一轮对话只应有 1 条 assistant（改前会写两遍）。实际 role 序列：{roles:?}"
    );
    assert!(
        screen.contains("↑10 ↓2"),
        "页脚用量应与 golden T01 一致（`↑10 ↓2`，翻倍说明重复落盘）。屏幕：\n{screen}"
    );
}
