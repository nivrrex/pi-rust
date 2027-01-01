//! F346：`/settings → Default thinking level per model` 的第 2 步（档位列表 + 清除覆盖）。
//!
//! 上游语义（`ref/pi-0.87.1/packages/coding-agent/src/modes/interactive/components/settings-selector.ts:589-680`）：
//! - 第 1 步列**全部可用模型**（当前模型排最前），第 2 步列该模型支持的档位；
//! - 档位行带 `✓` 标出 `modelThinkingLevels["provider/modelId"]` 的当前值；
//! - 已有覆盖时末尾追加 `(clear override)`，选中它删除覆盖（`removeModelThinkingLevel`）。
//!
//! 改前：`activate()` 在第 2 步写死返回 `"off"`，面板也只有一行 `off` ⇒
//! 推理模型的档位一个都选不了，也没法清除覆盖。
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

/// 打开 `/settings → Per-Model Thinking Level` 第 2 步并执行 `extra` 里的按键。
fn run(extra: &str) -> Option<(String, serde_json::Value)> {
    let tmp = std::env::temp_dir().join(format!(
        "pi-rs-mt-{}-{:?}",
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
    // 一个推理模型 + 一个普通模型；推理模型已有 `medium` 覆盖。
    std::fs::write(
        agent.join("models.json"),
        r#"{"providers":{"openai-completions":{"baseUrl":"http://127.0.0.1:1/v1",
            "api":"openai-completions","apiKey":"k","models":[
              {"id":"reasoner","input":["text"],"contextWindow":200000,"reasoning":true},
              {"id":"plain","input":["text"],"contextWindow":200000}]}}}"#,
    )
    .expect("写 models");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"openai-completions","defaultModel":"reasoner",
            "modelThinkingLevels":{"openai-completions/reasoner":"medium"}}"#,
    )
    .expect("写 settings");
    let script = format!(
        r#"[{{"waitStable":{{"quietMs":1500,"timeoutMs":60000}}}},
            {{"text":"/settings"}},{{"delayMs":500}},{{"text":"\r"}},{{"delayMs":700}},
            {{"text":"thinking level"}},{{"delayMs":400}},{{"text":"\r"}},{{"delayMs":700}},
            {{"text":"\r"}},{{"delayMs":700}},{{"mark":"step2"}},
            {extra}
            {{"text":"\u001b"}},{{"delayMs":250}},{{"text":"\u001b"}},{{"delayMs":250}},
            {{"text":"\u001b"}},{{"delayMs":250}},
            {{"text":"\u0003"}},{{"delayMs":300}},{{"text":"\u0004"}},{{"delayMs":900}}]"#
    );
    let keys = tmp.join("keys.json");
    std::fs::write(&keys, script).expect("写 keys");
    let raw = tmp.join("raw.bin");
    let code = tmp.join("code.txt");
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

/// 第 2 步列出推理模型的全部档位、`✓` 标当前覆盖、末尾有 `(clear override)`。
#[test]
fn step_two_lists_levels_and_marks_the_override() {
    if !has_node() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    let Some((screen, _settings)) = run("") else {
        eprintln!("跳过：pty 未产出");
        return;
    };
    for needle in [
        "off",
        "minimal",
        "low",
        "medium",
        "high",
        "(clear override)",
    ] {
        assert!(
            screen.contains(needle),
            "第 2 步缺少 {needle:?}。屏幕：\n{screen}"
        );
    }
    assert!(
        screen.contains("✓ medium"),
        "当前覆盖档位应打勾。屏幕：\n{screen}"
    );
}

/// 选中另一档位 ⇒ 写进 `modelThinkingLevels`。
#[test]
fn selecting_a_level_persists_the_override() {
    if !has_node() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    // 默认选中项落在 `medium`（索引 3），下移一次是 `high`。
    let Some((_screen, settings)) =
        run(r#"{"text":"\u001b[B"},{"delayMs":300},{"text":"\r"},{"delayMs":800},"#)
    else {
        eprintln!("跳过：pty 未产出");
        return;
    };
    assert_eq!(
        settings
            .get("modelThinkingLevels")
            .and_then(|map| map.get("openai-completions/reasoner"))
            .and_then(serde_json::Value::as_str),
        Some("high"),
        "选中的档位应写进 modelThinkingLevels"
    );
}

/// 选中 `(clear override)` ⇒ 删掉该模型的覆盖。
#[test]
fn selecting_clear_override_removes_the_entry() {
    if !has_node() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    // `medium` 在索引 3，clear 行在索引 5 ⇒ 下移两次。
    let Some((_screen, settings)) = run(
        r#"{"text":"\u001b[B"},{"delayMs":200},{"text":"\u001b[B"},{"delayMs":300},
           {"text":"\r"},{"delayMs":800},"#,
    ) else {
        eprintln!("跳过：pty 未产出");
        return;
    };
    assert!(
        settings
            .get("modelThinkingLevels")
            .and_then(|map| map.get("openai-completions/reasoner"))
            .is_none(),
        "clear override 应删除该条目。settings：{settings}"
    );
}
