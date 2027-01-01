//! F286：`pi-ai-summary` 的最终答案标记（`piAiSummary.finalAnswerMarker`）。
//!
//! ref `pi-ai-summary/src/adapters/thinking-label.ts:297-313`（三档）与
//! `:376-412`（`withAnswerBg`：整行补到宽 + `customMessageBg` 底色，上下各一空行）。
//! 默认 `off`；`always` 在所有模式生效；`fullscreen` 只在 `--tui-mode fullscreen` 生效。
//!
//! 改前 pi-rs 完全不认识这个设置：答案行没有底色。
//! 断言用 dark 主题下 `customMessageBg`（#2d2838）的 256 色码 `48;5;17`。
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

fn spawn_mock(listener: TcpListener) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buffer = [0u8; 16384];
            let _ = stream.read(&mut buffer);
            let body = concat!(
                "data: {\"id\":\"m\",\"object\":\"chat.completion.chunk\",\"created\":1,",
                "\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},",
                "\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"m\",\"object\":\"chat.completion.chunk\",\"created\":1,",
                "\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ANSWER_TEXT\"},",
                "\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"m\",\"object\":\"chat.completion.chunk\",\"created\":1,",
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

fn write_agent(agent: &Path, port: u16, marker: &str) {
    std::fs::create_dir_all(agent.join("extensions")).expect("建目录");
    std::fs::write(
        agent.join("settings.json"),
        format!(
            r#"{{"theme":"dark","defaultProvider":"p","defaultModel":"m","piAiSummary":{{"finalAnswerMarker":"{marker}"}}}}"#
        ),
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
    // 真实扩展（若本机已安装）：标记逻辑由它的设置驱动（pi-rs 只按同一份设置渲染）。
    // 路径从 `HOME` 取，不写死本机绝对路径；扩展缺失时用例仍然有效（标记是宿主侧渲染）。
    let installed = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".pi/agent/extensions/pi-ai-summary"))
        .unwrap_or_default();
    if installed.is_dir() {
        let target = agent.join("extensions/pi-ai-summary");
        let _ = std::fs::remove_dir_all(&target);
        let _ = std::fs::create_dir_all(&target);
        for entry in std::fs::read_dir(&installed).expect("读扩展目录") {
            let entry = entry.expect("entry");
            let path = entry.path();
            if path.is_file() {
                let _ = std::fs::copy(&path, target.join(path.file_name().expect("name")));
            }
        }
        let _ = std::fs::create_dir_all(target.join("src/adapters"));
        for sub in [
            "src/summaries.ts",
            "src/theme.ts",
            "src/ansi.ts",
            "src/events.ts",
            "src/format.ts",
        ] {
            if installed.join(sub).is_file() {
                let _ = std::fs::copy(installed.join(sub), target.join(sub));
            }
        }
        for adapter in ["thinking-label.ts", "tool-render.ts"] {
            let from = installed.join("src/adapters").join(adapter);
            if from.is_file() {
                let _ = std::fs::copy(&from, target.join("src/adapters").join(adapter));
            }
        }
    }
}

/// 跑一次 TUI，返回原始终端字节流里 `customMessageBg` 的 SGR 出现次数。
fn run(marker: &str) -> Option<usize> {
    let node = node_path()?;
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
    write_agent(&agent, port, marker);

    let keys_path = tmp.path().join("keys.json");
    std::fs::write(
        &keys_path,
        r#"[{"waitStable":{"quietMs":2000,"timeoutMs":30000}},
            {"text":"hi"},{"text":"\r"},{"delayMs":2500},
            {"text":"\u0003"},{"delayMs":300},
            {"text":"\u0004"},{"delayMs":1000}]"#,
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
        .arg(&keys_path)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("PI_NODE", &node)
        .env("HOME", &home)
        .env("COLORTERM", "")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    let raw = std::fs::read_to_string(&raw_path).unwrap_or_default();
    Some(raw.matches("\u{1b}[48;5;17m").count() + raw.matches(";48;5;17m").count())
}

/// `always`：答案行被 `customMessageBg` 着色；`off`（默认）：完全没有该底色。
#[test]
fn answer_marker_always_tints_the_answer() {
    let Some(always) = run("always") else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let Some(off) = run("off") else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    assert!(
        always > 0,
        "`finalAnswerMarker: always` 时应有 customMessageBg 底色（48;5;17），实际 0"
    );
    assert_eq!(
        off, 0,
        "`off` 档不应出现 customMessageBg 底色，实际 {off} 处"
    );
}
