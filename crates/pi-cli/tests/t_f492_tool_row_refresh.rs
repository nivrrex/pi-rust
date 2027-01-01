//! F492：transcript 重建（/tree、/resume、/import、压缩、fork/new）后，工具行必须重新
//! 请求扩展折叠，而不是因为旧 `(id, digest)` 命中缓存永久停在原生块。
//!
//! 复现路径：扩展原型补丁把工具行折叠成 `COLLAPSED:<name>:<id>`；启动后先正常折叠，
//! 再通过扩展命令 `/nav` 触发 `ctx.navigateTree` 重建同一会话的 transcript（toolCallId
//! 不变、digest 不变）——旧缓存命中时不会重发请求，重建后的行 `collapsed_row=None`，
//! 最终退回原生块；修复后应再次折叠。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::path::{Path, PathBuf};
use std::process::Command;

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

fn write_agent(agent: &Path, extension: &str) {
    std::fs::create_dir_all(agent.join("extensions/refresh-probe")).expect("建扩展目录");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"theme":"dark","defaultProvider":"p","defaultModel":"m"}"#,
    )
    .expect("写 settings");
    std::fs::write(
        agent.join("models.json"),
        r#"{"providers":{"p":{"baseUrl":"http://127.0.0.1:1/v1","api":"openai-completions","apiKey":"DUMMY","models":[{"id":"m"}]}}}"#,
    )
    .expect("写 models");
    std::fs::write(
        agent.join("extensions/refresh-probe/package.json"),
        r#"{"type":"module","name":"refresh-probe"}"#,
    )
    .expect("写 package.json");
    std::fs::write(agent.join("extensions/refresh-probe/index.js"), extension).expect("写扩展");
}

const COLLAPSE_EXTENSION: &str = r#"import { ToolExecutionComponent } from "@earendil-works/pi-coding-agent";
export default function probe(pi) {
  let installed = false;
  pi.on("session_start", (_event, ctx) => {
    if (installed) return;
    installed = true;
    const proto = ToolExecutionComponent?.prototype;
    if (!proto || typeof proto.render !== "function") return;
    const original = proto.render;
    proto.render = function render(width) {
      if (this.expanded === true || this.hideComponent === true) return original.call(this, width);
      const theme = ctx?.ui?.theme;
      if (!theme) return original.call(this, width);
      return [`  COLLAPSED:${String(this.toolName)}:${String(this.toolCallId)}`];
    };
  });
  pi.registerCommand("nav", {
    description: "navigate tree in test",
    handler: async (_args, ctx) => {
      await ctx.navigateTree("u2", { summarize: false });
    },
  });
}
"#;

fn write_session(path: &Path, cwd: &Path) {
    let header = serde_json::json!({
        "type": "session",
        "id": "s0",
        "parentId": serde_json::Value::Null,
        "timestamp": "2026-01-01T00:00:00Z",
        "cwd": cwd.display().to_string(),
        "version": 3,
    });
    let usage = serde_json::json!({
        "input": 10, "output": 5, "cacheRead": 0, "cacheWrite": 0,
        "totalTokens": 15,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}
    });
    let entries = [
        header,
        serde_json::json!({
            "type": "message", "id": "u1", "parentId": "s0",
            "timestamp": "2026-01-01T00:00:01Z",
            "message": {"role": "user", "content": [{"type": "text", "text": "第1问"}]},
        }),
        serde_json::json!({
            "type": "message", "id": "a1", "parentId": "u1",
            "timestamp": "2026-01-01T00:00:02Z",
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "第1答"},
                    {"type": "toolCall", "id": "call_bash1", "name": "bash", "arguments": {"command": "echo stale-row"}}
                ],
                "api": "openai-completions", "provider": "p", "model": "m",
                "usage": usage, "stopReason": "toolUse", "timestamp": 1
            },
        }),
        serde_json::json!({
            "type": "message", "id": "r1", "parentId": "a1",
            "timestamp": "2026-01-01T00:00:03Z",
            "message": {
                "role": "toolResult", "toolCallId": "call_bash1", "toolName": "bash",
                "content": [{"type": "text", "text": "stale-row"}],
                "isError": false, "details": {"exitCode": 0}, "timestamp": 2
            },
        }),
        serde_json::json!({
            "type": "message", "id": "u2", "parentId": "r1",
            "timestamp": "2026-01-01T00:00:04Z",
            "message": {"role": "user", "content": [{"type": "text", "text": "第2问"}]},
        }),
        serde_json::json!({
            "type": "message", "id": "a2", "parentId": "u2",
            "timestamp": "2026-01-01T00:00:05Z",
            "message": {
                "role": "assistant", "content": [{"type": "text", "text": "第2答"}],
                "api": "openai-completions", "provider": "p", "model": "m",
                "usage": usage, "stopReason": "stop", "timestamp": 3
            },
        }),
    ];
    let body: Vec<String> = entries.iter().map(ToString::to_string).collect();
    std::fs::write(path, body.join("\n") + "\n").expect("写会话");
}

#[test]
fn tree_rebuild_re_requests_collapsed_tool_rows() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    let sess = tmp.path().join("sessions");
    for dir in [&agent, &home, &work, &sess] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    write_agent(&agent, COLLAPSE_EXTENSION);
    let session = sess.join("2026-01-01T00-00-00-000Z_s0.jsonl");
    write_session(&session, &work);

    let keys = tmp.path().join("keys.json");
    std::fs::write(&keys, "[]").expect("写 keys");
    let dump = tmp.path().join("dump");
    let raw = tmp.path().join("raw.bin");
    let code = tmp.path().join("code.txt");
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
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("--session")
        .arg(&session)
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("PI_NODE", &node)
        .env("HOME", &home)
        .env("COLORTERM", "")
        .env("PI_TEST_DUMP", &dump)
        .env("PI_TEST_KEYS", "type:/nav,escape,enter,ctrl+c,ctrl+d")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    assert_eq!(
        std::fs::read_to_string(&code).expect("读退出码").trim(),
        "0",
        "TUI 应正常退出"
    );

    let mut steps: Vec<(u32, String)> = std::fs::read_dir(&dump)
        .expect("读 dump")
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let step = name
                .strip_prefix("step-")?
                .strip_suffix(".txt")?
                .parse()
                .ok()?;
            let text = std::fs::read_to_string(entry.path()).ok()?;
            Some((step, text))
        })
        .collect();
    steps.sort_by_key(|(step, _)| *step);
    let after_nav = steps
        .iter()
        .rev()
        .find(|(_, text)| text.contains("Navigated to selected point"))
        .map(|(_, text)| text.as_str())
        .unwrap_or_else(|| panic!("应出现导航后的屏幕快照；steps={steps:?}"));
    assert!(
        after_nav.contains("COLLAPSED:bash:call_bash1"),
        "transcript 重建后工具行应重新折叠，而不是停在原生块。导航后屏幕：\n{after_nav}"
    );
    assert!(
        !after_nav.contains("$ echo stale-row"),
        "transcript 重建后不应退回原生工具块。导航后屏幕：\n{after_nav}"
    );
}

#[test]
fn transient_render_failure_retries_instead_of_disabling_tool_rows() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    let sess = tmp.path().join("sessions");
    for dir in [&agent, &home, &work, &sess] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    // 第一次 render 卡住 1.6s（超过宿主 1s RPC 超时）→ 宿主收到 failed 批；
    // 修复前会把 tool_row_disabled 置 true，后续所有工具行永久停在原生块；
    // 修复后应重试并折叠。
    let slow_extension = r#"import { ToolExecutionComponent } from "@earendil-works/pi-coding-agent";
export default function probe(pi) {
  let installed = false;
  let renders = 0;
  pi.on("session_start", (_event, ctx) => {
    if (installed) return;
    installed = true;
    const proto = ToolExecutionComponent?.prototype;
    if (!proto || typeof proto.render !== "function") return;
    const original = proto.render;
    proto.render = function render(width) {
      renders += 1;
      if (renders === 1) {
        const end = Date.now() + 1600;
        while (Date.now() < end) {}
      }
      if (this.expanded === true || this.hideComponent === true) return original.call(this, width);
      const theme = ctx?.ui?.theme;
      if (!theme) return original.call(this, width);
      return [`  COLLAPSED:${String(this.toolName)}:${String(this.toolCallId)}`];
    };
  });
}
"#;
    write_agent(&agent, slow_extension);
    let session = sess.join("2026-01-01T00-00-00-000Z_s0.jsonl");
    write_session(&session, &work);
    let keys = tmp.path().join("keys.json");
    std::fs::write(&keys, "[]").expect("写 keys");
    let dump = tmp.path().join("dump");
    let raw = tmp.path().join("raw.bin");
    let code = tmp.path().join("code.txt");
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
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("--session")
        .arg(&session)
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("PI_NODE", &node)
        .env("HOME", &home)
        .env("COLORTERM", "")
        .env("PI_TEST_DUMP", &dump)
        .env("PI_TEST_KEYS", "ctrl+d")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    let mut steps: Vec<(u32, String)> = std::fs::read_dir(&dump)
        .expect("读 dump")
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let step = name
                .strip_prefix("step-")?
                .strip_suffix(".txt")?
                .parse()
                .ok()?;
            let text = std::fs::read_to_string(entry.path()).ok()?;
            Some((step, text))
        })
        .collect();
    steps.sort_by_key(|(step, _)| *step);
    let last = steps
        .last()
        .map(|(_, text)| text.as_str())
        .unwrap_or_else(|| panic!("应写出屏幕快照；steps={steps:?}"));
    assert!(
        last.contains("COLLAPSED:bash:call_bash1"),
        "一次超时后应重试折叠，而不是永久禁用工具行请求。屏幕：\n{last}"
    );
    assert!(
        !last.contains("$ echo stale-row"),
        "一次超时后不应停在原生工具块。屏幕：\n{last}"
    );
}
