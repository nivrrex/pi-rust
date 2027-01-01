//! Context 与消息转换（纯函数，无 I/O）。
//!
//! 对应 RUNBOOK B1 的"trait 入参为 Context"与 B2 的"消息转换实现为纯函数"。
//! 形状取自 `golden/S25-anthropic` 与 `golden/S02` 的实际请求体，
//! 规则来源见 `spec/a-types.md`（消息类型）与 `spec/b-agent-loop.md`（转换规则）。
//!
//! **已实现**（在 `message::transform_messages`，不在本文件）：
//! - 孤儿 tool call 的处理——**不是丢弃**，而是合成 `is_error: true` +
//!   `"No result provided"` 的 ToolResult（与 ref `transform-messages.ts:175` 同文案），
//!   否则 provider 会因为"tool_call 没有对应结果"直接报错；
//! - `stopReason` 为 `error`/`aborted` 的 assistant 整条丢弃
//!   （回放半截 reasoning 或未闭合工具调用会让 provider 报错）。
//!
//! 实测（Esc 中断后 `-c`）：会话里留下 assistant 的 toolCall、没有结果，
//! 请求体里会自动补 `{"content":"No result provided","role":"tool","tool_call_id":"call_x"}`，
//! 请求合法。
//!
//! **仍未实现**：thinking 回放、reasoning 兼容项（见 `notes/p2-signoff.md`）。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// 一次请求需要的全部消息上下文。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Context {
    /// 系统提示；`None` 时请求体不出现 system 字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    /// **会话消息**（P3.0：单一数据源）。请求体形状由 [`Context::legacy_messages`]
    /// 在转换时派生，不再作为存储形态。
    #[serde(default)]
    pub messages: Vec<crate::message::Message>,
    /// 当前模型是否支持图片输入（`ResolvedModel.input_supported` 含 `"image"`）。
    /// false 时不生成 `image_url`/`image` 块，改发一行文本说明。
    #[serde(default = "default_true")]
    pub supports_images: bool,
    /// 当前模型是否推理模型（ref 的 `model.reasoning`）。
    ///
    /// 请求构造要用它决定"思考关闭时是否仍要下发 `reasoning:{effort:"none"}`"
    /// （ref `openai-responses.ts:346-360`：非推理模型**完全不带** `reasoning`）。
    #[serde(default)]
    pub reasoning_model: bool,
    /// 是否给**最后一条 user 文本块**加 `cache_control: ephemeral`。
    ///
    /// golden 里 Anthropic 侧只有最后一轮带该标记；openai 侧没有这个概念。
    #[serde(default = "default_true")]
    pub cache_control_last_user: bool,
    /// OpenAI 侧 system 消息的角色：`None` = `system`，推理模型用 `developer`
    /// （`openai-completions.ts:1225`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction_role: Option<String>,
    /// OpenAI 侧的 `reasoning_effort`（思考等级，`openai-completions.ts:925-928`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// system 块是否带 `cache_control`。oracle 实测 TS 侧恒为 true。
    #[serde(default = "default_true")]
    pub cache_control_system: bool,
}

fn default_true() -> bool {
    true
}

/// 手写 `Default`：`cache_control_last_user` 的默认值是 true，而 `bool::default()` 是 false——
/// 只靠 serde 的 `default = "…"` 不够，代码里直接构造时也会走 `Default`。
impl Default for Context {
    fn default() -> Self {
        Self {
            system: None,
            messages: Vec::new(),
            reasoning_model: false,
            supports_images: true,
            cache_control_last_user: true,
            cache_control_system: true,
            instruction_role: None,
            reasoning_effort: None,
        }
    }
}

impl Context {
    /// 转换成 `anthropic-messages` 的 messages 数组。
    ///
    /// 规则（逐条对应 golden/S25-anthropic 第 3 次请求）：
    /// - `Text` → `{type:"text", text}`；`Image` → `{type:"image", source:{type:"base64", …}}`；
    /// - assistant 的 `ToolUse` → `{type:"tool_use", id, name, input}`；
    /// - user 的 `ToolResult` → `{type:"tool_result", tool_use_id, content, is_error}`，
    ///   其 content 是**块数组**（含 image）；
    /// - 最后一条 user 消息的文本块加 `cache_control: {type:"ephemeral"}`。
    pub fn to_anthropic_messages(&self) -> Vec<Value> {
        self.to_anthropic_messages_with_options(false)
    }

    /// 同 [`Self::to_anthropic_messages`]，可带 `compat.allowEmptySignature`。
    pub fn to_anthropic_messages_with_options(&self, allow_empty_signature: bool) -> Vec<Value> {
        self.to_anthropic_messages_with_options_for_model(None, allow_empty_signature)
    }

    /// 指定目标模型（provider/api/model）的 Anthropic 消息转换：跨模型 thinking 规则按
    /// ref `transform-messages.ts` 处理。
    pub fn to_anthropic_messages_for_model(
        &self,
        provider: &str,
        model_id: &str,
        allow_empty_signature: bool,
    ) -> Vec<Value> {
        self.to_anthropic_messages_with_options_for_model(
            Some((provider, "anthropic-messages", model_id)),
            allow_empty_signature,
        )
    }

    fn to_anthropic_messages_with_options_for_model(
        &self,
        target: Option<(&str, &str, &str)>,
        allow_empty_signature: bool,
    ) -> Vec<Value> {
        // **直接消费 `Message`**（P3.0 收尾）：不再经 `ContextMessage`/`ContextBlock`。
        let messages = match target {
            Some((provider, api, model)) => {
                crate::message::transform_messages_for_model(&self.messages, provider, api, model)
            }
            None => crate::message::transform_messages(&self.messages),
        };
        let last_user = messages.iter().rposition(is_user_role);
        messages
            .iter()
            .enumerate()
            .filter_map(|(index, message)| {
                let (role, mut blocks) =
                    message_to_anthropic(message, self.supports_images, allow_empty_signature)?;
                // ref `:1331`：空 thinking 且无签名 → 跳过该块（上面用 `Value::Null` 标记）。
                blocks.retain(|block| !block.is_null());
                // oracle 实测：cache_control 落在**最后一条 user 消息的最后一块**上，
                // 与该块是 text 还是 image 无关（with-image 形态证实）。
                if self.cache_control_last_user && Some(index) == last_user && !blocks.is_empty() {
                    if let Some(last) = blocks.last_mut() {
                        last["cache_control"] = json!({ "type": "ephemeral" });
                    }
                }
                Some(json!({ "role": role, "content": blocks }))
            })
            .collect()
    }

    /// 转换成 `openai-completions` 的 messages 数组。
    ///
    /// 规则（对应 golden/S02 与 S25-openai）：
    /// - system 单独成一条 `{role:"system", content:"…"}`（字符串，不是块数组）；
    /// - user/assistant 的文本与图片合成**一个**块数组；
    /// - `ToolResult` 按上游 `openai-completions.ts:1400-1465` 成组转换。
    pub fn to_openai_messages(&self) -> Vec<Value> {
        let compat = crate::compat::OpenAiCompat::detect("", "", "");
        self.to_openai_messages_impl("", &compat, None)
    }

    /// 与 `to_openai_messages` 相同，但知道 **provider**——ref 的 reasoning 字段名要看它
    /// （`openai-completions.ts:1335-1337` 的 opencode-go 特例）。
    pub fn to_openai_messages_with_provider(&self, provider: &str) -> Vec<Value> {
        let compat = crate::compat::OpenAiCompat::detect(provider, "", "");
        self.to_openai_messages_impl(provider, &compat, None)
    }

    /// 完整形态：provider + `compat` 参与消息转换（ref `openai-completions.ts:1229-1465`）。
    pub fn to_openai_messages_with_compat(
        &self,
        provider: &str,
        compat: &crate::compat::OpenAiCompat,
    ) -> Vec<Value> {
        self.to_openai_messages_impl(provider, compat, None)
    }

    /// 带目标模型 id 的转换：跨模型 thinking 降级规则需要完整的三元组。
    pub fn to_openai_messages_with_compat_for_model(
        &self,
        provider: &str,
        model_id: &str,
        compat: &crate::compat::OpenAiCompat,
    ) -> Vec<Value> {
        self.to_openai_messages_impl(provider, compat, Some(model_id))
    }

    fn to_openai_messages_impl(
        &self,
        provider: &str,
        compat: &crate::compat::OpenAiCompat,
        target_model: Option<&str>,
    ) -> Vec<Value> {
        use crate::message::{Message, UserContent};
        let messages = match target_model {
            Some(model) => crate::message::transform_messages_for_model(
                &self.messages,
                provider,
                "openai-completions",
                model,
            ),
            None => crate::message::transform_messages(&self.messages),
        };
        let mut out: Vec<Value> = Vec::new();
        if let Some(system) = &self.system {
            out.push(json!({
                "role": self.instruction_role.as_deref().unwrap_or("system"),
                "content": system,
            }));
        }
        // **空名工具调用必须从请求里剔除**：`tool_calls.function.name` 是服务端必填，
        // 空字符串会被直接拒成 `400 [input_invalid] tool_calls.function.name is required`，
        // 而且这条消息留在历史里 ⇒ 之后每一轮都失败（真机反馈）。
        // 这是对 ref 的有意偏离，见 LIMITATIONS.md。
        let mut dropped_calls: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut last_role: Option<&'static str> = None;
        let synthetic_assistant = || {
            json!({
                "role": "assistant",
                "content": "I have processed the tool results.",
            })
        };
        let mut index = 0usize;
        while index < messages.len() {
            let message = &messages[index];
            match message {
                // system 由 `self.system` 承载（与 Anthropic 侧同样处理）。
                Message::System { .. } => {
                    last_role = Some("system");
                    index += 1;
                }
                Message::ToolResult { .. } => {
                    let mut j = index;
                    let mut image_blocks: Vec<Value> = Vec::new();
                    let mut emitted_tool = false;
                    while j < messages.len() {
                        let Message::ToolResult {
                            tool_call_id,
                            tool_name,
                            content,
                            ..
                        } = &messages[j]
                        else {
                            break;
                        };
                        if dropped_calls.contains(tool_call_id) {
                            j += 1;
                            continue;
                        }
                        emitted_tool = true;
                        let (text, images) =
                            tool_result_text_and_images(content, self.supports_images);
                        let mut tool_message = json!({
                            "role": "tool",
                            "tool_call_id": tool_call_id,
                            "content": text,
                        });
                        if compat.requires_tool_result_name && !tool_name.is_empty() {
                            tool_message["name"] = json!(tool_name);
                        }
                        out.push(tool_message);
                        image_blocks.extend(images);
                        j += 1;
                    }
                    index = j;
                    if !image_blocks.is_empty() {
                        if compat.requires_assistant_after_tool_result {
                            out.push(synthetic_assistant());
                        }
                        let mut blocks = vec![json!({
                            "type": "text",
                            "text": "Attached image(s) from tool result:",
                        })];
                        blocks.extend(image_blocks);
                        out.push(json!({ "role": "user", "content": blocks }));
                        last_role = Some("user");
                    } else if emitted_tool {
                        last_role = Some("toolResult");
                    }
                    continue;
                }
                Message::Assistant(assistant) => {
                    for block in &assistant.content {
                        if let crate::Content::ToolCall { id, name, .. } = block {
                            if name.trim().is_empty() {
                                dropped_calls.insert(id.clone());
                            }
                        }
                    }
                    let calls: Vec<Value> = assistant
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            crate::Content::ToolCall {
                                id,
                                name,
                                arguments,
                                ..
                            } => {
                                if name.trim().is_empty() {
                                    return None;
                                }
                                Some(json!({
                                    "id": id,
                                    "type": "function",
                                    "function": {
                                        "name": name,
                                        "arguments": serde_json::to_string(arguments)
                                            .unwrap_or_else(|_| "{}".to_string()),
                                    },
                                }))
                            }
                            crate::Content::Text { .. }
                            | crate::Content::Thinking { .. }
                            | crate::Content::Image { .. } => None,
                        })
                        .collect();
                    let assistant_text_parts: Vec<String> = assistant
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            crate::Content::Text { text, .. } if !text.trim().is_empty() => {
                                Some(text.clone())
                            }
                            crate::Content::Text { .. }
                            | crate::Content::Thinking { .. }
                            | crate::Content::ToolCall { .. }
                            | crate::Content::Image { .. } => None,
                        })
                        .collect();
                    let assistant_text = assistant_text_parts.join("");
                    let thinking_blocks: Vec<&str> = assistant
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            crate::Content::Thinking { thinking, .. }
                                if !thinking.trim().is_empty() =>
                            {
                                Some(thinking.as_str())
                            }
                            crate::Content::Text { .. }
                            | crate::Content::Thinking { .. }
                            | crate::Content::ToolCall { .. }
                            | crate::Content::Image { .. } => None,
                        })
                        .collect();
                    let first_signature = assistant.content.iter().find_map(|block| match block {
                        crate::Content::Thinking {
                            thinking,
                            thinking_signature,
                            ..
                        } if !thinking.trim().is_empty() => thinking_signature.clone(),
                        crate::Content::Text { .. }
                        | crate::Content::Thinking { .. }
                        | crate::Content::ToolCall { .. }
                        | crate::Content::Image { .. } => None,
                    });
                    let mut assistant_message = serde_json::Map::new();
                    assistant_message.insert("role".to_string(), json!("assistant"));
                    assistant_message.insert(
                        "content".to_string(),
                        if compat.requires_assistant_after_tool_result {
                            json!("")
                        } else {
                            Value::Null
                        },
                    );
                    if !thinking_blocks.is_empty() && compat.requires_thinking_as_text {
                        let mut blocks = vec![json!({
                            "type": "text",
                            "text": thinking_blocks.join("\n\n"),
                        })];
                        blocks.extend(
                            assistant_text_parts
                                .iter()
                                .map(|text| json!({"type": "text", "text": text})),
                        );
                        assistant_message.insert("content".to_string(), Value::Array(blocks));
                    } else if !assistant_text.is_empty() {
                        assistant_message.insert("content".to_string(), json!(assistant_text));
                    }
                    if !thinking_blocks.is_empty() && !compat.requires_thinking_as_text {
                        if let Some(signature) = first_signature {
                            let mapped = if provider == "opencode-go" && signature == "reasoning" {
                                "reasoning_content"
                            } else {
                                signature.as_str()
                            };
                            if matches!(
                                mapped,
                                "reasoning" | "reasoning_content" | "reasoning_text"
                            ) {
                                assistant_message
                                    .insert(mapped.to_string(), json!(thinking_blocks.join("\n")));
                            }
                        }
                    }
                    if !calls.is_empty() {
                        assistant_message.insert("tool_calls".to_string(), Value::Array(calls));
                    }
                    if compat.requires_reasoning_content_on_assistant_messages
                        && self.reasoning_model
                        && !assistant_message.contains_key("reasoning_content")
                    {
                        assistant_message.insert("reasoning_content".to_string(), json!(""));
                    }
                    let has_content = match assistant_message.get("content") {
                        Some(Value::String(text)) => !text.is_empty(),
                        Some(Value::Array(blocks)) => !blocks.is_empty(),
                        _other => false,
                    };
                    let has_calls = assistant_message
                        .get("tool_calls")
                        .and_then(Value::as_array)
                        .is_some_and(|calls| !calls.is_empty());
                    if has_content || has_calls {
                        out.push(Value::Object(assistant_message));
                    }
                    last_role = Some("assistant");
                }
                Message::User { content, .. } => {
                    if compat.requires_assistant_after_tool_result
                        && last_role == Some("toolResult")
                    {
                        out.push(synthetic_assistant());
                    }
                    let mut blocks: Vec<Value> = match content {
                        UserContent::Text(text) => {
                            vec![json!({ "type": "text", "text": text })]
                        }
                        UserContent::Blocks(items) => dedup_placeholders(
                            items
                                .iter()
                                .flat_map(|block| {
                                    content_to_openai(block, self.supports_images)
                                        .as_array()
                                        .cloned()
                                        .unwrap_or_default()
                                })
                                .collect(),
                            image_omitted_text(),
                        ),
                    };
                    // ref `openai-completions.ts:1259-1266`：过滤空 text（length === 0，纯空白保留），空则不发出。
                    // 注意本循环是手动 `index += 1` 的 `while`，不能用 `continue`（会跳过尾自增造成死循环）。
                    blocks.retain(|block| {
                        !(block.get("type").and_then(Value::as_str) == Some("text")
                            && block.get("text").and_then(Value::as_str) == Some(""))
                    });
                    if !blocks.is_empty() {
                        out.push(json!({"role": "user", "content": blocks}));
                        last_role = Some("user");
                    }
                }
                Message::Custom { content, .. } => {
                    if compat.requires_assistant_after_tool_result
                        && last_role == Some("toolResult")
                    {
                        out.push(synthetic_assistant());
                    }
                    out.push(json!({
                        "role": "user",
                        "content": user_blocks_for_openai(content, self.supports_images),
                    }));
                    last_role = Some("user");
                }
                Message::BashExecution {
                    command,
                    output,
                    exit_code,
                    cancelled,
                    truncated,
                    full_output_path,
                    exclude_from_context,
                    ..
                } => {
                    if !exclude_from_context.unwrap_or(false) {
                        if compat.requires_assistant_after_tool_result
                            && last_role == Some("toolResult")
                        {
                            out.push(synthetic_assistant());
                        }
                        out.push(json!({
                            "role": "user",
                            "content": [{
                                "type": "text",
                                "text": crate::message::bash_execution_to_text(
                                    command,
                                    output,
                                    *exit_code,
                                    *cancelled,
                                    *truncated,
                                    full_output_path.as_deref(),
                                ),
                            }],
                        }));
                        last_role = Some("user");
                    }
                }
                Message::BranchSummary { summary, .. } => {
                    if compat.requires_assistant_after_tool_result
                        && last_role == Some("toolResult")
                    {
                        out.push(synthetic_assistant());
                    }
                    out.push(json!({
                        "role": "user",
                        "content": [{
                            "type": "text",
                            "text": format!(
                                "{}{}{}",
                                crate::message::BRANCH_SUMMARY_PREFIX,
                                summary,
                                crate::message::BRANCH_SUMMARY_SUFFIX
                            ),
                        }],
                    }));
                    last_role = Some("user");
                }
                Message::CompactionSummary { summary, .. } => {
                    if compat.requires_assistant_after_tool_result
                        && last_role == Some("toolResult")
                    {
                        out.push(synthetic_assistant());
                    }
                    out.push(json!({
                        "role": "user",
                        "content": [{
                            "type": "text",
                            "text": format!(
                                "{}{}{}",
                                crate::message::COMPACTION_SUMMARY_PREFIX,
                                summary,
                                crate::message::COMPACTION_SUMMARY_SUFFIX
                            ),
                        }],
                    }));
                    last_role = Some("user");
                }
            }
            index += 1;
        }
        out
    }
}

/// 工具结果文案与图片块（ref `openai-completions.ts:1404-1438` + `transform-messages.ts:15-56`）。
/// 模型不支持图片时按上游先降级成相邻去重的占位文本，不再生成图片 user 消息。
fn tool_result_text_and_images(
    content: &[crate::message::ToolResultContent],
    supports_images: bool,
) -> (String, Vec<Value>) {
    let mut text_parts: Vec<String> = Vec::new();
    let mut images: Vec<Value> = Vec::new();
    let mut previous_placeholder = false;
    for block in content {
        match block {
            crate::message::ToolResultContent::Text { text, .. } => {
                text_parts.push(text.clone());
                previous_placeholder = false;
            }
            crate::message::ToolResultContent::Image {
                data, mime_type, ..
            } => {
                if supports_images {
                    images.push(json!({
                        "type": "image_url",
                        "image_url": {
                            "url": format!("data:{mime_type};base64,{data}"),
                        },
                    }));
                    previous_placeholder = false;
                } else if !previous_placeholder {
                    text_parts.push(tool_image_omitted_text().to_string());
                    previous_placeholder = true;
                }
            }
        }
    }
    let text_result = text_parts.join("\n");
    let text = if !text_result.is_empty() {
        text_result
    } else if !images.is_empty() {
        String::from("(see attached image)")
    } else {
        String::from("(no tool output)")
    };
    (text, images)
}

/// 模型不支持图片时替代**用户消息**图片的文本。
///
/// 字面量逐字取自 ref `transform-messages.ts:12`（不要改写：它进请求体、也进缓存前缀）。
fn image_omitted_text() -> &'static str {
    "(image omitted: model does not support images)"
}

/// 模型不支持图片时替代**工具结果**图片的文本（ref `transform-messages.ts:13`）。
fn tool_image_omitted_text() -> &'static str {
    "(tool image omitted: model does not support images)"
}

/// ref `transform-messages.ts:15-33` 的 `replaceImagesWithPlaceholder`：
/// 相邻的占位文本只保留一份（图片连排时不会堆出多行同样的说明）。
fn dedup_placeholders(blocks: Vec<Value>, placeholder: &str) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(blocks.len());
    for block in blocks {
        let is_placeholder = block.get("text").and_then(Value::as_str) == Some(placeholder);
        let previous_is_placeholder = out
            .last()
            .and_then(|last| last.get("text"))
            .and_then(Value::as_str)
            == Some(placeholder);
        if is_placeholder && previous_is_placeholder {
            continue;
        }
        out.push(block);
    }
    out
}

/// 会话内容块 → OpenAI 的 `content` 片段（数组形态，与旧 `block_to_openai` 一致）。
fn content_to_openai(block: &crate::Content, supports_images: bool) -> Value {
    match block {
        crate::Content::Text { text, .. } => json!([{ "type": "text", "text": text }]),
        crate::Content::Image {
            data, mime_type, ..
        } => {
            if supports_images {
                json!([{
                    "type": "image_url",
                    "image_url": { "url": format!("data:{mime_type};base64,{data}") },
                }])
            } else {
                json!([{ "type": "text", "text": image_omitted_text() }])
            }
        }
        crate::Content::Thinking { .. } | crate::Content::ToolCall { .. } => json!([]),
    }
}

/// 该消息在请求体里是否是 `user` 角色。
///
/// **`ToolResult` 也算**：会话里它是独立消息，请求体里是 user 消息里的
/// `tool_result` 块（`edit-diff`/`transform-messages` 侧的既定形状）。
/// ref `context.rs` 的 User 分支等价物：`UserContent` → OpenAI 的 `content` 数组。
fn user_blocks_for_openai(
    content: &crate::message::UserContent,
    supports_images: bool,
) -> Vec<Value> {
    match content {
        crate::message::UserContent::Text(text) => vec![json!({ "type": "text", "text": text })],
        crate::message::UserContent::Blocks(items) => items
            .iter()
            .flat_map(|block| {
                content_to_openai(block, supports_images)
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .collect(),
    }
}

fn is_user_role(message: &crate::message::Message) -> bool {
    matches!(
        message,
        crate::message::Message::User { .. } | crate::message::Message::ToolResult { .. }
    )
}

/// `Message` → `(role, 块数组)`；`None` 表示该消息不进请求体。
fn message_to_anthropic(
    message: &crate::message::Message,
    supports_images: bool,
    allow_empty_signature: bool,
) -> Option<(&'static str, Vec<Value>)> {
    use crate::message::{Message, ToolResultContent};
    match message {
        // system **不进 messages**（与旧实现、与 `Context::system` 的分工一致）：
        // 它在 `from_messages` 里被搬到 `Context.system`，请求体里由 `system` 字段承载。
        Message::System { .. } => None,
        // 三个 agent 层角色（同上：`to_llm_messages` 之后通常不会走到这里，但必须有分支且不得静默丢弃）。
        Message::Custom { content, .. } => Some((
            "user",
            user_content_to_anthropic(content, false, supports_images, allow_empty_signature),
        )),
        Message::BashExecution {
            command,
            output,
            exit_code,
            cancelled,
            truncated,
            full_output_path,
            exclude_from_context,
            ..
        } => {
            if exclude_from_context.unwrap_or(false) {
                None
            } else {
                Some((
                    "user",
                    vec![json!({
                        "type": "text",
                        "text": crate::message::bash_execution_to_text(
                            command,
                            output,
                            *exit_code,
                            *cancelled,
                            *truncated,
                            full_output_path.as_deref(),
                        ),
                    })],
                ))
            }
        }
        Message::BranchSummary { summary, .. } => Some((
            "user",
            vec![json!({
                "type": "text",
                "text": format!(
                    "{}{}{}",
                    crate::message::BRANCH_SUMMARY_PREFIX,
                    summary,
                    crate::message::BRANCH_SUMMARY_SUFFIX
                ),
            })],
        )),
        Message::CompactionSummary { summary, .. } => Some((
            "user",
            vec![json!({
                "type": "text",
                "text": format!(
                    "{}{}{}",
                    crate::message::COMPACTION_SUMMARY_PREFIX,
                    summary,
                    crate::message::COMPACTION_SUMMARY_SUFFIX
                ),
            })],
        )),
        Message::User { content, .. } => Some((
            "user",
            user_content_to_anthropic(content, false, supports_images, allow_empty_signature),
        )),
        Message::Assistant(assistant) => Some((
            "assistant",
            assistant
                .content
                .iter()
                .map(|block| {
                    content_to_anthropic(block, false, supports_images, allow_empty_signature)
                })
                .collect(),
        )),
        Message::ToolResult {
            tool_call_id,
            content,
            is_error,
            ..
        } => {
            // oracle 实测：单个文本块时 TS 发**字符串**，多块时才发块数组。
            let payload = match content.as_slice() {
                [ToolResultContent::Text { text, .. }] => Value::String(text.clone()),
                other => Value::Array(
                    other
                        .iter()
                        .map(|block| tool_result_content_to_anthropic(block, supports_images))
                        .collect(),
                ),
            };
            Some((
                "user",
                vec![json!({
                    "type": "tool_result",
                    "tool_use_id": tool_call_id,
                    "content": payload,
                    "is_error": is_error,
                })],
            ))
        }
    }
}

/// `UserContent`（字符串或块数组）→ Anthropic 块数组。
fn user_content_to_anthropic(
    content: &crate::message::UserContent,
    inside_tool_result: bool,
    supports_images: bool,
    allow_empty_signature: bool,
) -> Vec<Value> {
    use crate::message::UserContent;
    match content {
        UserContent::Text(text) => vec![json!({ "type": "text", "text": text })],
        UserContent::Blocks(blocks) => blocks
            .iter()
            .map(|block| {
                content_to_anthropic(
                    block,
                    inside_tool_result,
                    supports_images,
                    allow_empty_signature,
                )
            })
            .collect(),
    }
}

/// 会话内容块 → Anthropic 块。
///
/// **图片块在两个位置形状不同**（golden/S25-anthropic 实测）：
/// - 普通 user 图片块：`source` **不带** `media_type`；
/// - `tool_result` 里的图片块：`source` **带** `media_type`。
fn content_to_anthropic(
    block: &crate::Content,
    inside_tool_result: bool,
    supports_images: bool,
    allow_empty_signature: bool,
) -> Value {
    use crate::Content;
    match block {
        Content::Text { text, .. } => json!({ "type": "text", "text": text }),
        Content::Thinking {
            thinking,
            thinking_signature,
            ..
        } => {
            // ref `anthropic-messages.ts:1330-1352`：
            // - `:1330` `hasThinkingSignature = !!sig && sig.trim().length > 0`
            // - `:1331` 空 thinking 且无签名 → **整块跳过**
            // - `:1335-1347` 无签名时按 `allowEmptySignature`（= `model.compat?.allowEmptySignature ?? false`，`:215`；
            //   默认 **false**）→ 降级为 `{type:"text", text}`
            // - `:1348-1352` 有签名时 → `{type:"thinking", thinking, signature}`
            let signature = thinking_signature.as_deref().unwrap_or_default();
            let has_signature = !signature.trim().is_empty();
            if thinking.trim().is_empty() && !has_signature {
                return Value::Null; // 调用方过滤掉（见下方 skip_null_blocks）
            }
            if !has_signature {
                if allow_empty_signature {
                    json!({ "type": "thinking", "thinking": thinking, "signature": "" })
                } else {
                    json!({ "type": "text", "text": thinking })
                }
            } else {
                json!({ "type": "thinking", "thinking": thinking, "signature": signature })
            }
        }
        Content::Image {
            data, mime_type, ..
        } => {
            if !supports_images {
                return json!({ "type": "text", "text": image_omitted_text() });
            }
            let mut source = json!({ "type": "base64" });
            if inside_tool_result {
                source["media_type"] = json!(mime_type);
            }
            source["data"] = json!(data);
            json!({ "type": "image", "source": source })
        }
        Content::ToolCall {
            id,
            name,
            arguments,
            ..
        } => json!({ "type": "tool_use", "id": id, "name": name, "input": arguments }),
    }
}

/// `tool_result` 的内部块 → Anthropic 块（图片块带 `media_type`）。
fn tool_result_content_to_anthropic(
    block: &crate::message::ToolResultContent,
    supports_images: bool,
) -> Value {
    use crate::message::ToolResultContent;
    match block {
        ToolResultContent::Text { text, .. } => json!({ "type": "text", "text": text }),
        ToolResultContent::Image {
            data, mime_type, ..
        } => {
            if supports_images {
                json!({
                    "type": "image",
                    "source": { "type": "base64", "media_type": mime_type, "data": data },
                })
            } else {
                json!({ "type": "text", "text": tool_image_omitted_text() })
            }
        }
    }
}

impl Context {
    /// 从**会话消息**（`Message`）派生请求上下文——P3.0 要的"单一源头"入口。
    ///
    /// 映射规则（与 golden/S25-anthropic 的请求体逐项对照过）：
    /// - `System` 进 [`Context::system`]，不进 `messages`；
    /// - `User` 的字符串/块数组 → user 消息；
    /// - `Assistant` 的 `Content` 直接对应请求体的 text / thinking / tool_use 块；
    /// - `ToolResult` → **user 消息里的 `tool_result` 块**（请求体形状如此，
    ///   而会话里它是独立消息——这一层差异在转换处消掉）；
    /// - `stopReason` 为 `error`/`aborted` 的 assistant **整条丢弃**（由
    ///   [`crate::message::transform_messages`] 统一处理，这里只做搬运）。
    pub fn from_messages(system: Option<String>, messages: &[crate::message::Message]) -> Self {
        // **转换规则作用于 `Message`**（P3.0）：先丢 error/aborted 的 assistant、
        // 为未闭合的 tool call 合成结果。规则**只有这一份实现**
        // （`crate::message::transform_messages`），原先作用在 `ContextBlock` 上的
        // 那份副本已删除。
        let transformed = crate::message::transform_messages(messages);
        // 多条 system 消息按 ref 的折叠语义重放到头部（`collapsedSystemMessages`）：
        // 请求模型只有一个 `system` 字段，折叠就是等价形态。
        let (collapsed, rest) = crate::message::collapse_system_messages(&transformed);
        let system = match (system, collapsed) {
            (Some(base), Some(extra)) if !base.is_empty() && !extra.is_empty() => {
                Some(format!("{base}\n\n{extra}"))
            }
            (Some(base), Some(extra)) => Some(if base.is_empty() { extra } else { base }),
            (Some(base), None) => Some(base),
            (None, collapsed) => collapsed,
        };
        Self {
            system,
            messages: rest,
            reasoning_model: false,
            supports_images: true,
            cache_control_last_user: true,
            cache_control_system: true,
            instruction_role: None,
            reasoning_effort: None,
        }
    }
}
