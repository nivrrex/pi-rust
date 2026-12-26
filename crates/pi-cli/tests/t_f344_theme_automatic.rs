//! F344：`/settings` → Theme 子菜单的**自动模式**（亮/暗两套主题）。
//!
//! 上游语义（`ref/pi-0.87.1/`）：
//! - `theme` 是字符串，自动模式编码成 `"<light>/<dark>"`（`settings-manager.ts:782-797`，
//!   `getTheme()` 见到 `/` 就返回 `undefined` ⇒ 由终端外观决定，`theme.ts:60-66`）；
//! - Theme 子菜单有三种形态（`settings-selector.ts:236-430`）：单模列表（末项 `Automatic`）
//!   → 自动菜单（`Light theme` / `Dark theme` / `Apply` / `Change mode`）→ 亮/暗挑选。
//!
//! 改前：`ThemeSubmenu::picked()` 在 `Automatic` 行返回 `None`，Enter 什么都不做
//! （"自动模式未实现"，注释里也这么写）⇒ 用户没法切到自动模式。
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

fn has_node() -> bool {
    Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// 去转义后的可见文本（足够断言文案）。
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
        if ch == '\r' || ch == '\n' {
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    out
}

fn run_theme(theme_setting: &str, script: &str) -> Option<(String, serde_json::Value)> {
    let tmp = std::env::temp_dir().join(format!(
        "pi-rs-theme-{}-{:?}",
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
        format!(
            r#"{{"defaultProvider":"openai-completions","defaultModel":"mock-model","theme":"{theme_setting}"}}"#
        ),
    )
    .expect("写 settings");
    // 有模型才不会落到 "No models available" 分支，面板才打得开。
    std::fs::write(
        agent.join("models.json"),
        r#"{"providers":{"openai-completions":{"baseUrl":"http://127.0.0.1:1/v1",
            "api":"openai-completions","apiKey":"k",
            "models":[{"id":"mock-model","input":["text"],"contextWindow":200000}]}}}"#,
    )
    .expect("写 models");
    let keys = tmp.join("keys.json");
    std::fs::write(&keys, script).expect("写 keys");
    let raw = tmp.join("raw.bin");
    let code = tmp.join("code.txt");
    std::fs::write(&tmp, b"").ok();
    std::fs::create_dir_all(&tmp).expect("建 tmp");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("110")
        .arg("--rows")
        .arg("40")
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
        .env("COLORFGBG", "15;0")
        .env("LANG", "zh_CN.UTF-8")
        .env("LC_ALL", "zh_CN.UTF-8")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    let screen = screen_of(&raw);
    let settings: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(agent.join("settings.json")).expect("读 settings"),
    )
    .expect("合法 JSON");
    let _ = std::fs::remove_dir_all(&tmp);
    Some((screen, settings))
}

/// `theme = "light/dark"` ⇒ 打开 Theme 子菜单直接进自动菜单，四行文案与上游一致；
/// 选中 `Apply` 回到 `/settings` 主列表，落盘仍是 `"light/dark"`。
#[test]
fn automatic_theme_menu_opens_and_applies() {
    if !has_node() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    let Some((screen, settings)) = run_theme(
        "light/dark",
        r#"[{"waitStable":{"quietMs":1500,"timeoutMs":60000}},
            {"text":"/settings"},{"delayMs":500},{"text":"\r"},{"delayMs":700},
            {"text":"theme"},{"delayMs":400},{"text":"\r"},{"delayMs":800},
            {"text":"\u001b[B"},{"delayMs":200},{"text":"\u001b[B"},{"delayMs":300},
            {"text":"\r"},{"delayMs":900},{"mark":"applied"},
            {"text":"\u001b"},{"delayMs":300},
            {"text":"\u0003"},{"delayMs":300},{"text":"\u0004"},{"delayMs":900}]"#,
    ) else {
        eprintln!("跳过：pty 未产出");
        return;
    };
    for needle in [
        "Automatic Theme",
        "Light theme",
        "Dark theme",
        "Apply",
        "Change mode",
    ] {
        assert!(
            screen.contains(needle),
            "自动菜单缺少 {needle:?}。屏幕：\n{screen}"
        );
    }
    // 两行的当前值就是 `"light/dark"` 拆出来的两半。
    assert!(
        screen.contains("light") && screen.contains("dark"),
        "亮/暗两行应显示当前主题值。屏幕：\n{screen}"
    );
    // `Apply` 之后回到 `/settings` 主列表（描述行是 Auto-compact 的）。
    assert!(
        screen.contains("Color theme for the interface")
            || screen.contains("Automatically compact context"),
        "Apply 之后应回到 /settings 主列表。屏幕：\n{screen}"
    );
    assert_eq!(
        settings.get("theme").and_then(serde_json::Value::as_str),
        Some("light/dark"),
        "Apply 应把自动模式写回为 `\"<light>/<dark>\"`"
    );
}

/// 移动光标只做**预览**（ref 的 `onThemePreview`），不落盘；`Esc` 退出后设置保持不变。
#[test]
fn moving_in_the_theme_submenu_only_previews() {
    if !has_node() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    let Some((_screen, settings)) = run_theme(
        "dark",
        r#"[{"waitStable":{"quietMs":1500,"timeoutMs":60000}},
            {"text":"/settings"},{"delayMs":500},{"text":"\r"},{"delayMs":700},
            {"text":"theme"},{"delayMs":400},{"text":"\r"},{"delayMs":700},
            {"text":"\u001b[A"},{"delayMs":300},{"text":"\u001b[B"},{"delayMs":300},
            {"text":"\u001b[B"},{"delayMs":300},
            {"text":"\u001b"},{"delayMs":300},{"text":"\u001b"},{"delayMs":300},
            {"text":"\u0003"},{"delayMs":300},{"text":"\u0004"},{"delayMs":900}]"#,
    ) else {
        eprintln!("跳过：pty 未产出");
        return;
    };
    assert_eq!(
        settings.get("theme").and_then(serde_json::Value::as_str),
        Some("dark"),
        "预览/取消不应写盘（ref 只在确认后 `setTheme`）"
    );
}

/// 单模里选 `Automatic` → `Change mode` 能来回切换；`Esc` 在挑主题时只退回自动菜单。
///
/// 这条只用界面文案断言（状态机细节由 `settings_selector::theme_tests` 覆盖）。
#[test]
fn single_theme_can_switch_to_automatic_mode() {
    if !has_node() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    let Some((screen, _settings)) = run_theme(
        "dark",
        r#"[{"waitStable":{"quietMs":1500,"timeoutMs":60000}},
            {"text":"/settings"},{"delayMs":500},{"text":"\r"},{"delayMs":700},
            {"text":"theme"},{"delayMs":400},{"text":"\r"},{"delayMs":700},
            {"text":"\u001b[A"},{"delayMs":250},
            {"text":"\r"},{"delayMs":800},{"mark":"automatic"},
            {"text":"\u001b"},{"delayMs":250},{"text":"\u001b"},{"delayMs":250},
            {"text":"\u001b"},{"delayMs":250},
            {"text":"\u0003"},{"delayMs":300},{"text":"\u0004"},{"delayMs":900}]"#,
    ) else {
        eprintln!("跳过：pty 未产出");
        return;
    };
    // 单模里 Enter 落在 `Automatic`（第 0 行）⇒ 进入自动菜单。
    assert!(
        screen.contains("Automatic Theme") && screen.contains("Change mode"),
        "单模里选 Automatic 应进入自动菜单。屏幕：\n{screen}"
    );
}
