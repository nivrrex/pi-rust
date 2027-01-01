//! F258：扩展侧 `ctx.modelRegistry` / `ctx.scopedModels` 与 `pi.setModel`。
//!
//! 真实使用方 `pi-remote-control` 的 `selectableModels()` 直接读这两个字段；
//! 缺了会让远程模型列表为空。命令 handler 里调 `pi.setModel` 必须能穿过
//! host action 通道回到 TUI 完成切换，而不是只拿到 `false`。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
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

fn write_probe(agent: &Path) {
    let ext = agent.join("extensions/probe");
    std::fs::create_dir_all(&ext).expect("建扩展目录");
    std::fs::write(
        ext.join("index.mjs"),
        r#"export default function(pi) {
  pi.on("session_start", (_e, ctx) => {
    const available = ctx.modelRegistry?.getAvailableSnapshot?.() ?? [];
    const scoped = ctx.scopedModels ?? [];
    pi.appendEntry("probe", {
      available: available.length,
      scoped: scoped.length,
      ids: available.map((model) => model.id),
    });
  });
  // F278：`ctx.newSession()` 现在会**真的切会话**（ref `handleClearCommand`），
  // 切完之后 `appendEntry` 写进新会话，而新会话在首条 assistant 之前不落盘
  // （ref `session-manager.ts:1167-1184`）⇒ 这里把返回值写进标记文件。
  // F278/F279：`ctx.newSession()` 与 `ctx.fork()` 一样是**同步 RPC**，
  // 而命令 handler 本身跑在扩展宿主线程上 —— 在 handler 里等它会自等待
  // （宿主等 handler 返回、handler 等宿主回执）。这里只验证"方法存在且是函数"，
  // 真正的执行路径由 `t_f278_ctx_new_session` 用 `session_start` 覆盖。
  pi.registerCommand("ctxstub", { description: "ctx stub", handler: async (_args, ctx) => {
    const { writeFileSync } = await import("node:fs");
    try {
      writeFileSync(process.env.CTXSTUB_MARK || "/dev/null",
        JSON.stringify({ cancelled: typeof ctx.newSession !== "function" }));
    } catch {}
  }});
  pi.registerCommand("ctxprobe", { description: "ctx", handler: async (_args, ctx) => {
    const options = ctx.getSystemPromptOptions();
    await ctx.waitForIdle();
    pi.appendEntry("ctxprobe", { cwd: options.cwd });
  }});
  pi.registerCommand("runexec", { description: "exec", handler: async () => {
    const result = await pi.exec("printf", ["EXEC_OK"]);
    pi.appendEntry("exec", result);
  }});
  pi.registerCommand("switchmodel", { description: "switch", handler: async (_args, ctx) => {
    const available = ctx.modelRegistry?.getAvailableSnapshot?.() ?? [];
    const target = available.find((model) => model.id === "m2");
    const ok = target ? await pi.setModel(target) : false;
    pi.appendEntry("switch", { ok });
  }});
}
"#,
    )
    .expect("写扩展");
}

#[test]
fn extension_sees_models_and_can_set_model() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    for dir in [&agent, &home, &work] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    write_probe(&agent);
    std::fs::write(
        agent.join("settings.json"),
        r#"{"theme":"dark","defaultProvider":"p","defaultModel":"m1","hideThinkingBlock":true}"#,
    )
    .expect("写 settings");
    std::fs::write(
        agent.join("models.json"),
        r#"{"providers":{"p":{"baseUrl":"http://127.0.0.1:1/v1","api":"openai-completions","apiKey":"k","models":[{"id":"m1","contextWindow":200000},{"id":"m2","contextWindow":200000}]}}}"#,
    )
    .expect("写 models");
    let keys = tmp.path().join("keys.json");
    std::fs::write(
        &keys,
        // **`/ctxstub` 放最后**：F278 起 `ctx.newSession()` 会真的切会话，
        // 切完之后其它命令的 `appendEntry` 会写进新会话，而新会话在首条 assistant
        // 之前不落盘（ref `session-manager.ts:1167-1184`）⇒ 读不到那些探针条目。
        r#"[{"delayMs":1500},{"text":"/ctxprobe"},{"raw":"\r"},{"delayMs":800},{"text":"/runexec"},{"raw":"\r"},{"delayMs":1000},{"text":"/switchmodel"},{"raw":"\r"},{"delayMs":3500},{"text":"/ctxstub"},{"raw":"\r"},{"delayMs":2500},{"raw":"\u0004"},{"delayMs":800}]"#, 
    )
    .expect("写 keys");
    let raw = tmp.path().join("raw.bin");
    let code = tmp.path().join("code.txt");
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
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", agent.join("sessions"))
        .env("PI_NODE", &node)
        .env("HOME", &home)
        // F278：`ctx.newSession` 会真的切会话，探针改为写标记文件。
        .env("CTXSTUB_MARK", tmp.path().join("ctxstub.json"))
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");

    let sessions = agent.join("sessions");
    let session = std::fs::read_dir(&sessions)
        .expect("会话目录")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .expect("会话文件");
    let text = std::fs::read_to_string(session).expect("读会话");
    let mut probe = None;
    let mut switched = None;
    let mut exec_result = None;
    let mut ctxprobe = None;
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("type").and_then(|v| v.as_str()) != Some("custom") {
            continue;
        }
        match value.get("customType").and_then(|v| v.as_str()) {
            Some("probe") => probe = value.get("data").cloned(),
            Some("switch") => switched = value.get("data").cloned(),
            Some("exec") => exec_result = value.get("data").cloned(),
            Some("ctxprobe") => ctxprobe = value.get("data").cloned(),
            _other => {}
        }
    }
    let probe = probe.expect("session_start 探针条目");
    assert_eq!(
        probe.get("available").and_then(|v| v.as_u64()),
        Some(2),
        "{probe}"
    );
    assert_eq!(
        probe.get("scoped").and_then(|v| v.as_u64()),
        Some(0),
        "{probe}"
    );
    let switched = switched.expect("switch 探针条目");
    assert_eq!(
        switched.get("ok").and_then(|v| v.as_bool()),
        Some(true),
        "{switched}"
    );

    // F278：`ctx.newSession()` 现在是真实现（ref `handleClearCommand`），
    // 请求被执行时返回 `cancelled:false`；证据写在标记文件里（切会话后
    // `appendEntry` 会落到尚未落盘的新会话）。
    let stub_text =
        std::fs::read_to_string(tmp.path().join("ctxstub.json")).expect("ctx.newSession 探针文件");
    assert!(
        stub_text.contains("\"cancelled\":false"),
        "命令 ctx 上应存在 `newSession()`（值 false = 是函数）：{stub_text}"
    );
    let ctxprobe = ctxprobe.expect("ctxprobe 条目");
    assert_eq!(
        ctxprobe.get("cwd").and_then(|v| v.as_str()),
        Some(work.to_string_lossy().as_ref()),
        "{ctxprobe}"
    );
    let exec_result = exec_result.expect("exec 探针条目");
    assert_eq!(
        exec_result.get("stdout").and_then(|v| v.as_str()),
        Some("EXEC_OK"),
        "{exec_result}"
    );
    assert_eq!(
        exec_result.get("code").and_then(|v| v.as_i64()),
        Some(0),
        "{exec_result}"
    );

    let screen = String::from_utf8_lossy(&std::fs::read(&raw).expect("读 raw")).to_string();
    assert!(
        screen.contains("Switched to m2"),
        "pi.setModel 应在 TUI 完成切换；屏幕：{screen}"
    );
}
