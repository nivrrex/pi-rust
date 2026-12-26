//! `before_provider_headers` 必须按上游对象/原地修改契约工作，并覆盖压缩摘要请求。
//!
//! 回归背景：pi-agent-resilience 通过 `before_provider_headers` 给 `command-code`
//! 注入 `CommandCode-Session-Id`。pi-rs 此前：①事件 `headers` 是 `[name,value]` 数组且
//! 只读返回值，与上游 `Record<string,string>` 原地修改契约不符；②压缩/分支摘要请求
//! 不派发该钩子。结果摘要请求仍 400 `session_id_required`。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::path::Path;
use std::sync::{Arc, Mutex};

use pi_ai::provider::{BoxFuture, Provider, ProviderError, ProviderRequest, Stream};
use pi_cli::auto_compaction::{perform_auto_compaction, CompactionConfig};
use pi_cli::session_writer::SessionWriter;
use pi_core::agent::compaction::CompactionSettings;
use pi_core::session::SessionEntry;

const COMMANDCODE_FIXTURE: &str = r#"
export default function commandCodeProbe(pi) {
  pi.on("before_provider_headers", (event, ctx) => {
    const model = ctx?.model;
    const isCommandCode = model?.provider === "command-code" ||
      (typeof model?.baseUrl === "string" && model.baseUrl.includes("commandcode.ai"));
    if (!isCommandCode) return;
    const sessionId = ctx?.sessionManager?.getSessionId?.();
    if (typeof sessionId !== "string" || sessionId.length === 0) return;
    event.headers["CommandCode-Session-Id"] = sessionId;
  });
}
"#;

fn node_path() -> Option<std::path::PathBuf> {
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then(|| std::path::PathBuf::from(text))
}

fn install_probe(agent: &Path) {
    let target = agent.join("extensions/commandcode-probe");
    std::fs::create_dir_all(&target).expect("建目录");
    std::fs::write(target.join("index.mjs"), COMMANDCODE_FIXTURE).expect("写扩展");
}

struct CaptureHeaders {
    seen: Mutex<Vec<Vec<(String, String)>>>,
}

impl Provider for CaptureHeaders {
    fn stream<'a>(
        &'a self,
        request: ProviderRequest,
    ) -> BoxFuture<'a, Result<Stream, ProviderError>> {
        if let Ok(mut guard) = self.seen.lock() {
            guard.push(request.headers.clone());
        }
        Box::pin(async move {
            Err(ProviderError::http(
                400,
                "Bad Request",
                r#"{"error":{"message":"stop after capture"}}"#.to_string(),
                None,
            ))
        })
    }
}

fn session_entries(dir: &Path) -> (SessionWriter, Vec<SessionEntry>) {
    let sessions = dir.join("sessions");
    std::fs::create_dir_all(&sessions).expect("建会话目录");
    let mut writer =
        SessionWriter::create(&sessions, dir, "command-code", "m", "medium").expect("建会话");
    for index in 0..60 {
        writer
            .append_message(&pi_ai::message::Message::User {
                content: pi_ai::UserContent::Text(format!("第 {index} 条：{}", "x".repeat(1200))),
                timestamp: index,
                extra: serde_json::Map::new(),
            })
            .expect("写消息");
    }
    writer.flush_pending().expect("落盘会话");
    let entries = pi_core::session_io::SessionFile::read(writer.path())
        .expect("读会话")
        .entries;
    (writer, entries)
}

#[tokio::test]
async fn compaction_summary_headers_pass_through_before_provider_headers() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let agent = tempfile::tempdir().expect("agent");
    install_probe(agent.path());
    std::env::set_var("PI_CODING_AGENT_DIR", agent.path());
    std::env::set_var("PI_NODE", node);
    let cwd = std::env::current_dir().expect("cwd");
    pi_cli::ext_tools::configure_ctx(&cwd, "tui", true);
    pi_cli::ext_tools::set_ctx_model_object("m", "command-code", false, 100_000);
    pi_cli::ext_tools::set_session_id(Some("sess-stable-1".to_string()));
    let _tools = pi_cli::print_mode::default_tools(&pi_cli::args::Args::default());
    pi_cli::ext_tools::reload_host(agent.path(), &cwd).expect("重启宿主");

    // 上游契约：event.headers 是对象，处理器原地修改即可（无需返回值）。
    let transformed = pi_cli::ext_tools::transform_provider_headers(vec![(
        "x-keep".to_string(),
        "keep".to_string(),
    )]);
    assert!(
        transformed.contains(&(
            "CommandCode-Session-Id".to_string(),
            "sess-stable-1".to_string()
        )),
        "对象原地修改应被回传：{transformed:?}"
    );

    let work = tempfile::tempdir().expect("work");
    let (mut writer, entries) = session_entries(work.path());
    let provider = Arc::new(CaptureHeaders {
        seen: Mutex::new(Vec::new()),
    });
    let config = CompactionConfig {
        settings: CompactionSettings {
            enabled: true,
            reserve_tokens: 1,
            keep_recent_tokens: 1,
        },
        context_window: 100_000,
        model: "m".to_string(),
        model_provider: "command-code".to_string(),
        model_max_tokens: 1024,
        model_reasoning: false,
        thinking_level: None,
    };
    // 摘要 provider 返回确定性 400（不重试），只为捕获真实发起的请求头。
    let result = perform_auto_compaction(
        &entries,
        &config,
        None,
        Some("threshold"),
        false,
        None,
        provider.as_ref(),
        &mut writer,
    )
    .await;
    assert!(result.is_err(), "假 provider 返回 400，压缩应失败");
    let seen = provider.seen.lock().expect("锁").clone();
    assert_eq!(seen.len(), 1, "应发起一次摘要请求");
    assert!(
        seen[0].contains(&(
            "CommandCode-Session-Id".to_string(),
            "sess-stable-1".to_string()
        )),
        "压缩摘要请求必须经过 before_provider_headers 注入：{:?}",
        seen[0]
    );
}
