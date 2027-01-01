//! F500：Anthropic 流终止态对齐 ref `packages/ai/src/api/anthropic-messages.ts`。
//!
//! ref 生效路径（`iterateAnthropicEvents` :470-509 + 流主循环 :752-826 + `mapStopReason` :1495-1520）：
//! - `event: error` SSE → 抛 `Error(sse.data)`（`errorMessage` 为原始 `data` 字符串）；
//! - 见过 `message_start` 但未见 `message_stop` 就到 EOF → `Anthropic stream ended before message_stop`；
//! - 无 stop reason（含只有 `message_start` + `message_stop`、或空流 EOF）→ `Anthropic stream ended without a stop reason`；
//! - 所有协议/解析终态错误最终发 `type: "error"`（`stopReason: "error"`），不是带 error reason 的 `done`；
//! - `pause_turn` → `stop`；`refusal` 的 `errorMessage` 取 `stop_details.explanation`，空/缺省用
//!   `The model refused to complete the request`；未知 stop_reason → `Unhandled stop reason: <reason>`。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use pi_ai::anthropic::AnthropicMessagesClient;
use pi_ai::decoder::{Rates, ANTHROPIC_MESSAGES};
use pi_ai::message::{Message, UserContent};
use pi_ai::{AssistantEvent, Provider, ProviderRequest, StopReason};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::time::Duration;

fn serve_once(sse_body: String) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定端口");
    let addr = listener.local_addr().expect("端口");
    let handle = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("超时");
        let mut reader = BufReader::new(stream.try_clone().expect("克隆流"));
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let t = line.trim_end_matches(['\r', '\n']);
            if t.is_empty() {
                break;
            }
            if let Some(v) = t.to_ascii_lowercase().strip_prefix("content-length:") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
        let mut body = vec![0_u8; content_length];
        if content_length > 0 {
            reader.read_exact(&mut body).expect("读请求体");
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse_body}",
            sse_body.len()
        );
        stream.write_all(response.as_bytes()).expect("写 SSE");
        let _ = stream.flush();
    });
    (format!("http://{addr}"), handle)
}

async fn run_anthropic_sse(body: &str) -> (Vec<AssistantEvent>, pi_ai::AssistantMessage) {
    let (base_url, server) = serve_once(body.to_string());
    let client = AnthropicMessagesClient::new(base_url, Rates::zero());
    let context = pi_ai::context::Context {
        messages: vec![Message::User {
            content: UserContent::Text("hi".to_string()),
            timestamp: 1,
            extra: serde_json::Map::new(),
        }],
        ..Default::default()
    };
    let request = ProviderRequest {
        model: "m".to_string(),
        context,
        max_completion_tokens: 8192,
        ..Default::default()
    };
    let mut stream = client.stream(request).await.expect("HTTP 200 应返回事件流");
    let mut events = Vec::new();
    while let Some(event) = tokio::time::timeout(Duration::from_secs(5), stream.next_event())
        .await
        .expect("事件不应超时")
    {
        events.push(event);
    }
    server.join().expect("服务端线程结束");
    let final_message = stream
        .final_message()
        .expect("final_message 槽正常")
        .expect("流结束应有最终消息");
    assert_eq!(final_message.api, ANTHROPIC_MESSAGES);
    (events, final_message)
}

fn block_event(kind: &str, index: usize) -> String {
    format!("event: {kind}\ndata: {{\"type\":\"{kind}\",\"index\":{index}}}\n\n")
}

fn block_stop(index: usize) -> String {
    block_event("content_block_stop", index)
}

fn msg_delta(reason: &str, extra: &str) -> String {
    format!(
        "event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"{reason}\"{extra}}},\"usage\":{{\"output_tokens\":1}}}}\n\n"
    )
}

const A_START: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"m\",\"content\":[],\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}\n\n";

fn assert_error_terminal(
    events: &[AssistantEvent],
    message: &pi_ai::AssistantMessage,
    expected: &str,
) {
    assert_eq!(
        message.stop_reason,
        StopReason::Error,
        "message={message:?}"
    );
    assert_eq!(
        message.error_message.as_deref(),
        Some(expected),
        "message={message:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AssistantEvent::Done { .. })),
        "错误终态不应发 Done，events={events:?}"
    );
    assert!(
        matches!(events.last(), Some(AssistantEvent::Error { message: m, reason: StopReason::Error }) if m == expected),
        "最后应是相同文案的 Error 事件，events={events:?}"
    );
}

#[tokio::test]
async fn truncated_after_message_delta_tool_use_is_error_not_tool_use() {
    let body = format!(
        "{A_START}event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"read\",\"input\":{{}}}}}}\n\nevent: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":\"{{\\\"path\\\":\"}}}}\n\n{}{}",
        block_stop(0),
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":10}}\n\n"
    );
    let (events, message) = run_anthropic_sse(&body).await;
    assert_error_terminal(
        &events,
        &message,
        "Anthropic stream ended before message_stop",
    );
}

#[tokio::test]
async fn message_start_then_message_stop_without_stop_reason_is_error() {
    let body = format!("{A_START}event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n");
    let (events, message) = run_anthropic_sse(&body).await;
    assert_error_terminal(
        &events,
        &message,
        "Anthropic stream ended without a stop reason",
    );
}

#[tokio::test]
async fn empty_eof_is_error_without_stop_reason() {
    let (events, message) = run_anthropic_sse("").await;
    assert_error_terminal(
        &events,
        &message,
        "Anthropic stream ended without a stop reason",
    );
}

#[tokio::test]
async fn refusal_uses_stop_details_explanation_or_default() {
    let detailed = format!(
        "{A_START}{}{}",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"refusal\",\"stop_details\":{\"explanation\":\"policy refusal\"}},\"usage\":{\"output_tokens\":1}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );
    let (events, message) = run_anthropic_sse(&detailed).await;
    assert_error_terminal(&events, &message, "policy refusal");

    let default_body = format!(
        "{A_START}{}{}",
        msg_delta("refusal", ""),
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );
    let (events2, message2) = run_anthropic_sse(&default_body).await;
    assert_error_terminal(
        &events2,
        &message2,
        "The model refused to complete the request",
    );
}

#[tokio::test]
async fn pause_turn_maps_to_stop_done() {
    let body = format!(
        "{A_START}{}{}",
        msg_delta("pause_turn", ""),
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );
    let (events, message) = run_anthropic_sse(&body).await;
    assert_eq!(message.stop_reason, StopReason::Stop, "message={message:?}");
    assert_eq!(message.error_message, None);
    assert!(
        matches!(
            events.last(),
            Some(AssistantEvent::Done {
                reason: StopReason::Stop
            })
        ),
        "pause 应正常 Done(Stop)，events={events:?}"
    );
}

#[tokio::test]
async fn unknown_stop_reason_becomes_unhandled_error_event() {
    let body = format!(
        "{A_START}{}{}",
        msg_delta("mystery_reason", ""),
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );
    let (events, message) = run_anthropic_sse(&body).await;
    assert_error_terminal(&events, &message, "Unhandled stop reason: mystery_reason");
}

#[tokio::test]
async fn sse_error_event_uses_raw_sse_data_as_error_message() {
    let raw_json =
        "{\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}";
    let body = format!("{A_START}event: error\ndata: {raw_json}\n\n");
    let (events, message) = run_anthropic_sse(&body).await;
    assert_error_terminal(&events, &message, raw_json);
}
