//! 流解码收尾与错误物化：
//! - 缺 `finish_reason` + `[DONE]`：默认 `supportsFinishReason=true` 必须报
//!   `Stream ended without finish_reason`；显式 false 时按内容推断 stop/toolUse 并补 `done`；
//! - 流内 JSON/传输错误时最终助手消息必须是 error（保留已收到的部分内容），不能停在 pending。
use pi_ai::compat::{CacheRetention, OpenAiCompat};
use pi_ai::decoder::{Rates, StreamDecoder, OPENAI_COMPLETIONS};
use pi_ai::{AssistantEvent, Provider, ProviderRequest, StopReason};

fn openai_decoder(supports_finish_reason: bool) -> StreamDecoder {
    StreamDecoder::new(OPENAI_COMPLETIONS, "mock", "mock-model", Rates::zero())
        .expect("api 名合法")
        .with_supports_finish_reason(supports_finish_reason)
}

#[test]
fn default_compat_rejects_done_without_finish_reason_as_error() {
    let mut decoder = openai_decoder(true);
    let sse = concat!(
        "data: {\"id\":\"r\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
        "data: [DONE]\n\n"
    );
    let error = decoder
        .push(sse.as_bytes())
        .expect_err("缺 finish_reason 应报错");
    assert_eq!(error.to_string(), "Stream ended without finish_reason");
    let message = decoder.final_message();
    assert_eq!(message.stop_reason, StopReason::Error);
    assert_eq!(
        message.error_message.as_deref(),
        Some("Stream ended without finish_reason")
    );
    assert!(
        message.content.iter().any(|block| matches!(
            block,
            pi_ai::Content::Text { text, .. } if text == "hi"
        )),
        "应保留已收到的文本：{:?}",
        message.content
    );
}

#[test]
fn no_finish_reason_compat_infers_stop_and_emits_done() {
    let mut decoder = openai_decoder(false);
    let sse = concat!(
        "data: {\"id\":\"r\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
        "data: [DONE]\n\n"
    );
    let events = decoder.push(sse.as_bytes()).expect("解码应成功");
    assert!(
        events.iter().any(
            |event| matches!(event, AssistantEvent::Done { reason } if *reason == StopReason::Stop)
        ),
        "应补 Done(stop) 事件：{events:?}"
    );
    let message = decoder.final_message();
    assert_eq!(message.stop_reason, StopReason::Stop);
    assert_eq!(message.error_message, None);
}

#[test]
fn no_finish_reason_compat_infers_tool_use_from_blocks() {
    let mut decoder = openai_decoder(false);
    let sse = concat!(
        "data: {\"id\":\"r\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"bash\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n\n",
        "data: [DONE]\n\n"
    );
    let events = decoder.push(sse.as_bytes()).expect("解码应成功");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, AssistantEvent::Done { reason } if *reason == StopReason::ToolUse)),
        "含工具调用应推断 ToolUse 并补 Done：{events:?}"
    );
    assert_eq!(decoder.final_message().stop_reason, StopReason::ToolUse);
}

#[test]
fn compat_override_parses_supports_finish_reason() {
    let mut compat = OpenAiCompat::default();
    assert!(compat.supports_finish_reason);
    compat.apply_overrides(&serde_json::json!({"supportsFinishReason": false}));
    assert!(!compat.supports_finish_reason);
}

/// 流内出现非法 JSON：最终消息必须落成 error（保留之前已解析的内容）。
#[tokio::test]
async fn malformed_openai_chunk_sets_final_message_error() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    let listener = TcpListener::bind("127.0.0.1:0").expect("监听");
    let port = listener.local_addr().expect("端口").port();
    let handle = thread::spawn(move || {
        let Ok((mut socket, _)) = listener.accept() else {
            return;
        };
        let mut buf = [0u8; 2048];
        let _ = socket.read(&mut buf);
        let body = concat!(
            "data: {\"id\":\"r\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
            "data: {not-json\n\n"
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = socket.write_all(response.as_bytes());
        let _ = socket.flush();
    });
    let client = pi_ai::openai::ChatCompletionsClient::new(
        format!("http://127.0.0.1:{port}"),
        Rates::zero(),
    );
    let mut stream = client
        .stream(ProviderRequest {
            model: "mock-model".to_string(),
            context: pi_ai::Context::default(),
            max_completion_tokens: 16,
            tools: Vec::new(),
            thinking: None,
            headers: Vec::new(),
            session_id: None,
            cache_retention: CacheRetention::default(),
        })
        .await
        .expect("HTTP 200 应得到流");
    let mut events = Vec::new();
    while let Some(event) = futures::StreamExt::next(&mut stream).await {
        events.push(event);
    }
    handle.join().expect("服务线程");
    let message = stream
        .final_message()
        .expect("槽位未中毒")
        .expect("应写入最终消息");
    assert_eq!(message.stop_reason, StopReason::Error, "事件：{events:?}");
    assert!(
        message
            .error_message
            .as_deref()
            .is_some_and(|text| text.contains("JSON")),
        "应带 JSON 解析错误：{:?}",
        message.error_message
    );
    assert!(
        message.content.iter().any(|block| matches!(
            block,
            pi_ai::Content::Text { text, .. } if text == "hi"
        )),
        "应保留错误前的部分内容：{:?}",
        message.content
    );
}
