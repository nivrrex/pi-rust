//! F491：显式 `--session <path>` 的会话头 cwd 不存在时的启动确认。
//!
//! ref `main.ts:660-691` + `core/session-cwd.ts`：
//! - interactive 先显示 Continue/Cancel 选择器（标题文案见 `formatMissingSessionCwdPrompt`）；
//! - Continue 以当前 cwd 打开原会话；Esc/Ctrl+C/Cancel 以退出码 0 结束且不启动正式 TUI；
//! - print/json/rpc 仍报 `Stored session working directory does not exist` 退出 1；
//! - raw mode 与光标由 guard 恢复。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn strip_ansi(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    let mut rest = text.as_ref();
    while let Some(index) = rest.find('\u{1b}') {
        out.push_str(&rest[..index]);
        let after = &rest[index..];
        let mut chars = after.chars();
        let _ = chars.next();
        match chars.next() {
            Some('[') => {
                let mut consumed = 2;
                for ch in after.chars().skip(2) {
                    consumed += ch.len_utf8();
                    if ch.is_ascii_alphabetic() {
                        break;
                    }
                }
                rest = &after[consumed.min(after.len())..];
            }
            Some(']') => {
                if let Some(bell) = after.find('\u{7}') {
                    rest = &after[bell + 1..];
                } else {
                    rest = "";
                }
            }
            _other => rest = &after[1.min(after.len())..],
        }
    }
    out.push_str(rest);
    out
}

fn write_agent(agent: &Path) {
    std::fs::create_dir_all(agent).expect("建 agent");
    std::fs::write(
        agent.join("models.json"),
        serde_json::json!({
            "providers": {
                "p": {
                    "baseUrl": "http://127.0.0.1:9/v1",
                    "api": "openai-completions",
                    "apiKey": "k",
                    "models": [{"id": "m"}]
                }
            }
        })
        .to_string(),
    )
    .expect("写 models.json");
    std::fs::write(
        agent.join("settings.json"),
        serde_json::json!({
            "defaultProvider": "p",
            "defaultModel": "m",
            "compaction": {"enabled": false}
        })
        .to_string(),
    )
    .expect("写 settings.json");
}

fn write_session(path: &Path, recorded_cwd: &Path, marker: &str) {
    let header = serde_json::json!({
        "type": "session",
        "id": "s-f491",
        "parentId": serde_json::Value::Null,
        "timestamp": "2026-01-01T00:00:00Z",
        "cwd": recorded_cwd.display().to_string(),
        "version": 3,
    });
    let user = serde_json::json!({
        "type": "message",
        "id": "u1",
        "parentId": "s-f491",
        "timestamp": "2026-01-01T00:00:00Z",
        "message": {
            "role": "user",
            "content": [{"type": "text", "text": "resume old session"}]
        }
    });
    let assistant = serde_json::json!({
        "type": "message",
        "id": "a1",
        "parentId": "u1",
        "timestamp": "2026-01-01T00:00:01Z",
        "message": {
            "role": "assistant",
            "content": [{"type": "text", "text": marker}],
            "api": "openai-completions",
            "provider": "p",
            "model": "m",
            "usage": {
                "input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0,
                "totalTokens": 2,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}
            },
            "stopReason": "stop",
            "timestamp": 0
        }
    });
    let lines = [header.to_string(), user.to_string(), assistant.to_string()];
    std::fs::write(path, lines.join("\n") + "\n").expect("写会话");
}

struct PtyResult {
    exit_code: i32,
    raw: Vec<u8>,
    marks: Vec<serde_json::Value>,
    termios: serde_json::Value,
}

fn run_pty(
    tmp: &Path,
    work: &Path,
    agent: &Path,
    session: &Path,
    steps: serde_json::Value,
) -> PtyResult {
    let keys = tmp.join("keys.json");
    std::fs::write(&keys, steps.to_string()).expect("写 keys");
    let raw = tmp.join("raw.bin");
    let code = tmp.join("code.txt");
    let marks = tmp.join("marks.jsonl");
    let termios = tmp.join("termios.json");
    let sessions = work.join("sessions");
    std::fs::create_dir_all(&sessions).expect("建 sessions");
    let output = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("110")
        .arg("--rows")
        .arg("32")
        .arg("--exit-code-file")
        .arg(&code)
        .arg("--out")
        .arg(&raw)
        .arg("--marks")
        .arg(&marks)
        .arg("--termios-after")
        .arg(&termios)
        .arg("--script")
        .arg(&keys)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("--session")
        .arg(session)
        .current_dir(work)
        .env("PI_CODING_AGENT_DIR", agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sessions)
        .env("HOME", work.join("home"))
        .env("PI_OFFLINE", "1")
        .env("COLORTERM", "")
        .env("LANG", "zh_CN.UTF-8")
        .env("LC_ALL", "zh_CN.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("运行 pty-helper");
    assert!(
        output.status.success(),
        "pty-helper 应成功：stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let exit_code = std::fs::read_to_string(&code)
        .expect("读退出码")
        .trim()
        .parse::<i32>()
        .expect("非法退出码");
    let raw_bytes = std::fs::read(&raw).expect("读 raw");
    let marks_parsed = std::fs::read_to_string(&marks)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .collect();
    let termios_json = serde_json::from_str(&std::fs::read_to_string(&termios).unwrap_or_default())
        .unwrap_or(serde_json::Value::Null);
    PtyResult {
        exit_code,
        raw: raw_bytes,
        marks: marks_parsed,
        termios: termios_json,
    }
}

#[test]
fn interactive_continue_reopens_original_session_in_current_cwd() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let agent = tmp.path().join("agent");
    let work = tmp.path().join("current-cwd-marker");
    let recorded = tmp.path().join("missing-recorded-cwd");
    std::fs::create_dir_all(&work).expect("建 work");
    write_agent(&agent);
    let session = tmp.path().join("old.jsonl");
    write_session(&session, &recorded, "RESUMED_MARKER_F491");

    let result = run_pty(
        tmp.path(),
        &work,
        &agent,
        &session,
        serde_json::json!([
            {"waitStrip": {"contains": "cwd from session file does not exist", "timeoutMs": 15000}},
            {"waitStrip": {"contains": "Continue", "timeoutMs": 2000}},
            {"waitStrip": {"contains": "Cancel", "timeoutMs": 2000}},
            {"delayMs": 150},
            {"mark": "after-prompt"},
            {"text": "\r"},
            {"waitStrip": {"contains": "RESUMED_MARKER_F491", "timeoutMs": 15000}},
            {"delayMs": 300},
            {"text": "\u{4}"},
            {"delayMs": 800}
        ]),
    );
    assert_eq!(
        result.exit_code,
        0,
        "Continue 后应正常退出。屏幕：\n{}",
        strip_ansi(&result.raw)
    );
    let offset = result
        .marks
        .iter()
        .find(|mark| mark.get("name").and_then(serde_json::Value::as_str) == Some("after-prompt"))
        .and_then(|mark| mark.get("offset").and_then(serde_json::Value::as_u64))
        .expect("mark after-prompt") as usize;
    let after_prompt = strip_ansi(result.raw.get(offset..).unwrap_or_default());
    assert!(
        after_prompt.contains("RESUMED_MARKER_F491"),
        "Continue 后应显示原会话历史。after-prompt 屏幕：\n{after_prompt}"
    );
    assert!(
        after_prompt.contains("current-cwd-marker"),
        "Continue 后应以当前 cwd 打开原会话。after-prompt 屏幕：\n{after_prompt}"
    );
    let session_files = std::fs::read_dir(work.join("sessions"))
        .expect("读 sessions")
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "jsonl"))
        .count();
    assert_eq!(
        session_files, 0,
        "显式 --session 不应在当前 cwd 的分区目录新建另一份会话"
    );
    assert!(
        result.raw.windows(6).any(|w| w == b"\x1b[?25h"),
        "退出应恢复光标"
    );
}

#[test]
fn interactive_cancel_paths_exit_zero_restore_terminal_and_skip_tui() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let agent = tmp.path().join("agent");
    let work = tmp.path().join("work");
    let recorded = tmp.path().join("missing-recorded-cwd");
    std::fs::create_dir_all(&work).expect("建 work");
    write_agent(&agent);
    let session = tmp.path().join("old.jsonl");
    write_session(&session, &recorded, "RESUMED_MARKER_F491");

    let cases: [(&str, serde_json::Value); 3] = [
        (
            "esc",
            serde_json::json!([
                {"waitStrip": {"contains": "cwd from session file does not exist", "timeoutMs": 15000}},
                {"waitStrip": {"contains": "Continue", "timeoutMs": 2000}},
                {"delayMs": 150},
                {"text": "\u{1b}"},
                {"delayMs": 200}
            ]),
        ),
        (
            "ctrl+c",
            serde_json::json!([
                {"waitStrip": {"contains": "cwd from session file does not exist", "timeoutMs": 15000}},
                {"waitStrip": {"contains": "Continue", "timeoutMs": 2000}},
                {"delayMs": 150},
                {"text": "\u{3}"},
                {"delayMs": 200}
            ]),
        ),
        (
            "cancel-option",
            serde_json::json!([
                {"waitStrip": {"contains": "cwd from session file does not exist", "timeoutMs": 15000}},
                {"waitStrip": {"contains": "Cancel", "timeoutMs": 2000}},
                {"delayMs": 150},
                {"text": "\u{1b}[B"},
                {"delayMs": 150},
                {"text": "\r"},
                {"delayMs": 200}
            ]),
        ),
    ];

    for (name, steps) in cases {
        let case_tmp = tmp.path().join(name);
        std::fs::create_dir_all(&case_tmp).expect("建 case tmp");
        let result = run_pty(&case_tmp, &work, &agent, &session, steps);
        assert_eq!(
            result.exit_code,
            0,
            "{name} 应以退出码 0 结束。屏幕：\n{}",
            strip_ansi(&result.raw)
        );
        let screen = strip_ansi(&result.raw);
        assert!(
            screen.contains("cwd from session file does not exist")
                && screen.contains("Continue")
                && screen.contains("Cancel"),
            "{name} 应显示选择器。屏幕：\n{screen}"
        );
        assert!(
            !screen.contains("RESUMED_MARKER_F491"),
            "{name} 取消后不应启动正式 TUI。屏幕：\n{screen}"
        );
        assert!(
            !result.raw.windows(8).any(|w| w == b"\x1b[?2004h"),
            "{name} 取消后不应进入正式 TUI 的启动序列"
        );
        assert!(
            result.raw.windows(6).any(|w| w == b"\x1b[?25h"),
            "{name} 退出应恢复光标"
        );
        assert_eq!(
            result
                .termios
                .get("icanon")
                .and_then(serde_json::Value::as_bool),
            Some(true),
            "{name} 退出应恢复 cooked 模式；termios={}",
            result.termios
        );
        assert_eq!(
            result
                .termios
                .get("echo")
                .and_then(serde_json::Value::as_bool),
            Some(true),
            "{name} 退出应恢复 echo；termios={}",
            result.termios
        );
        assert_eq!(
            result
                .termios
                .get("isig")
                .and_then(serde_json::Value::as_bool),
            Some(true),
            "{name} 退出应恢复 isig；termios={}",
            result.termios
        );
    }
}

#[test]
fn non_interactive_modes_keep_error_exit_one() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let agent = tmp.path().join("agent");
    let work = tmp.path().join("work");
    let missing = tmp.path().join("missing-recorded-cwd");
    std::fs::create_dir_all(&work).expect("建 work");
    write_agent(&agent);
    let session = tmp.path().join("old.jsonl");
    write_session(&session, &missing, "SHOULD_NOT_RUN");

    let modes: [(&str, Vec<&str>); 3] = [
        ("print", vec!["-p", "hi"]),
        ("json", vec!["-p", "--mode", "json", "hi"]),
        ("rpc", vec!["--mode", "rpc"]),
    ];
    let want = format!(
        "Stored session working directory does not exist: {}\nSession file: {}\nCurrent working directory: {}\n",
        missing.display(),
        session.display(),
        work.display()
    );
    for (name, args) in modes {
        let output = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
            .args(&args)
            .arg("--session")
            .arg(&session)
            .current_dir(&work)
            .env("PI_CODING_AGENT_DIR", &agent)
            .env("PI_CODING_AGENT_SESSION_DIR", work.join("sessions"))
            .env("HOME", work.join("home"))
            .env("PI_OFFLINE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("运行 pi-rs");
        assert_eq!(output.status.code(), Some(1), "{name} 应退出 1");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            want,
            "{name} 的 stderr 应保持上游错误文案"
        );
    }
}
