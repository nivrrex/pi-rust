//! `openai-responses` api（ref `packages/ai/src/api/openai-responses.ts` +
//! `openai-responses-shared.ts`）。
//!
//! 与 `openai-completions` 的差别：
//! - 端点 `POST {baseUrl}/responses`（`:160` 由 SDK 拼）；
//! - 请求体用 `input` 条目数组（`role:system|user|assistant` + `function_call` /
//!   `function_call_output`），系统提示**写成字符串**；`store:false`、`stream:true`、
//!   `max_output_tokens`、`tools:[{type:"function",name,description,parameters}]`；
//! - 流是**语义化事件**（`response.output_text.delta` 等），不是 delta chunks。

use futures::{stream::BoxStream, StreamExt};
use serde_json::{json, Map, Value};
use std::collections::VecDeque;

use crate::openai::{user_agent, AuthHeader, CONNECT_TIMEOUT, RESPONSE_HEADER_TIMEOUT};
use crate::provider::{Provider, ProviderError, ProviderRequest, Stream};
use crate::types::Cost;
use crate::types::{AssistantEvent, AssistantMessage, Content, StopReason, Usage};

/// 端点路径（ref 由 OpenAI SDK 的 `responses.create` 拼出 `/responses`）。
fn endpoint(base_url: &str) -> String {
    format!("{}/responses", base_url.trim_end_matches('/'))
}

/// 把上下文消息转成 responses 的 `input` 条目（ref `openai-responses-shared.ts:240-420`）。
#[must_use]
pub fn build_input(context: &crate::context::Context) -> Vec<Value> {
    build_input_with_target(context, None)
}

fn build_input_with_target(
    context: &crate::context::Context,
    target: Option<(&str, &str, &str)>,
) -> Vec<Value> {
    let transformed;
    let messages: &[crate::message::Message] = match target {
        Some((provider, api, model)) => {
            transformed = crate::message::transform_messages_for_model(
                &context.messages,
                provider,
                api,
                model,
            );
            &transformed
        }
        None => &context.messages,
    };
    let mut items: Vec<Value> = Vec::new();
    if let Some(system) = context.system.as_deref().filter(|text| !text.is_empty()) {
        // ref：系统提示写成**字符串** content（不是 input_text 数组）。
        // 角色按 `instruction_role`（推理模型 + compat 支持时是 `developer`，`:1225`）。
        let role = context
            .instruction_role
            .as_deref()
            .filter(|role| !role.is_empty())
            .unwrap_or("system");
        items.push(json!({"role": role, "content": system}));
    }
    for (msg_index, message) in messages.iter().enumerate() {
        match message {
            crate::message::Message::User { content, .. } => {
                // ref `openai-responses-shared.ts:226-253`：文本块 → `input_text`，
                // 图片块 → `input_image`（`detail:"auto"` + data URL）。
                let blocks: Vec<Value> = match content {
                    crate::UserContent::Text(text) => {
                        vec![json!({"type": "input_text", "text": text})]
                    }
                    crate::UserContent::Blocks(blocks) => blocks
                        .iter()
                        .filter_map(|block| match block {
                            Content::Text { text, .. } => {
                                Some(json!({"type": "input_text", "text": text}))
                            }
                            Content::Image {
                                data, mime_type, ..
                            } if context.supports_images => Some(json!({
                                "type": "input_image",
                                "detail": "auto",
                                "image_url": format!("data:{mime_type};base64,{data}"),
                            })),
                            Content::Image { .. } => Some(json!({
                                "type": "input_text",
                                "text": "(image omitted: model does not support images)",
                            })),
                            Content::Thinking { .. } | Content::ToolCall { .. } => None,
                        })
                        .collect(),
                };
                if !blocks.is_empty() {
                    items.push(json!({"role": "user", "content": blocks}));
                }
            }
            crate::message::Message::Assistant(assistant) => {
                let is_same_model = target.is_some_and(|(provider, api, model)| {
                    assistant.provider == provider
                        && assistant.api == api
                        && assistant.model == model
                });
                let is_different_model = target.is_some_and(|(provider, api, model)| {
                    assistant.provider == provider
                        && assistant.api == api
                        && assistant.model != model
                });
                let mut text_block_index = 0usize;
                let mut output: Vec<Value> = Vec::new();
                for block in &assistant.content {
                    match block {
                        Content::Thinking {
                            thinking_signature: Some(signature),
                            ..
                        } if is_same_model => {
                            if let Ok(item) = serde_json::from_str::<Value>(signature) {
                                output.push(item);
                            }
                        }
                        Content::Text {
                            text,
                            text_signature,
                        } => {
                            let parsed = parse_text_signature(text_signature.as_deref());
                            let fallback_id = if text_block_index == 0 {
                                format!("msg_pi_{msg_index}")
                            } else {
                                format!("msg_pi_{msg_index}_{text_block_index}")
                            };
                            text_block_index += 1;
                            let mut msg_id = parsed
                                .as_ref()
                                .map(|(id, _phase)| id.clone())
                                .unwrap_or(fallback_id);
                            if msg_id.len() > 64 {
                                msg_id = msg_id.chars().take(64).collect();
                            }
                            let mut item = serde_json::Map::new();
                            item.insert("type".to_string(), json!("message"));
                            item.insert("role".to_string(), json!("assistant"));
                            item.insert(
                                "content".to_string(),
                                json!([{
                                    "type": "output_text",
                                    "text": text,
                                    "annotations": [],
                                }]),
                            );
                            item.insert("status".to_string(), json!("completed"));
                            item.insert("id".to_string(), json!(msg_id));
                            if let Some((_id, Some(phase))) = parsed {
                                item.insert("phase".to_string(), json!(phase));
                            }
                            output.push(Value::Object(item));
                        }
                        Content::ToolCall {
                            id,
                            name,
                            arguments,
                            ..
                        } => {
                            let mut parts = id.splitn(2, '|');
                            let call_id = parts.next().unwrap_or(id.as_str());
                            let mut item_id = parts.next();
                            if is_different_model
                                && item_id.is_some_and(|value| value.starts_with("fc_"))
                            {
                                item_id = None;
                            }
                            if item_id.is_some_and(|value| !value.starts_with("fc_")) {
                                item_id = None;
                            }
                            let mut item = serde_json::Map::new();
                            item.insert("type".to_string(), json!("function_call"));
                            if let Some(item_id) = item_id {
                                item.insert("id".to_string(), json!(item_id));
                            }
                            item.insert("call_id".to_string(), json!(call_id));
                            item.insert("name".to_string(), json!(name));
                            item.insert(
                                "arguments".to_string(),
                                json!(Value::Object(arguments.clone()).to_string()),
                            );
                            output.push(Value::Object(item));
                        }
                        _other => {}
                    }
                }
                if !output.is_empty() {
                    items.extend(output);
                }
            }
            crate::message::Message::ToolResult {
                tool_call_id,
                content,
                ..
            } => {
                // ref `openai-responses-shared.ts:82-107`：有文本就给文本；图片在模型支持时
                // 作为 `input_image` 数组下发，否则退化成一句说明（不静默丢）。
                let text: String = content
                    .iter()
                    .filter_map(|block| match block {
                        crate::message::ToolResultContent::Text { text, .. } => Some(text.as_str()),
                        crate::message::ToolResultContent::Image { .. } => None,
                    })
                    .collect::<Vec<_>>()
                    .join("");
                let images: Vec<&crate::message::ToolResultContent> = content
                    .iter()
                    .filter(|block| {
                        matches!(block, crate::message::ToolResultContent::Image { .. })
                    })
                    .collect();
                let output: Value = if images.is_empty() || !context.supports_images {
                    let fallback = if !text.is_empty() {
                        text
                    } else if images.is_empty() {
                        "(no tool output)".to_string()
                    } else {
                        "(see attached image)".to_string()
                    };
                    json!(fallback)
                } else {
                    let mut parts: Vec<Value> = Vec::new();
                    if !text.is_empty() {
                        parts.push(json!({"type": "input_text", "text": text}));
                    }
                    for block in images {
                        if let crate::message::ToolResultContent::Image {
                            data, mime_type, ..
                        } = block
                        {
                            parts.push(json!({
                                "type": "input_image",
                                "detail": "auto",
                                "image_url": format!("data:{mime_type};base64,{data}"),
                            }));
                        }
                    }
                    json!(parts)
                };
                let call_id = tool_call_id
                    .split_once('|')
                    .map(|(call_id, _item_id)| call_id)
                    .unwrap_or(tool_call_id.as_str());
                items.push(json!({
                    "type": "function_call_output",
                    "call_id": call_id,
                    "output": output,
                }));
            }
            _other => {}
        }
    }
    items
}

fn parse_text_signature(signature: Option<&str>) -> Option<(String, Option<String>)> {
    let signature = signature?;
    if let Some(rest) = signature.strip_prefix('{') {
        let candidate = format!("{{{rest}");
        if let Ok(value) = serde_json::from_str::<Value>(&candidate) {
            if value.get("v").and_then(Value::as_u64) == Some(1) {
                if let Some(id) = value.get("id").and_then(Value::as_str) {
                    let phase = value
                        .get("phase")
                        .and_then(Value::as_str)
                        .filter(|phase| *phase == "commentary" || *phase == "final_answer")
                        .map(str::to_string);
                    return Some((id.to_string(), phase));
                }
            }
        }
    }
    Some((signature.to_string(), None))
}

/// 构造 `POST /responses` 的请求体（字段集合取自 TS 实测：
/// `model/input/stream/store/max_output_tokens/tools/prompt_cache_key`）。
#[must_use]
pub fn build_responses_request(request: &ProviderRequest, provider: &str) -> Value {
    let compat = crate::compat::ResponsesCompat::detect(provider, "");
    build_responses_request_with_compat(request, provider, &compat)
}

/// 完整形态（ref `openai-responses.ts:300-365`）。
#[must_use]
pub fn build_responses_request_with_compat(
    request: &ProviderRequest,
    provider: &str,
    compat: &crate::compat::ResponsesCompat,
) -> Value {
    let mut body = Map::new();
    body.insert("model".to_string(), json!(request.model));
    body.insert(
        "input".to_string(),
        Value::Array(build_input_with_target(
            &request.context,
            Some((provider, "openai-responses", &request.model)),
        )),
    );
    body.insert("stream".to_string(), json!(true));
    body.insert("store".to_string(), json!(false));
    body.insert(
        "max_output_tokens".to_string(),
        json!(request.max_completion_tokens),
    );
    if !request.tools.is_empty() {
        body.insert(
            "tools".to_string(),
            Value::Array(
                request
                    .tools
                    .iter()
                    .map(|tool| {
                        json!({
                            "type": "function",
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": tool.parameters,
                        })
                    })
                    .collect(),
            ),
        );
    }
    // 提示缓存：`prompt_cache_key` 除 `cacheRetention=none` 外恒发（ref `:315-317`）。
    let retention = request.cache_retention;
    if !retention.is_none() {
        if let Some(key) = request.session_id.as_deref() {
            body.insert(
                "prompt_cache_key".to_string(),
                json!(crate::openai::clamp_prompt_cache_key(key)),
            );
        }
    }
    if retention.is_long() && compat.supports_long_cache_retention {
        body.insert("prompt_cache_retention".to_string(), json!("24h"));
    }
    // 思考等级：ref `openai-responses.ts:346-360`。
    if request.context.reasoning_model {
        let effort = request
            .context
            .reasoning_effort
            .as_deref()
            .filter(|level| *level != "off");
        if let Some(level) = effort {
            let mapped = compat
                .thinking_level_map
                .get(level)
                .and_then(|value| value.as_deref())
                .unwrap_or(level);
            body.insert(
                "reasoning".to_string(),
                json!({"effort": mapped, "summary": "auto"}),
            );
            body.insert(
                "include".to_string(),
                json!(["reasoning.encrypted_content"]),
            );
        } else if provider != "github-copilot"
            && !matches!(compat.thinking_level_map.get("off"), Some(None))
        {
            let off = compat
                .thinking_level_map
                .get("off")
                .and_then(|value| value.as_deref())
                .unwrap_or("none");
            body.insert("reasoning".to_string(), json!({"effort": off}));
        }
        if provider == "xai" {
            body.insert(
                "include".to_string(),
                json!(["reasoning.encrypted_content"]),
            );
        }
    }
    Value::Object(body)
}

/// `openai-responses` 客户端。
pub struct ResponsesClient {
    base_url: String,
    rates: crate::decoder::Rates,
    provider: String,
    auth: AuthHeader,
    api_key: String,
    headers: Vec<(String, String)>,
    cancel: tokio_util::sync::CancellationToken,
    compat: crate::compat::ResponsesCompat,
}

impl ResponsesClient {
    /// 以 `base_url` 与费率构造。
    #[must_use]
    pub fn new(base_url: impl Into<String>, rates: crate::decoder::Rates) -> Self {
        Self {
            base_url: base_url.into(),
            rates,
            provider: "mock".to_string(),
            auth: AuthHeader::default(),
            api_key: String::new(),
            headers: Vec::new(),
            cancel: tokio_util::sync::CancellationToken::new(),
            compat: crate::compat::ResponsesCompat::default(),
        }
    }

    /// 从解析出的模型构造。
    #[must_use]
    pub fn from_resolved(resolved: &crate::config::ResolvedModel) -> Self {
        Self {
            base_url: resolved.base_url.clone(),
            rates: resolved.rates,
            provider: resolved.provider_name.clone(),
            auth: AuthHeader::default(),
            api_key: String::new(),
            headers: Vec::new(),
            cancel: tokio_util::sync::CancellationToken::new(),
            compat: resolved.responses_compat(),
        }
    }

    /// 指定认证头形态与 key。
    #[must_use]
    pub fn with_auth(mut self, auth: AuthHeader, api_key: &str) -> Self {
        self.auth = auth;
        self.api_key = api_key.to_string();
        self
    }

    /// 追加模型自带头。
    #[must_use]
    pub fn with_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.headers = headers;
        self
    }

    /// 绑定取消令牌。
    #[must_use]
    pub fn with_cancel(mut self, token: tokio_util::sync::CancellationToken) -> Self {
        self.cancel = token;
        self
    }
}

impl Provider for ResponsesClient {
    fn stream<'a>(
        &'a self,
        request: ProviderRequest,
    ) -> futures::future::BoxFuture<'a, Result<Stream, ProviderError>> {
        self.stream_with_payload(request, None)
    }

    fn stream_with_payload<'a>(
        &'a self,
        request: ProviderRequest,
        payload: Option<Value>,
    ) -> futures::future::BoxFuture<'a, Result<Stream, ProviderError>> {
        Box::pin(async move {
            let body = payload.unwrap_or_else(|| {
                build_responses_request_with_compat(&request, &self.provider, &self.compat)
            });
            let http = reqwest::Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .build()
                .map_err(|error| {
                    ProviderError::transport(ProviderError::describe_transport_error(&error))
                })?;
            let mut builder = http.post(endpoint(&self.base_url));
            if let Some((name, value)) = self.auth.header_value(&self.api_key) {
                builder = builder.header(name, value);
            }
            let mut headers: Vec<(String, String)> = vec![("user-agent".to_string(), user_agent())];
            let mut merge = |name: &str, value: &str| {
                headers.retain(|(existing, _not_value)| !existing.eq_ignore_ascii_case(name));
                headers.push((name.to_string(), value.to_string()));
            };
            for (name, value) in &self.headers {
                merge(name, value);
            }
            // 会话亲和头：responses 侧只要 sessionId 且未关缓存就按格式发送
            //（ref `openai-responses.ts:258-266`）。
            for (name, value) in crate::compat::session_affinity_headers(
                self.compat.session_affinity_format,
                request.session_id.as_deref(),
                request.cache_retention,
                crate::compat::SessionAffinityApi::OpenAiResponses,
            ) {
                merge(&name, &value);
            }
            for (name, value) in &request.headers {
                merge(name, value);
            }
            for (name, value) in &headers {
                builder = builder.header(name, value);
            }
            let response =
                tokio::time::timeout(RESPONSE_HEADER_TIMEOUT, builder.json(&body).send())
                    .await
                    .map_err(|_| {
                        ProviderError::transport(format!(
                            "等待响应头超时（{}s）",
                            RESPONSE_HEADER_TIMEOUT.as_secs()
                        ))
                    })?
                    .map_err(|error| {
                        ProviderError::transport(ProviderError::describe_transport_error(&error))
                    })?;
            let status = response.status();
            if !status.is_success() {
                let retry_after_header = response
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(crate::provider::RetryAfter::parse);
                let text = response
                    .text()
                    .await
                    .unwrap_or_else(|_| String::from("<读取错误响应失败>"));
                let reason = status.canonical_reason().unwrap_or("Error").to_string();
                return Err(ProviderError::http(
                    status.as_u16(),
                    reason,
                    text,
                    retry_after_header,
                ));
            }

            // 第二个参数是 **API 类型**（`AssistantMessage.api`），不是 provider 名。
            // ref 的 assistant 消息里 `api: "openai-responses"`；曾经这里传了 provider 名，
            // 打印/事件里就变成 `api: "mock"`（X3 对拍抓到的差异）。
            let mut decoder = ResponsesDecoder::new(
                self.provider.clone(),
                "openai-responses".to_string(),
                request.model.clone(),
                self.rates,
            )
            .with_cancel(self.cancel.clone());
            let response_meta = std::sync::Arc::new(crate::provider::ResponseMeta {
                status: status.as_u16(),
                headers: response
                    .headers()
                    .iter()
                    .filter_map(|(name, value)| {
                        value
                            .to_str()
                            .ok()
                            .map(|value| (name.as_str().to_string(), value.to_string()))
                    })
                    .collect(),
            });
            let bytes = response.bytes_stream();
            let final_slot: std::sync::Arc<std::sync::Mutex<Option<AssistantMessage>>> =
                std::sync::Arc::new(std::sync::Mutex::new(None));
            let slot_in = final_slot.clone();
            let stream = futures::stream::unfold(
                (decoder_take(&mut decoder), bytes, false, VecDeque::new()),
                move |(mut decoder, mut bytes, done, mut pending): (
                    ResponsesDecoder,
                    _,
                    bool,
                    VecDeque<AssistantEvent>,
                )| {
                    let slot = slot_in.clone();
                    async move {
                        if done {
                            return None;
                        }
                        loop {
                            if let Some(event) = pending.pop_front() {
                                return Some((event, (decoder, bytes, false, pending)));
                            }
                            match bytes.next().await {
                                Some(Ok(chunk)) => match decoder.push(&chunk) {
                                    Ok(events) => {
                                        store(&slot, &decoder);
                                        pending.extend(events);
                                    }
                                    Err(error) => {
                                        if decoder.is_cancelled() {
                                            decoder.mark_stream_error(error);
                                            store(&slot, &decoder);
                                            return None;
                                        }
                                        decoder.mark_stream_error(error.clone());
                                        pending.push_back(AssistantEvent::Error {
                                            reason: StopReason::Error,
                                            message: error,
                                        });
                                        store(&slot, &decoder);
                                        let first =
                                            pending.pop_front().unwrap_or(AssistantEvent::Error {
                                                reason: StopReason::Error,
                                                message: String::from("内部错误"),
                                            });
                                        return Some((first, (decoder, bytes, true, pending)));
                                    }
                                },
                                Some(Err(error)) => {
                                    let message = error.to_string();
                                    decoder.mark_stream_error(message.clone());
                                    store(&slot, &decoder);
                                    if decoder.is_cancelled() {
                                        return None;
                                    }
                                    pending.push_back(AssistantEvent::Error {
                                        reason: StopReason::Error,
                                        message,
                                    });
                                    let first =
                                        pending.pop_front().unwrap_or(AssistantEvent::Error {
                                            reason: StopReason::Error,
                                            message: String::from("内部错误"),
                                        });
                                    return Some((first, (decoder, bytes, true, pending)));
                                }
                                None => {
                                    let events = decoder.finish();
                                    store(&slot, &decoder);
                                    if events.is_empty() {
                                        return None;
                                    }
                                    let mut events = events;
                                    let first = events.remove(0);
                                    pending.extend(events);
                                    return Some((first, (decoder, bytes, false, pending)));
                                }
                            }
                        }
                    }
                },
            );
            let stream: BoxStream<'static, AssistantEvent> = Box::pin(stream);
            Ok(Stream::with_final_message(stream, final_slot).with_response_meta(response_meta))
        })
    }
}

fn decoder_take(decoder: &mut ResponsesDecoder) -> ResponsesDecoder {
    std::mem::replace(decoder, ResponsesDecoder::placeholder())
}

fn store(
    slot: &std::sync::Arc<std::sync::Mutex<Option<AssistantMessage>>>,
    decoder: &ResponsesDecoder,
) {
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(decoder.message());
    }
}

/// `openai-responses` 的流式解码器（语义事件 → [`AssistantEvent`]）。
pub struct ResponsesDecoder {
    provider: String,
    api: String,
    model: String,
    rates: crate::decoder::Rates,
    buffer: Vec<u8>,
    message: AssistantMessage,
    /// 每个 `output_index` 对应的内容块下标与类型。
    slots: Vec<Option<(usize, &'static str)>>,
    /// 工具调用的 partial JSON 累积。
    tool_partial: Vec<String>,
    started: bool,
    saw_terminal: bool,
    finished: bool,
    cancel: Option<tokio_util::sync::CancellationToken>,
}

impl ResponsesDecoder {
    /// 构造。
    #[must_use]
    pub fn new(provider: String, api: String, model: String, rates: crate::decoder::Rates) -> Self {
        Self {
            provider,
            api,
            model,
            rates,
            buffer: Vec::new(),
            message: AssistantMessage {
                role: "assistant".to_string(),
                content: Vec::new(),
                api: String::new(),
                provider: String::new(),
                model: String::new(),
                response_model: None,
                usage: Usage::default(),
                stop_reason: StopReason::Pending,
                error_message: None,
                raw_stop_reason: None,
                end_turn: None,
                response_id: None,
                timestamp: 0,
            },
            slots: Vec::new(),
            tool_partial: Vec::new(),
            started: false,
            saw_terminal: false,
            finished: false,
            cancel: None,
        }
    }

    /// 绑定取消令牌。
    pub fn with_cancel(mut self, token: tokio_util::sync::CancellationToken) -> Self {
        self.cancel = Some(token);
        self
    }

    /// 当前是否已被取消。
    pub fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(tokio_util::sync::CancellationToken::is_cancelled)
    }

    /// 只改状态：取消时保持 aborted。
    fn mark_aborted(&mut self) {
        self.finished = true;
        if self.message.stop_reason == StopReason::Pending {
            self.message.stop_reason = StopReason::Aborted;
            if self.message.error_message.is_none() {
                self.message.error_message = Some(String::from("Request was aborted"));
            }
        }
    }

    /// 传输/解码错误收尾；取消时保持 aborted。
    pub fn mark_stream_error(&mut self, message: impl Into<String>) {
        self.finished = true;
        if self.is_cancelled() {
            self.mark_aborted();
            if self.message.error_message.is_none() {
                self.message.error_message = Some(String::from("Request was aborted"));
            }
        } else if self.message.stop_reason != StopReason::Aborted {
            self.message.stop_reason = StopReason::Error;
            self.message.error_message = Some(message.into());
        }
    }

    fn placeholder() -> Self {
        Self::new(
            String::new(),
            String::new(),
            String::new(),
            crate::decoder::Rates::zero(),
        )
    }

    /// 当前累积的助手消息（流式期间可反复取）。
    #[must_use]
    pub fn message(&self) -> AssistantMessage {
        self.message.clone()
    }

    fn slot(&mut self, index: usize, kind: &'static str) -> Option<usize> {
        while self.slots.len() <= index {
            self.slots.push(None);
        }
        match self.slots[index] {
            Some((content_index, existing)) if existing == kind => Some(content_index),
            _other => None,
        }
    }

    fn create_slot(&mut self, index: usize, kind: &'static str) -> usize {
        while self.slots.len() <= index {
            self.slots.push(None);
        }
        if let Some((content_index, _old)) = self.slots[index] {
            return content_index;
        }
        let content_index = self.message.content.len();
        self.message.content.push(match kind {
            "thinking" => Content::Thinking {
                thinking: String::new(),
                thinking_signature: None,
                redacted: None,
            },
            "toolCall" => Content::ToolCall {
                id: String::new(),
                name: String::new(),
                arguments: Map::new(),
                thought_signature: None,
            },
            _other => Content::Text {
                text: String::new(),
                text_signature: None,
            },
        });
        self.slots[index] = Some((content_index, kind));
        content_index
    }

    fn push_event(&mut self, value: &Value, out: &mut Vec<AssistantEvent>) {
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match kind {
            "response.created" => {
                if let Some(id) = value
                    .get("response")
                    .and_then(|response| response.get("id"))
                    .and_then(Value::as_str)
                {
                    self.message.response_id = Some(id.to_string());
                }
            }
            "response.output_item.added" => {
                let index = value
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                let item = value.get("item").cloned().unwrap_or(Value::Null);
                let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
                match item_type {
                    "reasoning" => {
                        let content_index = self.create_slot(index, "thinking");
                        out.push(AssistantEvent::ThinkingStart { content_index });
                    }
                    "function_call" | "custom_tool_call" => {
                        let content_index = self.create_slot(index, "toolCall");
                        if let Some(Content::ToolCall { id, name, .. }) =
                            self.message.content.get_mut(content_index)
                        {
                            *id = item
                                .get("call_id")
                                .or_else(|| item.get("id"))
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                            *name = item
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                        }
                        while self.tool_partial.len() <= content_index {
                            self.tool_partial.push(String::new());
                        }
                        out.push(AssistantEvent::ToolCallStart { content_index });
                    }
                    _other => {
                        let content_index = self.create_slot(index, "text");
                        out.push(AssistantEvent::TextStart { content_index });
                    }
                }
            }
            "response.output_text.delta" | "response.refusal.delta" => {
                let index = value
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                let delta = value
                    .get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if let Some(content_index) = self.slot(index, "text") {
                    if let Some(Content::Text { text, .. }) =
                        self.message.content.get_mut(content_index)
                    {
                        text.push_str(&delta);
                    }
                    out.push(AssistantEvent::TextDelta {
                        content_index,
                        delta,
                    });
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                let index = value
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                let delta = value
                    .get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if let Some(content_index) = self.slot(index, "thinking") {
                    if let Some(Content::Thinking { thinking, .. }) =
                        self.message.content.get_mut(content_index)
                    {
                        thinking.push_str(&delta);
                    }
                    out.push(AssistantEvent::ThinkingDelta {
                        content_index,
                        delta,
                    });
                }
            }
            "response.reasoning_summary_part.done" => {
                let index = value
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                if let Some(content_index) = self.slot(index, "thinking") {
                    if let Some(Content::Thinking { thinking, .. }) =
                        self.message.content.get_mut(content_index)
                    {
                        thinking.push_str("\n\n");
                    }
                    out.push(AssistantEvent::ThinkingDelta {
                        content_index,
                        delta: String::from("\n\n"),
                    });
                }
            }
            "response.function_call_arguments.delta" => {
                let index = value
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                let delta = value
                    .get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if let Some(content_index) = self.slot(index, "toolCall") {
                    while self.tool_partial.len() <= content_index {
                        self.tool_partial.push(String::new());
                    }
                    self.tool_partial[content_index].push_str(&delta);
                    if let Some(Content::ToolCall { arguments, .. }) =
                        self.message.content.get_mut(content_index)
                    {
                        if let Value::Object(map) =
                            parse_streaming_json(&self.tool_partial[content_index])
                        {
                            *arguments = map;
                        }
                    }
                    out.push(AssistantEvent::ToolCallDelta {
                        content_index,
                        delta,
                    });
                }
            }
            "response.function_call_arguments.done" => {
                let index = value
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                if let Some(content_index) = self.slot(index, "toolCall") {
                    let arguments = value
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    if let Some(Content::ToolCall {
                        arguments: parsed, ..
                    }) = self.message.content.get_mut(content_index)
                    {
                        if let Value::Object(map) = parse_streaming_json(&arguments) {
                            *parsed = map;
                        }
                    }
                    out.push(AssistantEvent::ToolCallDelta {
                        content_index,
                        delta: String::new(),
                    });
                }
            }
            "response.output_item.done" => {
                let index = value
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                let item = value.get("item").cloned().unwrap_or(Value::Null);
                let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
                match item_type {
                    "reasoning" => {
                        if let Some(content_index) = self.slot(index, "thinking") {
                            let summary = item
                                .get("summary")
                                .and_then(Value::as_array)
                                .map(|parts| {
                                    parts
                                        .iter()
                                        .filter_map(|part| part.get("text").and_then(Value::as_str))
                                        .collect::<Vec<_>>()
                                        .join("\n\n")
                                })
                                .unwrap_or_default();
                            let content = item
                                .get("content")
                                .and_then(Value::as_array)
                                .map(|parts| {
                                    parts
                                        .iter()
                                        .filter_map(|part| part.get("text").and_then(Value::as_str))
                                        .collect::<Vec<_>>()
                                        .join("\n\n")
                                })
                                .unwrap_or_default();
                            let final_text = if summary.is_empty() { content } else { summary };
                            if let Some(Content::Thinking {
                                thinking,
                                thinking_signature,
                                ..
                            }) = self.message.content.get_mut(content_index)
                            {
                                if !final_text.is_empty() {
                                    *thinking = final_text.clone();
                                }
                                *thinking_signature = Some(item.to_string());
                            }
                            out.push(AssistantEvent::ThinkingEnd {
                                content_index,
                                content: final_text,
                            });
                        }
                    }
                    "function_call" | "custom_tool_call" => {
                        if let Some(content_index) = self.slot(index, "toolCall") {
                            if let Some(Content::ToolCall { arguments, .. }) =
                                self.message.content.get_mut(content_index)
                            {
                                if let Some(text) = item.get("arguments").and_then(Value::as_str) {
                                    if let Value::Object(map) = parse_streaming_json(text) {
                                        *arguments = map;
                                    }
                                }
                            }
                            let tool_call =
                                self.message.content.get(content_index).cloned().unwrap_or(
                                    Content::ToolCall {
                                        id: String::new(),
                                        name: String::new(),
                                        arguments: serde_json::Map::new(),
                                        thought_signature: None,
                                    },
                                );
                            out.push(AssistantEvent::ToolCallEnd {
                                content_index,
                                tool_call,
                            });
                        }
                    }
                    _other => {
                        if let Some(content_index) = self.slot(index, "text") {
                            let content = item
                                .get("content")
                                .and_then(Value::as_array)
                                .map(|parts| {
                                    parts
                                        .iter()
                                        .filter_map(|part| {
                                            part.get("text")
                                                .or_else(|| part.get("refusal"))
                                                .and_then(Value::as_str)
                                        })
                                        .collect::<Vec<_>>()
                                        .join("")
                                })
                                .unwrap_or_default();
                            if let Some(Content::Text {
                                text,
                                text_signature,
                            }) = self.message.content.get_mut(content_index)
                            {
                                if let Some(id) = item.get("id").and_then(Value::as_str) {
                                    let mut payload = Map::new();
                                    payload.insert("v".to_string(), json!(1));
                                    payload.insert("id".to_string(), json!(id));
                                    if let Some(phase) = item.get("phase").and_then(Value::as_str) {
                                        payload.insert("phase".to_string(), json!(phase));
                                    }
                                    *text_signature = Some(Value::Object(payload).to_string());
                                }
                                if !content.is_empty() {
                                    *text = content.clone();
                                }
                            }
                            out.push(AssistantEvent::TextEnd {
                                content_index,
                                content,
                            });
                        }
                    }
                }
            }
            "response.completed" | "response.incomplete" => {
                self.saw_terminal = true;
                self.finalize(value.get("response").unwrap_or(&Value::Null));
                out.push(AssistantEvent::Done {
                    reason: self.message.stop_reason,
                });
            }
            "response.failed" => {
                self.saw_terminal = true;
                let response = value.get("response").cloned().unwrap_or(Value::Null);
                let message = response
                    .get("error")
                    .map(|error| {
                        let code = error
                            .get("code")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown");
                        let text = error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("no message");
                        format!("{code}: {text}")
                    })
                    .or_else(|| {
                        response
                            .get("incomplete_details")
                            .and_then(|details| details.get("reason"))
                            .and_then(Value::as_str)
                            .map(|reason| format!("incomplete: {reason}"))
                    })
                    .unwrap_or_else(|| {
                        String::from("Unknown error (no error details in response)")
                    });
                self.message.stop_reason = StopReason::Error;
                self.message.error_message = Some(message.clone());
                out.push(AssistantEvent::Error {
                    reason: StopReason::Error,
                    message,
                });
            }
            "error" => {
                self.saw_terminal = true;
                let code = value
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let text = value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error");
                let message = format!("{code}: {text}");
                self.message.stop_reason = StopReason::Error;
                self.message.error_message = Some(message.clone());
                out.push(AssistantEvent::Error {
                    reason: StopReason::Error,
                    message,
                });
            }
            _other => {}
        }
    }

    fn finalize(&mut self, response: &Value) {
        if let Some(id) = response.get("id").and_then(Value::as_str) {
            self.message.response_id = Some(id.to_string());
        }
        if let Some(usage) = response.get("usage") {
            let cached = usage
                .get("input_tokens_details")
                .and_then(|details| details.get("cached_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cache_write = usage
                .get("input_tokens_details")
                .and_then(|details| details.get("cache_write_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let input = usage
                .get("input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .saturating_sub(cached)
                .saturating_sub(cache_write);
            self.message.usage = Usage {
                input,
                output: usage
                    .get("output_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                cache_read: cached,
                cache_write,
                cache_write_1h: None,
                reasoning: usage
                    .get("output_tokens_details")
                    .and_then(|details| details.get("reasoning_tokens"))
                    .and_then(Value::as_u64),
                total_tokens: usage
                    .get("total_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                cost: Cost::default(),
            };
            self.message.usage.cost =
                crate::decoder::calculate_cost(self.rates, &self.message.usage);
        }
        let status = response
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("completed");
        let incomplete = response
            .get("incomplete_details")
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str);
        self.message.raw_stop_reason = Some(match incomplete {
            Some(reason) => format!("{status}.{reason}"),
            None => status.to_string(),
        });
        self.message.stop_reason = match status {
            "completed" => StopReason::Stop,
            "incomplete" => {
                if incomplete == Some("max_output_tokens") {
                    StopReason::Length
                } else {
                    self.message.error_message = Some(match incomplete {
                        Some(reason) => format!("Response incomplete: {reason}"),
                        None => String::from("Response incomplete without a provider reason"),
                    });
                    StopReason::Error
                }
            }
            "in_progress" | "queued" => StopReason::Stop,
            "failed" | "cancelled" => StopReason::Error,
            _other => StopReason::Stop,
        };
        if self
            .message
            .content
            .iter()
            .any(|block| matches!(block, Content::ToolCall { .. }))
            && matches!(self.message.stop_reason, StopReason::Stop)
        {
            self.message.stop_reason = StopReason::ToolUse;
        }
    }

    /// 喂一段字节，返回解出的事件。
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<AssistantEvent>, String> {
        if self.is_cancelled() {
            self.mark_aborted();
            return Err(String::from("Request was aborted"));
        }
        self.buffer.extend_from_slice(chunk);
        let mut out = Vec::new();
        if !self.started {
            self.started = true;
            self.message.api = self.api.clone();
            self.message.provider = self.provider.clone();
            self.message.model = self.model.clone();
            self.message.timestamp = now_millis();
            out.push(AssistantEvent::Start);
        }
        // SSE：以空行分隔事件；每个事件里取 `data: ` 行。
        while let Some((position, delimiter_len)) = find_double_newline(&self.buffer) {
            if self.is_cancelled() {
                self.mark_aborted();
                return Err(String::from("Request was aborted"));
            }
            let event: Vec<u8> = self.buffer.drain(..position + delimiter_len).collect();
            let text = String::from_utf8_lossy(&event);
            for line in text.lines() {
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim();
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                if let Ok(value) = serde_json::from_str::<Value>(data) {
                    self.push_event(&value, &mut out);
                }
            }
        }
        Ok(out)
    }

    /// 流结束：补齐终止事件（ref 的 "stream ended before a terminal response event"）。
    pub fn finish(&mut self) -> Vec<AssistantEvent> {
        if self.is_cancelled() {
            self.mark_aborted();
            return Vec::new();
        }
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        if !self.started {
            return Vec::new();
        }
        if self.saw_terminal {
            return Vec::new();
        }
        let message =
            String::from("OpenAI Responses stream ended before a terminal response event");
        self.message.stop_reason = StopReason::Error;
        self.message.error_message = Some(message.clone());
        vec![AssistantEvent::Error {
            reason: StopReason::Error,
            message,
        }]
    }
}

fn find_double_newline(buffer: &[u8]) -> Option<(usize, usize)> {
    let lf = buffer.windows(2).position(|window| window == b"\n\n");
    let crlf = buffer.windows(4).position(|window| window == b"\r\n\r\n");
    match (lf, crlf) {
        (Some(lf), Some(crlf)) if lf <= crlf => Some((lf, 2)),
        (Some(_lf), Some(crlf)) => Some((crlf, 4)),
        (Some(lf), None) => Some((lf, 2)),
        (None, Some(crlf)) => Some((crlf, 4)),
        (None, None) => None,
    }
}

/// 当前毫秒时间戳（与 `decoder.rs` 的口径一致）。
fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

/// 解析"流式 JSON"（半截 JSON 也尽量给出对象；ref `parseStreamingJson`）。
fn parse_streaming_json(text: &str) -> Value {
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        return value;
    }
    // 逐步截断到最后一个能解析的前缀（ref 同款启发式：补括号 + 去尾逗号）。
    let trimmed = text.trim_end().trim_end_matches(',');
    for suffix in ["", "}", "]}", "\"}", "\"}}"] {
        let candidate = format!("{trimmed}{suffix}");
        if let Ok(value) = serde_json::from_str::<Value>(&candidate) {
            return value;
        }
    }
    Value::Object(Map::new())
}
