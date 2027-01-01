//! F281：`--tui-mode fullscreen`（备用屏幕 + 可滚动视口 + 增量搜索）。
//!
//! ref：`packages/tui/src/tui-alt-screen.ts`（视口/搜索/滚动接线）、
//! `components/scroll-view.ts`（滚动模型）、`alt-screen-search.ts`（搜索框）。
//! 改前 `--tui-mode fullscreen` 直接报错退出（`--tui-mode fullscreen 尚未实现`）。
//!
//! 断言用**终端序列**（备用屏幕进入/退出）与**屏幕内容**（滚到顶能看到第一条提示、
//! 搜索框与命中计数出现）——都是可观察行为，不看内部状态。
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

/// 长会话：5 问 5 答，每条回答都带大量 filler 撑高（保证正文超过一屏）。
fn write_session(path: &Path, cwd: &Path) {
    let header = serde_json::json!({
        "type": "session",
        "id": "s0",
        "parentId": serde_json::Value::Null,
        "timestamp": "2026-01-01T00:00:00Z",
        "cwd": cwd.display().to_string(),
        "version": 3,
    });
    let mut lines = vec![header.to_string()];
    let mut parent = "s0".to_string();
    for turn in 1..=5 {
        let user_id = format!("u{turn}");
        lines.push(
            serde_json::json!({
                "type": "message",
                "id": user_id,
                "parentId": parent,
                "timestamp": "2026-01-01T00:00:00Z",
                "message": { "role": "user", "content": [{ "type": "text", "text": format!("PROMPT{turn} question") }] },
            })
            .to_string(),
        );
        let assistant_id = format!("a{turn}");
        lines.push(
            serde_json::json!({
                "type": "message",
                "id": assistant_id,
                "parentId": user_id,
                "timestamp": "2026-01-01T00:00:00Z",
                "message": {
                    "role": "assistant",
                    "content": [{ "type": "text", "text": format!("answer{turn} ") }],
                    "api": "openai-completions",
                    "provider": "p",
                    "model": "m",
                    "usage": { "input": 10, "output": 5, "cacheRead": 0, "cacheWrite": 0,
                               "totalTokens": 15,
                               "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0 } },
                    "stopReason": "stop",
                    "timestamp": 0,
                },
            })
            .to_string(),
        );
        parent = assistant_id;
    }
    std::fs::write(path, lines.join("\n") + "\n").expect("写会话");
}

fn write_agent(agent: &Path) {
    write_agent_with_settings(
        agent,
        r#"{"theme":"dark","defaultProvider":"p","defaultModel":"m"}"#,
    );
}

fn write_agent_with_settings(agent: &Path, settings: &str) {
    std::fs::create_dir_all(agent).expect("建 agent 目录");
    std::fs::write(agent.join("settings.json"), settings).expect("写 settings");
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
    // 搜索默认键是 `ctrl+shift+f`（kitty/modifyOtherKeys 编码），测试里改成 `ctrl+f`。
    std::fs::write(
        agent.join("keybindings.json"),
        r#"{"tui.altScreen.search":"ctrl+f"}"#,
    )
    .expect("写 keybindings");
}

fn screen_of(raw: &Path) -> String {
    let bytes = std::fs::read(raw).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    let mut out = String::with_capacity(text.len());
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
        if ch == '\r' || ch == '\n' {
            out.push('\n');
            continue;
        }
        out.push(ch);
    }
    out
}

struct Run {
    raw: String,
    screen: String,
    exit_code: Option<i32>,
}

fn run_fullscreen(keys: &str) -> Option<Run> {
    run_fullscreen_with_settings(
        keys,
        r#"{"theme":"dark","defaultProvider":"p","defaultModel":"m"}"#,
    )
}

fn run_fullscreen_with_settings(keys: &str, settings: &str) -> Option<Run> {
    let node = node_path()?;
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    let sess = tmp.path().join("sessions");
    for dir in [&home, &work, &sess] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    write_agent_with_settings(&agent, settings);
    write_session(&sess.join("s.jsonl"), &work);

    let keys_path = tmp.path().join("keys.json");
    std::fs::write(&keys_path, keys).expect("写 keys");
    let raw_path = tmp.path().join("raw.bin");
    let code_path = tmp.path().join("code.txt");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("100")
        .arg("--rows")
        .arg("18")
        .arg("--exit-code-file")
        .arg(&code_path)
        .arg("--out")
        .arg(&raw_path)
        .arg("--script")
        .arg(&keys_path)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("-c")
        .arg("--tui-mode")
        .arg("fullscreen")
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
    let raw = std::fs::read(&raw_path)
        .map(|bytes| String::from_utf8_lossy(&bytes).to_string())
        .unwrap_or_default();
    let exit_code = std::fs::read_to_string(&code_path)
        .ok()
        .and_then(|text| text.trim().parse::<i32>().ok());
    Some(Run {
        screen: screen_of(&raw_path),
        raw,
        exit_code,
    })
}

/// **核心回归**：进入/退出备用屏幕，且退出后进程正常结束（rs=0）。
#[test]
fn fullscreen_enters_and_leaves_the_alt_screen() {
    let Some(run) = run_fullscreen(
        r#"[{"waitStable":{"quietMs":1500,"timeoutMs":30000}},
            {"text":"\u0003"},{"delayMs":300},
            {"text":"\u0004"},{"delayMs":800}]"#,
    ) else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    assert!(
        run.raw.contains("\u{1b}[?1049h"),
        "没有进入备用屏幕（ref `tui-alt-screen.ts:61` 的 `?1049h`）"
    );
    assert!(
        run.raw.contains("\u{1b}[?7l"),
        "没有关闭自动折行（ref `:63` 的 `?7l`）"
    );
    assert!(
        run.raw.contains("\u{1b}[?1049l"),
        "退出时没有离开备用屏幕（ref `:62` 的 `?1049l`）——主屏内容会被残留"
    );
    assert_eq!(run.exit_code, Some(0), "退出码应为 0");
}

/// 滚到顶（`home` = `tui.altScreen.top`）后能看到**第一条**提示，而跟随末尾时看不到。
#[test]
fn home_scrolls_the_viewport_to_the_top() {
    let Some(run) = run_fullscreen(
        r#"[{"waitStable":{"quietMs":1500,"timeoutMs":30000}},
            {"text":"\u001b[H"},{"delayMs":600},
            {"text":"\u0003"},{"delayMs":300},
            {"text":"\u0004"},{"delayMs":800}]"#,
    ) else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    assert!(
        run.screen.contains("PROMPT1 question"),
        "`home` 应把视口滚到顶（第一条提示可见）。屏幕：\n{}",
        run.screen
    );
}

/// `ctrl+f`（测试里绑给 `tui.altScreen.search`）打开搜索框，输入后显示命中计数。
#[test]
fn search_box_shows_the_query_and_match_count() {
    let Some(run) = run_fullscreen(
        r#"[{"waitStable":{"quietMs":1500,"timeoutMs":30000}},
            {"text":"\u0006"},{"delayMs":500},
            {"text":"PROMPT3"},{"delayMs":800},
            {"text":"\u0003"},{"delayMs":300},
            {"text":"\u0004"},{"delayMs":800}]"#,
    ) else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    assert!(
        run.screen.contains("┌") && run.screen.contains("└"),
        "没有画出搜索框（ref `alt-screen-search.ts:320-325` 的三行边框盒）。屏幕：\n{}",
        run.screen
    );
    assert!(
        run.screen.contains("1/1"),
        "搜索框应显示命中计数 `1/1`。屏幕：\n{}",
        run.screen
    );
}

/// 不带 `--tui-mode fullscreen` 时**不进**备用屏幕（regular 主屏行为不变）。
#[test]
fn regular_mode_does_not_use_the_alt_screen() {
    let node = match node_path() {
        Some(node) => node,
        None => {
            eprintln!("跳过：本机没有 node");
            return;
        }
    };
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    let sess = tmp.path().join("sessions");
    for dir in [&home, &work, &sess] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    write_agent(&agent);
    let keys_path = tmp.path().join("keys.json");
    std::fs::write(
        &keys_path,
        r#"[{"waitStable":{"quietMs":1200,"timeoutMs":20000}},
            {"text":"\u0003"},{"delayMs":300},
            {"text":"\u0004"},{"delayMs":800}]"#,
    )
    .expect("写 keys");
    let raw_path = tmp.path().join("raw.bin");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("100")
        .arg("--rows")
        .arg("18")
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
    let raw = std::fs::read(&raw_path)
        .map(|bytes| String::from_utf8_lossy(&bytes).to_string())
        .unwrap_or_default();
    assert!(!raw.contains("\u{1b}[?1049h"), "regular 模式不应进备用屏幕");
}

/// 滚轮向上（SGR 鼠标 `ESC[<64;x;yM`）也会滚动视口（ref `ALT_WHEEL_SCROLL_MULTIPLIER = 5`）。
#[test]
fn wheel_scrolls_the_viewport() {
    let Some(run) = run_fullscreen(
        r#"[{"waitStable":{"quietMs":1500,"timeoutMs":30000}},
            {"text":"\u001b[<64;20;10M"},{"delayMs":150},
            {"text":"\u001b[<64;20;10M"},{"delayMs":150},
            {"text":"\u001b[<64;20;10M"},{"delayMs":150},
            {"text":"\u001b[<64;20;10M"},{"delayMs":150},
            {"text":"\u001b[<64;20;10M"},{"delayMs":400},
            {"text":"\u0003"},{"delayMs":300},
            {"text":"\u0004"},{"delayMs":800}]"#,
    ) else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    // 每格 5 行 × 5 次 = 25 行；18 行终端、正文 13 行 ⇒ 足以滚到顶。
    assert!(
        run.screen.contains("PROMPT1 question"),
        "滚轮向上应把视口滚回顶部。屏幕：\n{}",
        run.screen
    );
}

#[test]
fn fullscreen_settings_control_scrollbar_and_exit_output() {
    let keys = r#"[{"waitStable":{"quietMs":1500,"timeoutMs":30000}},
        {"text":"\u0003"},{"delayMs":300},
        {"text":"\u0004"},{"delayMs":800}]"#;
    let Some(hidden) = run_fullscreen_with_settings(
        keys,
        r#"{"theme":"dark","defaultProvider":"p","defaultModel":"m","fullscreenScrollbar":"hidden","fullscreenExitOutput":"resume-hint"}"#,
    ) else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let enter = hidden.raw.find("\u{1b}[?1049h").expect("进入 alt");
    let leave = hidden.raw.find("\u{1b}[?1049l").expect("离开 alt");
    let alt_body = &hidden.raw[enter..leave];
    assert!(
        !alt_body.contains('█') && !alt_body.contains('│'),
        "fullscreenScrollbar=hidden 时不应有滚动条: {:?}",
        alt_body
            .chars()
            .filter(|c| *c == '█' || *c == '│')
            .collect::<String>()
    );
    let after_leave = &hidden.raw[leave..];
    assert!(
        !after_leave.contains("PROMPT1 question"),
        "resume-hint 退出后不应重绘 transcript：{after_leave:?}"
    );

    let Some(transcript) = run_fullscreen_with_settings(
        keys,
        r#"{"theme":"dark","defaultProvider":"p","defaultModel":"m","fullscreenScrollbar":"always","fullscreenExitOutput":"transcript"}"#,
    ) else {
        return;
    };
    let enter = transcript.raw.find("\u{1b}[?1049h").expect("进入 alt");
    let leave = transcript.raw.find("\u{1b}[?1049l").expect("离开 alt");
    let alt_body = &transcript.raw[enter..leave];
    assert!(
        alt_body.contains('█') || alt_body.contains('│'),
        "fullscreenScrollbar=always 应画出滚动条"
    );
    let after_leave = &transcript.raw[leave..];
    assert!(
        after_leave.contains("PROMPT1 question"),
        "transcript 退出后应把最终转录画回主屏：{after_leave:?}"
    );
}
