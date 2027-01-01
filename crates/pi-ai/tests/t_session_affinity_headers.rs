//! 通用 provider 会话亲和头（compat.sendSessionAffinityHeaders / sessionAffinityFormat）。
//!
//! 对应上游 TS：
//! - `openai-completions.ts:770-779`：`session_id` / `x-client-request-id` /
//!   `x-session-affinity`（openai），或 `x-session-id`（openrouter）；
//! - `openai-responses.ts:258-266`：`session_id` + `x-client-request-id`（openai），
//!   或 `x-session-id`（openrouter）；
//! - `anthropic-messages.ts:966-969`：`x-session-affinity`，或 `x-session-id`（openrouter）；
//! - `cacheRetention === "none"` 时不发送（`cacheSessionId` 变为 undefined）。
//!
//! 真实场景：`command-code` 等网关要求会话亲和头；此前 pi-rs 解析了 models.json 的
//! `compat.sendSessionAffinityHeaders` 却从未在请求里下发，导致 `400 Missing session ID`。

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::Duration;

use pi_ai::anthropic::AnthropicMessagesClient;
use pi_ai::compat::{
    session_affinity_headers, CacheRetention, OpenAiCompat, SessionAffinityApi,
    SessionAffinityFormat,
};
use pi_ai::config::{ModelsConfig, ResolvedModel};
use pi_ai::openai::ChatCompletionsClient;
use pi_ai::responses::ResponsesClient;
use pi_ai::{Provider, ProviderRequest};

fn resolved(provider: &str, api: &str, base_url: &str, compat: Option<&str>) -> ResolvedModel {
    let compat_field = compat
        .map(|value| format!(",\"compat\":{value}"))
        .unwrap_or_default();
    let text = format!(
        "{{\"providers\":{{\"{provider}\":{{\"api\":\"{api}\",\"baseUrl\":\"{base_url}\",\
         \"apiKey\":\"test-key\",\"models\":[{{\"id\":\"mock-model\"{compat_field},\
         \"cost\":{{\"input\":1,\"output\":2,\"cacheRead\":0,\"cacheWrite\":0}}}}]}}}}}}"
    );
    let config: ModelsConfig = serde_json::from_str(&text).expect("夹具可解析");
    config
        .resolve(provider, "mock-model")
        .expect("可解析出模型")
}

/// 起一次性 HTTP 服务，读取请求头后回 400，返回 `(base_url, headers_handle)`。
fn capture_request_headers() -> (String, thread::JoinHandle<BTreeMap<String, String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("可监听回环");
    let port = listener.local_addr().expect("有端口").port();
    let handle = thread::spawn(move || {
        let (mut socket, _) = listener.accept().expect("应收到请求");
        let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
        let mut data = Vec::new();
        let mut buf = [0u8; 4096];
        while !data.windows(4).any(|window| window == b"\r\n\r\n") {
            match socket.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => data.extend_from_slice(&buf[..n]),
            }
        }
        let text = String::from_utf8_lossy(&data);
        let mut headers = BTreeMap::new();
        for line in text.lines().skip(1) {
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
            }
        }
        let body = "{}";
        let response = format!(
            "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = socket.write_all(response.as_bytes());
        let _ = socket.flush();
        headers
    });
    (format!("http://127.0.0.1:{port}"), handle)
}

fn request(session_id: Option<&str>, cache_retention: CacheRetention) -> ProviderRequest {
    ProviderRequest {
        model: "mock-model".to_string(),
        context: pi_ai::Context::default(),
        max_completion_tokens: 16,
        tools: Vec::new(),
        thinking: None,
        headers: Vec::new(),
        session_id: session_id.map(str::to_string),
        cache_retention,
    }
}

#[test]
fn formats_match_upstream_sets_and_respect_cache_retention() {
    let openai: Vec<(String, String)> = session_affinity_headers(
        SessionAffinityFormat::OpenAi,
        Some("sess-1"),
        CacheRetention::Short,
        SessionAffinityApi::OpenAiCompletions,
    );
    assert_eq!(
        openai,
        vec![
            ("session_id".to_string(), "sess-1".to_string()),
            ("x-client-request-id".to_string(), "sess-1".to_string()),
            ("x-session-affinity".to_string(), "sess-1".to_string()),
        ]
    );
    let nosession = session_affinity_headers(
        SessionAffinityFormat::OpenAiNoSession,
        Some("sess-1"),
        CacheRetention::Short,
        SessionAffinityApi::OpenAiCompletions,
    );
    assert_eq!(
        nosession,
        vec![
            ("x-client-request-id".to_string(), "sess-1".to_string()),
            ("x-session-affinity".to_string(), "sess-1".to_string()),
        ]
    );
    let openrouter = session_affinity_headers(
        SessionAffinityFormat::OpenRouter,
        Some("sess-1"),
        CacheRetention::Short,
        SessionAffinityApi::OpenAiCompletions,
    );
    assert_eq!(
        openrouter,
        vec![("x-session-id".to_string(), "sess-1".to_string())]
    );
    let responses = session_affinity_headers(
        SessionAffinityFormat::OpenAi,
        Some("sess-1"),
        CacheRetention::Short,
        SessionAffinityApi::OpenAiResponses,
    );
    assert_eq!(
        responses,
        vec![
            ("session_id".to_string(), "sess-1".to_string()),
            ("x-client-request-id".to_string(), "sess-1".to_string()),
        ]
    );
    let anthropic = session_affinity_headers(
        SessionAffinityFormat::OpenAi,
        Some("sess-1"),
        CacheRetention::Short,
        SessionAffinityApi::AnthropicMessages,
    );
    assert_eq!(
        anthropic,
        vec![("x-session-affinity".to_string(), "sess-1".to_string())]
    );
    assert!(session_affinity_headers(
        SessionAffinityFormat::OpenAi,
        Some("sess-1"),
        CacheRetention::None,
        SessionAffinityApi::OpenAiCompletions,
    )
    .is_empty());
    assert!(session_affinity_headers(
        SessionAffinityFormat::OpenAi,
        None,
        CacheRetention::Short,
        SessionAffinityApi::OpenAiCompletions,
    )
    .is_empty());
}

#[test]
fn compat_overrides_parse_session_affinity_fields() {
    let mut compat = OpenAiCompat::default();
    compat.apply_overrides(&serde_json::json!({
        "sendSessionAffinityHeaders": true,
        "sessionAffinityFormat": "openai-nosession"
    }));
    assert!(compat.send_session_affinity_headers);
    assert_eq!(
        compat.session_affinity_format,
        SessionAffinityFormat::OpenAiNoSession
    );
    let mut anthropic = pi_ai::compat::AnthropicCompat::default();
    anthropic.apply_overrides(&serde_json::json!({
        "sendSessionAffinityHeaders": true,
        "sessionAffinityFormat": "openrouter"
    }));
    assert!(anthropic.send_session_affinity_headers);
    assert_eq!(
        anthropic.session_affinity_format,
        SessionAffinityFormat::OpenRouter
    );
}

#[tokio::test]
async fn openai_completions_sends_compat_session_affinity_headers() {
    let (base, handle) = capture_request_headers();
    let model = resolved(
        "command-code",
        "openai-completions",
        &base,
        Some(
            r#"{"sendSessionAffinityHeaders":true,"supportsDeveloperRole":false,"maxTokensField":"max_tokens"}"#,
        ),
    );
    let client = ChatCompletionsClient::from_resolved(&model);
    let _ = client
        .stream(request(Some("sess-abc"), CacheRetention::Short))
        .await;
    let headers = handle.join().expect("捕获线程");
    assert_eq!(
        headers.get("x-session-affinity").map(String::as_str),
        Some("sess-abc"),
        "应发送会话亲和头：{headers:?}"
    );
    assert_eq!(
        headers.get("session_id").map(String::as_str),
        Some("sess-abc"),
        "{headers:?}"
    );
    assert_eq!(
        headers.get("x-client-request-id").map(String::as_str),
        Some("sess-abc"),
        "{headers:?}"
    );
}

#[tokio::test]
async fn openai_completions_without_compat_or_with_cache_none_sends_no_affinity() {
    let (base, handle) = capture_request_headers();
    let model = resolved("command-code", "openai-completions", &base, None);
    let client = ChatCompletionsClient::from_resolved(&model);
    let _ = client
        .stream(request(Some("sess-abc"), CacheRetention::Short))
        .await;
    let headers = handle.join().expect("捕获线程");
    assert!(!headers.contains_key("x-session-affinity"), "{headers:?}");
    assert!(!headers.contains_key("session_id"), "{headers:?}");

    let (base, handle) = capture_request_headers();
    let model = resolved(
        "command-code",
        "openai-completions",
        &base,
        Some(r#"{"sendSessionAffinityHeaders":true}"#),
    );
    let client = ChatCompletionsClient::from_resolved(&model);
    let _ = client
        .stream(request(Some("sess-abc"), CacheRetention::None))
        .await;
    let headers = handle.join().expect("捕获线程");
    assert!(!headers.contains_key("x-session-affinity"), "{headers:?}");
}

#[tokio::test]
async fn responses_and_anthropic_send_session_affinity_headers() {
    let (base, handle) = capture_request_headers();
    let model = resolved("mock", "openai-responses", &base, None);
    let client = ResponsesClient::from_resolved(&model);
    let _ = client
        .stream(request(Some("sess-resp"), CacheRetention::Short))
        .await;
    let headers = handle.join().expect("捕获线程");
    assert_eq!(
        headers.get("session_id").map(String::as_str),
        Some("sess-resp"),
        "{headers:?}"
    );
    assert_eq!(
        headers.get("x-client-request-id").map(String::as_str),
        Some("sess-resp"),
        "{headers:?}"
    );

    let (base, handle) = capture_request_headers();
    let model = resolved(
        "mock",
        "anthropic-messages",
        &base,
        Some(r#"{"sendSessionAffinityHeaders":true}"#),
    );
    let client =
        AnthropicMessagesClient::from_resolved(&model, pi_ai::anthropic::AuthHeader::None, "");
    let _ = client
        .stream(request(Some("sess-ant"), CacheRetention::Short))
        .await;
    let headers = handle.join().expect("捕获线程");
    assert_eq!(
        headers.get("x-session-affinity").map(String::as_str),
        Some("sess-ant"),
        "{headers:?}"
    );
}

#[test]
fn provider_level_compat_merges_with_model_overrides() {
    let text = r#"{
        "providers": {
            "command-code": {
                "api": "openai-completions",
                "baseUrl": "http://127.0.0.1:9/v1",
                "compat": {
                    "sendSessionAffinityHeaders": true,
                    "sessionAffinityFormat": "openrouter"
                },
                "models": [{
                    "id": "m",
                    "compat": {"sessionAffinityFormat": "openai", "supportsDeveloperRole": false},
                    "cost": {"input": 1, "output": 2, "cacheRead": 0, "cacheWrite": 0}
                }]
            }
        }
    }"#;
    let config: ModelsConfig = serde_json::from_str(text).expect("夹具可解析");
    let model = config.resolve("command-code", "m").expect("可解析");
    let compat = model.openai_compat();
    assert!(
        compat.send_session_affinity_headers,
        "provider 级开关应保留"
    );
    assert_eq!(
        compat.session_affinity_format,
        SessionAffinityFormat::OpenAi,
        "模型级应覆盖 provider 级格式"
    );
    assert!(!compat.supports_developer_role);
}
