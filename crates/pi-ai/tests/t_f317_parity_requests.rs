//! F317 审计夹具：TS（ref 0.87.1，node 直接跑 .ts）与 Rust 用同一份输入构造请求体，
//! 比较解析后的 JSON 是否相等。
//!
//! 期望来自 `tools/oracle/parity/ts-capture.mjs`（走 `streamSimple`，即 coding-agent
//! 实际调用的入口，见 ref `core/sdk.ts:385`），夹具在 `fixtures/parity-requests/`。
//!
//! 比较口径是**解析后相等**：TS 键序是插入序、pi-rs 侧 `serde_json::Map` 是字典序，
//! 键序差异已单独登记，这里只管语义。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use pi_ai::ProviderRequest;
use serde_json::Value;

mod common;

fn workspace() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("crate 在工作区根下")
        .to_path_buf()
}

fn load(name: &str) -> Value {
    let path = workspace().join(format!("fixtures/parity-requests/{name}.json"));
    let raw: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("有夹具")).expect("JSON");
    serde_json::from_str(raw["body"].as_str().expect("body 是字符串")).expect("请求体是 JSON")
}

fn names() -> Vec<String> {
    let path = workspace().join("fixtures/parity-requests/index.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("有 index")).expect("JSON")
}

fn tool() -> Value {
    serde_json::json!({
        "type": "object",
        "properties": { "path": { "type": "string" } },
        "required": ["path"]
    })
}

fn tools() -> Vec<pi_ai::openai::ToolSpec> {
    vec![pi_ai::openai::ToolSpec {
        name: "read".to_string(),
        description: "Read a file.".to_string(),
        parameters: tool(),
    }]
}

fn text(t: &str) -> common::Block {
    common::Block::Text {
        text: t.to_string(),
    }
}

fn msg(role: common::Role, content: Vec<common::Block>) -> common::ContextMessage {
    common::ContextMessage {
        role,
        content,
        stop_reason: None,
    }
}

fn user(t: &str) -> common::ContextMessage {
    msg(common::Role::User, vec![text(t)])
}

fn assistant(t: &str) -> common::ContextMessage {
    msg(common::Role::Assistant, vec![text(t)])
}

/// 夹具对应的 provider 名与兼容性表（compat 由客户端按 provider/baseUrl/modelId 探测）。
fn provcompat(name: &str) -> (&'static str, pi_ai::compat::OpenAiCompat) {
    let provider = match name {
        "oc-deepseek" | "oc-deepseek-off" => "deepseek",
        "oc-opencode-go" => "opencode-go",
        "oc-zai" => "zai",
        "oc-openrouter" => "openrouter",
        _other => "mock",
    };
    (
        provider,
        pi_ai::compat::OpenAiCompat::detect(provider, "", "mock-model"),
    )
}

fn request_for(name: &str) -> Option<ProviderRequest> {
    let (system, messages, with_tools): (Option<&str>, Vec<common::ContextMessage>, bool) =
        match name {
            "oc-text-basic" | "or-text-basic" | "am-text-basic" => {
                (Some("You are a mock."), vec![user("hello")], false)
            }
            "oc-sections" => (
                Some("You are a mock.\n\n<cwd>\n/tmp\n</cwd>"),
                vec![user("hi")],
                false,
            ),
            "oc-mid-convo-system" => (
                None,
                vec![
                    // 第一份 system 正文 + 后续 sections patch（ref 会折叠到头部）。
                    common::ContextMessage {
                        role: common::Role::System,
                        content: vec![text("sys")],
                        stop_reason: None,
                    },
                    user("a"),
                    common::ContextMessage {
                        role: common::Role::System,
                        content: vec![text("<addendum>\nmore\n</addendum>")],
                        stop_reason: None,
                    },
                    user("b"),
                ],
                false,
            ),
            "oc-tools" => (Some("sys"), vec![user("read a.txt")], true),
            "am-tools" => (Some("sys"), vec![user("use a tool")], true),
            "or-tools" => (Some("sys"), vec![user("read a.txt")], true),
            "oc-tool-flow" => (
                Some("sys"),
                vec![
                    user("read it"),
                    common::ContextMessage {
                        role: common::Role::Assistant,
                        content: vec![common::Block::ToolUse {
                            id: "call_1".to_string(),
                            name: "read".to_string(),
                            input: serde_json::json!({"path": "a.txt"}),
                        }],
                        stop_reason: Some(pi_ai::StopReason::ToolUse),
                    },
                    msg(
                        common::Role::User,
                        vec![common::Block::ToolResult {
                            tool_use_id: "call_1".to_string(),
                            content: vec![text("file body")],
                            is_error: false,
                        }],
                    ),
                ],
                true,
            ),
            "or-tool-flow" => (
                Some("sys"),
                vec![
                    user("read it"),
                    common::ContextMessage {
                        role: common::Role::Assistant,
                        content: vec![common::Block::ToolUse {
                            id: "call_1".to_string(),
                            name: "read".to_string(),
                            input: serde_json::json!({"path": "a.txt"}),
                        }],
                        stop_reason: Some(pi_ai::StopReason::ToolUse),
                    },
                    msg(
                        common::Role::User,
                        vec![common::Block::ToolResult {
                            tool_use_id: "call_1".to_string(),
                            content: vec![text("file body")],
                            is_error: false,
                        }],
                    ),
                ],
                true,
            ),
            "am-tool-flow" => (
                Some("sys"),
                vec![
                    user("read it"),
                    common::ContextMessage {
                        role: common::Role::Assistant,
                        content: vec![common::Block::ToolUse {
                            id: "toolu_1".to_string(),
                            name: "read".to_string(),
                            input: serde_json::json!({"path": "a.txt"}),
                        }],
                        stop_reason: Some(pi_ai::StopReason::ToolUse),
                    },
                    msg(
                        common::Role::User,
                        vec![common::Block::ToolResult {
                            tool_use_id: "toolu_1".to_string(),
                            content: vec![text("file body")],
                            is_error: false,
                        }],
                    ),
                ],
                true,
            ),
            "oc-image" => (
                Some("sys"),
                vec![msg(
                    common::Role::User,
                    vec![
                        text("look"),
                        common::Block::Image {
                            media_type: "image/png".to_string(),
                            data: "iVBORw0KGgo=".to_string(),
                        },
                    ],
                )],
                false,
            ),
            "oc-reasoning" | "or-reasoning" | "oc-deepseek" | "oc-opencode-go" | "oc-zai"
            | "oc-openrouter" => (Some("sys"), vec![user("think")], false),
            "oc-deepseek-off" => (Some("sys"), vec![user("hi")], false),
            "oc-reasoning-replay" => (
                Some("sys"),
                vec![
                    user("think"),
                    msg(
                        common::Role::Assistant,
                        vec![
                            common::Block::Thinking {
                                thinking: "hmm".to_string(),
                                signature: Some("sig".to_string()),
                            },
                            text("done"),
                        ],
                    ),
                    user("again"),
                ],
                false,
            ),
            "am-thinking" => (
                Some("sys"),
                vec![
                    user("think"),
                    msg(
                        common::Role::Assistant,
                        vec![
                            common::Block::Thinking {
                                thinking: "hmm".to_string(),
                                signature: Some("sig".to_string()),
                            },
                            text("done"),
                        ],
                    ),
                    user("again"),
                ],
                false,
            ),
            "oc-cache-long" | "am-cache-long" => (
                Some("sys"),
                vec![user("one"), assistant("two"), user("three")],
                false,
            ),
            _other => return None,
        };
    let mut context = common::ctx_msgs(system.map(str::to_string), messages);
    let reasoning_model = matches!(
        name,
        "oc-reasoning"
            | "oc-reasoning-replay"
            | "or-reasoning"
            | "am-thinking"
            | "oc-deepseek"
            | "oc-deepseek-off"
            | "oc-opencode-go"
            | "oc-zai"
            | "oc-openrouter"
    );
    let reasoning = reasoning_model && name != "oc-deepseek-off";
    if reasoning {
        context.reasoning_effort = Some(
            match name {
                "oc-reasoning" => "high",
                "oc-reasoning-replay" => "medium",
                "oc-deepseek" => "high",
                "oc-zai" => "high",
                "oc-openrouter" => "low",
                _other => "medium",
            }
            .to_string(),
        );
    }
    // 运行时的 system 角色：`reasoning && compat.supportsDeveloperRole`（ref `:1225`）。
    // 夹具里 mock provider 名 = "mock"、baseUrl = 127.0.0.1，探测结果是"支持 developer"。
    context.reasoning_model = reasoning_model;
    // 运行时：`reasoning && compat.supportsDeveloperRole`（compat 由 provider/baseUrl/modelId 探测）。
    let compat = provcompat(name).1;
    if reasoning && compat.supports_developer_role {
        context.instruction_role = Some("developer".to_string());
    }
    let (session_id, cache_retention) = match name {
        "oc-cache-long" => (
            Some("sess-9".to_string()),
            pi_ai::compat::CacheRetention::Long,
        ),
        "am-cache-long" => (None, pi_ai::compat::CacheRetention::Long),
        _other => (None, pi_ai::compat::CacheRetention::default()),
    };
    let thinking = if name == "am-thinking" {
        pi_ai::anthropic::thinking_config_for_level(Some("medium"), None, 4096)
    } else {
        None
    };
    Some(ProviderRequest {
        model: "mock-model".to_string(),
        context,
        max_completion_tokens: 4096,
        tools: if with_tools { tools() } else { Vec::new() },
        thinking,
        headers: Vec::new(),
        session_id,
        cache_retention,
    })
}

#[test]
fn rust_request_bodies_match_the_typescript_capture() {
    let all = names();
    assert!(all.len() >= 18, "夹具数量应 >= 18，实际 {}", all.len());
    let mut mismatched: Vec<String> = Vec::new();
    let mut checked = 0usize;
    let mut skipped: Vec<String> = Vec::new();
    for name in all {
        let Some(request) = request_for(&name) else {
            skipped.push(name);
            continue;
        };
        let expected = load(&name);
        let (provider_for_compat, compat) = provcompat(&name);
        let actual = match name.get(..2).expect("前缀") {
            "oc" => pi_ai::openai::build_chat_completions_request_with_compat(
                &request,
                provider_for_compat,
                "",
                &compat,
            ),
            "or" => pi_ai::responses::build_responses_request(&request, ""),
            "am" => {
                let anthropic_tools: Vec<pi_ai::anthropic::ToolSpecAnthropic> = request
                    .tools
                    .iter()
                    .map(|tool| pi_ai::anthropic::ToolSpecAnthropic {
                        name: tool.name.clone(),
                        description: tool.description.clone(),
                        input_schema: tool.parameters.clone(),
                        eager_input_streaming: true,
                    })
                    .collect();
                pi_ai::anthropic::build_messages_request_with_thinking(
                    &request,
                    &anthropic_tools,
                    request.thinking,
                )
            }
            _other => {
                skipped.push(name);
                continue;
            }
        };
        checked += 1;
        if actual != expected {
            mismatched.push(format!(
                "--- {name}\n  TS : {}\n  RS : {}",
                serde_json::to_string(&expected).expect("JSON"),
                serde_json::to_string(&actual).expect("JSON")
            ));
        }
    }
    assert!(
        skipped.is_empty(),
        "以下用例没有对应的 Rust 输入映射（应补齐或删除夹具）：{skipped:?}"
    );
    assert!(checked >= 18, "至少比对 18 个用例，实际 {checked}");
    assert!(
        mismatched.is_empty(),
        "{} / {checked} 个用例请求体不一致：\n{}",
        mismatched.len(),
        mismatched.join("\n")
    );
}
