//! F349：`/tree` 分支摘要的指示器（编辑器上边框里的 `Summarizing branch...`）。
//!
//! 上游语义（`ref/pi-0.87.1/packages/coding-agent/src/modes/interactive/`）：
//! - 生成分支摘要期间挂 `BranchSummaryStatusIndicator`（`interactive-mode.ts:3662-3673`，
//!   文案 `Summarizing branch... (esc to cancel)`，带 spinner，画在编辑器上边框）；
//! - 摘要写完/取消后撤掉指示器并重建会话区（`:1952-1957`）。
//!
//! F342 之前 pi-rs 既没有指示器也没有动画（摘要期间屏幕静止）。本用例是它的守卫用例，
//! 补上 `docs/tui-status-indicator.md` 里"branchSummary 只有代码对齐、没有 pty 用例"的缺口。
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

/// 摘要请求的慢速响应：先睡 2.5 s 再回一条带 usage 的 SSE，给"逐帧变化"留观察窗口。
fn spawn_mock(listener: TcpListener) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buffer = [0u8; 8192];
            let _ = stream.read(&mut buffer);
            std::thread::sleep(std::time::Duration::from_millis(2500));
            let body = concat!(
                "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
                "\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"分支摘要正文\"},",
                "\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
                "\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],",
                "\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":10,\"total_tokens\":110}}\n\n",
                "data: [DONE]\n\n",
            );
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
        }
    });
}

fn screen_of(raw: &Path) -> String {
    screen_of_bytes(&std::fs::read(raw).unwrap_or_default())
}

fn screen_of_bytes(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes).to_string();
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

/// 跑一次 `/tree → Summarize`：返回 `(全量屏幕, `done` mark 之后的屏幕)`。
fn run() -> Option<(String, String)> {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定 loopback");
    let port = listener.local_addr().expect("本地地址").port();
    spawn_mock(listener);

    let tmp = std::env::temp_dir().join(format!(
        "pi-rs-branch-{}-{:?}",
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
                "models":[{{"id":"mock-model","input":["text"],"contextWindow":200000}}]}}}}}}"#
        ),
    )
    .expect("写 models");
    // 三段对话（每段一问一答）：`/tree` 里能往上选到非当前叶子。
    let session = tmp.join("sessions/2026-01-01T00-00-00-000Z_branch.jsonl");
    let header = format!(
        r#"{{"type":"session","id":"s-branch","parentId":null,"timestamp":"2026-01-01T00:00:00Z","cwd":"{}","version":3}}"#,
        work.display()
    );
    let mut lines = vec![header];
    for index in 0..3 {
        lines.push(format!(
            r#"{{"type":"message","id":"u{index}","parentId":{},"timestamp":"2026-01-01T00:00:0{index}Z","message":{{"role":"user","content":[{{"type":"text","text":"第 {index} 轮请求"}}]}}}}"#,
            if index == 0 {
                "null".to_string()
            } else {
                format!("\"a{}\"", index - 1)
            }
        ));
        lines.push(format!(
            r#"{{"type":"message","id":"a{index}","parentId":"u{index}","timestamp":"2026-01-01T00:00:0{index}Z","message":{{"role":"assistant","content":[{{"type":"text","text":"第 {index} 轮回答"}}],"api":"openai-completions","provider":"openai-completions","model":"mock-model","usage":{{"input":10,"output":2}},"stopReason":"stop"}}}}"#
        ));
    }
    std::fs::write(&session, lines.join("\n") + "\n").expect("写会话");

    let keys = tmp.join("keys.json");
    std::fs::write(
        &keys,
        r#"[{"waitStable":{"quietMs":1500,"timeoutMs":60000}},
            {"text":"/tree"},{"delayMs":400},{"text":"\r"},{"delayMs":800},
            {"text":"\u001b[A"},{"delayMs":300},{"text":"\r"},{"delayMs":700},
            {"text":"\u001b[B"},{"delayMs":200},{"text":"\r"},{"delayMs":1200},
            {"mark":"t1"},{"delayMs":600},{"mark":"t2"},
            {"delayMs":6000},{"mark":"done"},
            {"text":"\u001b"},{"delayMs":250},
            {"text":"\u0003"},{"delayMs":300},{"text":"\u0004"},{"delayMs":900}]"#,
    )
    .expect("写 keys");
    let raw = tmp.join("raw.bin");
    let code = tmp.join("code.txt");
    let marks = tmp.join("marks.jsonl");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("110")
        .arg("--rows")
        .arg("36")
        .arg("--exit-code-file")
        .arg(&code)
        .arg("--out")
        .arg(&raw)
        .arg("--script")
        .arg(&keys)
        .arg("--marks")
        .arg(&marks)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("--session")
        .arg(&session)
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
    let bytes = std::fs::read(&raw).unwrap_or_default();
    let after_done = std::fs::read_to_string(&marks)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|value| value.get("name").and_then(serde_json::Value::as_str) == Some("done"))
        .and_then(|value| value.get("offset").and_then(serde_json::Value::as_u64))
        .map(|offset| bytes.get(offset as usize..).unwrap_or_default().to_vec())
        .unwrap_or_default();
    let after = screen_of_bytes(&after_done);
    let _ = std::fs::remove_dir_all(&tmp);
    Some((screen, after))
}

/// 生成分支摘要期间：上边框出现 `Summarizing branch...`，spinner 逐帧变化；完成后撤掉。
#[test]
fn branch_summary_indicator_animates_in_the_editor_border() {
    if !has_node() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    let Some((screen, after_done)) = run() else {
        eprintln!("跳过：pty 未产出");
        return;
    };
    let borders: Vec<&str> = screen
        .lines()
        .filter(|line| line.starts_with("── ") && line.contains("Summarizing branch"))
        .collect();
    assert!(
        !borders.is_empty(),
        "摘要期间应出现带上边框形式的 `Summarizing branch...`。屏幕：\n{screen}"
    );
    let mut frames: Vec<char> = borders
        .iter()
        .filter_map(|line| line.chars().nth(3))
        .collect();
    frames.sort_unstable();
    frames.dedup();
    assert!(
        frames.len() >= 2,
        "摘要期间 spinner 必须逐帧变化（真机现象：没有动画）。见过的帧：{frames:?}\n{borders:?}"
    );
    assert!(
        screen.contains("Summarizing branch... (esc to cancel)"),
        "文案应与 ref 一致（带 `(esc to cancel)`）：{borders:?}"
    );
    assert!(
        !after_done.contains("Summarizing branch"),
        "摘要完成后不应残留指示器。完成后的重绘：\n{after_done}"
    );
}
