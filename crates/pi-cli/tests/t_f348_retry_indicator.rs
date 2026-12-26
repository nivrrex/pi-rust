//! F348：自动重试的**退避指示器**（编辑器上边框里的 `Retrying (n/N) in Xs...`）。
//!
//! 上游语义（`ref/pi-0.87.1/packages/coding-agent/src/`）：
//! - 退避挂在编辑器上边框的 `StatusIndicator`（`components/status-indicator.ts:52-66`
//!   `RetryStatusIndicator`），带 spinner 与逐秒倒计时；
//! - 重试成功/取消后指示器立即撤掉（`interactive-mode.ts:3620-3635`）。
//!
//! 改前（F342 之前）退避是会话区里的一行静态文本，且没有动画；F342 把它并进上边框，
//! 本用例是它的守卫用例（`docs/tui-status-indicator.md` 里登记为"只有 compaction/working
//! 有真 pty 用例"的那条缺口）。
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

/// 第一段 SSE：一条带 usage 的成功回复（重试后用它）。
const SSE_BODY: &str = concat!(
    "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
    "\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},",
    "\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
    "\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"重试成功\"},",
    "\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
    "\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],",
    "\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":10,\"total_tokens\":110}}\n\n",
    "data: [DONE]\n\n",
);

/// 假 provider：第一次回 429（可重试），之后回成功 SSE。
fn spawn_mock(listener: TcpListener) {
    std::thread::spawn(move || {
        let mut first = true;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buffer = [0u8; 8192];
            let _ = stream.read(&mut buffer);
            if first {
                first = false;
                let body = b"{\"error\":{\"message\":\"rate limited\"}}";
                let head = format!(
                    "HTTP/1.1 429 Too Many Requests\r\ncontent-type: application/json\r\nretry-after: 1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
                continue;
            }
            // 成功响应前留出窗口，让 TUI 在重试请求在途时画出 Working 指示器。
            std::thread::sleep(std::time::Duration::from_millis(500));
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\nconnection: close\r\n\r\n";
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(SSE_BODY.as_bytes());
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

/// 跑一次"429 → 退避 → 成功"，返回 `(全量屏幕, `done` mark 之后的屏幕)`。
fn run() -> Option<(String, String)> {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定 loopback");
    let port = listener.local_addr().expect("本地地址").port();
    spawn_mock(listener);

    let tmp = std::env::temp_dir().join(format!(
        "pi-rs-retry-{}-{:?}",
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
        // 退避 3 s：给"逐帧变化"留出观察窗口（ref 默认 2 s 起步，这里不放宽判据，只放大窗口）。
        r#"{"defaultProvider":"openai-completions","defaultModel":"mock-model",
            "retry":{"enabled":true,"maxRetries":2,"baseDelayMs":3000}}"#,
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
    let keys = tmp.join("keys.json");
    std::fs::write(
        &keys,
        r#"[{"waitStable":{"quietMs":1500,"timeoutMs":60000}},
            {"text":"hi"},{"delayMs":200},{"text":"\r"},
            {"delayMs":1000},{"mark":"retry1"},{"delayMs":600},{"mark":"retry2"},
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
    // `done` mark 之后的字节流就是"重试成功之后"的重绘：这里不应再出现退避指示器。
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

/// 退避指示器在**编辑器上边框**里、逐帧变化，成功后撤掉。
#[test]
fn retry_indicator_animates_in_the_editor_border() {
    if !has_node() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    let Some((screen, after_success)) = run() else {
        eprintln!("跳过：pty 未产出");
        return;
    };
    // 上边框形态：`── ⠋ Retrying (1/2) in 3s... (escape to cancel) ──…`
    let borders: Vec<&str> = screen
        .lines()
        .filter(|line| line.starts_with("── ") && line.contains("Retrying ("))
        .collect();
    assert!(
        !borders.is_empty(),
        "退避期间应出现带上边框形式的 `Retrying (…)`。屏幕：\n{screen}"
    );
    // spinner 必须换过帧（动画）。
    let mut frames: Vec<char> = borders
        .iter()
        .filter_map(|line| line.chars().nth(3))
        .collect();
    frames.sort_unstable();
    frames.dedup();
    assert!(
        frames.len() >= 2,
        "退避期间 spinner 必须逐帧变化（真机现象：没有动画）。见过的帧：{frames:?}\n{borders:?}"
    );
    // 倒计时文案在同一行里更新过（`in 3s` → `in 2s`/`in 1s`）。
    assert!(
        borders
            .iter()
            .any(|line| line.contains("in 3s") || line.contains("in 2s")),
        "退避文案应带倒计时：{borders:?}"
    );
    // 退避结束后进入下一次尝试：Retry 指示器必须让位给 Working（ref `turn_start`
    // 会 showWorkingStatusIndicator 替换 RetryStatusIndicator）。
    let after_last_retry = screen
        .rsplit_once("Retrying (")
        .map(|(_, rest)| rest)
        .unwrap_or("");
    assert!(
        after_last_retry.contains("Working"),
        "退避结束后的重试尝试应恢复 Working 指示器，而不是一直停在 Retrying。屏幕：\n{screen}"
    );
    // 重试成功后指示器撤掉、助手正文出现。
    assert!(
        screen.contains("重试成功"),
        "重试成功后应出现助手正文。屏幕：\n{screen}"
    );
    assert!(
        !after_success.contains("Retrying ("),
        "成功后不应残留退避指示器。成功后的重绘：\n{after_success}"
    );
}
