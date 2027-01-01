//! `Message` 联合，对应 `ref/pi-0.87.1/packages/ai/src/types.ts` 的
//! `Message`、`SystemMessage`、`UserMessage`、`AssistantMessage`、`ToolResultMessage`
//! （见 `spec/a-types.md` 第 8–15 节）。
//!
//! 互通要求：
//! - **未知字段一律保留**（`#[serde(flatten)] extra`），读后写回不丢信息；
//! - `ToolResult` 是**独立的消息变体**，不是内容块——session 与 compact 的
//!   cut point 逻辑按 role 分派，把它建模成块会让那部分很别扭（D6）。
//!
//! **为什么在 pi-ai 而不在 pi-core**（RUNBOOK-4 的 P3.0b）：provider 要消费 `Context`
//! 里的消息，而 pi-core 依赖 pi-ai；放在 pi-core 会让 pi-ai 反过来依赖 pi-core 而成环。

use crate::AssistantMessage;
pub use crate::Content;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// 工具结果里的内容块。TS 侧是 `(TextContent | ImageContent)[]`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ToolResultContent {
    /// 文本块。
    Text {
        text: String,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    /// 图片块。
    ///
    /// **会话里存的是 `data` + `mimeType`**（golden/S25-anthropic 实测），
    /// 而请求体里的 `source` 形态属于 pi-ai 的 `ContextBlock`——两者不是同一个东西，
    /// 别混用。
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
}

/// 用户或系统消息的内容：TS 允许裸字符串或块数组。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum UserContent {
    /// 裸字符串形态（golden 里 system 消息就是这种）。
    Text(String),
    /// 块数组形态。
    Blocks(Vec<Content>),
}

/// 一条消息。四个成员的联合，按 `role` 分派。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "role", rename_all = "camelCase")]
pub enum Message {
    /// 系统消息。`content` 是字符串或文本块数组。
    System {
        content: UserContent,
        /// 毫秒时间戳。**缺省为 0**：手工编辑/其它工具写出的会话可能没有这个字段，
        /// 缺它时整条消息会反序列化失败、被 `SessionFile::read` 当成坏行**静默跳过**
        /// （F61 实测：一条合法的 user 消息因缺 `timestamp` 而在上下文里消失，
        /// `/session` 面板显示 `Total: 2 / User: 0`）。
        #[serde(default)]
        timestamp: i64,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    /// 用户消息。
    User {
        content: UserContent,
        /// 毫秒时间戳；缺省为 0（理由同 `System::timestamp`）。
        #[serde(default)]
        timestamp: i64,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    /// 助手消息——直接复用 pi-ai 的 `AssistantMessage` 形态。
    Assistant(Box<AssistantMessage>),
    /// 工具结果消息。**独立变体**，不是内容块。
    ToolResult {
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        #[serde(rename = "toolName")]
        tool_name: String,
        content: Vec<ToolResultContent>,
        #[serde(rename = "isError")]
        is_error: bool,
        /// 毫秒时间戳；缺省为 0（理由同 `System::timestamp`）。
        #[serde(default)]
        timestamp: i64,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    /// 扩展注入的自定义消息（ref `core/messages.ts:46-54` 的 `CustomMessage`）。
    ///
    /// agent 层角色；provider 边界由 [`to_llm_messages`]（ref `messages.ts:148-188` 的 `convertToLlm`）
    /// 折成 **user** 消息。
    Custom {
        #[serde(rename = "customType")]
        custom_type: String,
        content: UserContent,
        #[serde(default)]
        display: bool,
        #[serde(default)]
        details: Value,
        timestamp: i64,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    /// 用户 `!` 命令的 bash 执行记录（ref `core/messages.ts:25-38` 的 `BashExecutionMessage`）。
    ///
    /// `excludeFromContext`（`!!`）为真时**不进 LLM 上下文**（ref `:150-155` 的 `convertToLlm`
    /// 直接返回 `undefined`），但仍写进会话文件并由 `/tree` 与 TUI 重放。
    BashExecution {
        command: String,
        output: String,
        #[serde(rename = "exitCode", default)]
        exit_code: Option<i64>,
        #[serde(default)]
        cancelled: bool,
        #[serde(default)]
        truncated: bool,
        #[serde(rename = "fullOutputPath", default)]
        full_output_path: Option<String>,
        timestamp: i64,
        #[serde(rename = "excludeFromContext", default)]
        exclude_from_context: Option<bool>,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    /// 分支摘要（ref `:56-61` 的 `BranchSummaryMessage`）。
    BranchSummary {
        summary: String,
        #[serde(rename = "fromId", default)]
        from_id: Option<String>,
        timestamp: i64,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    /// 压缩摘要（ref `:63-67` 的 `CompactionSummaryMessage`）。
    CompactionSummary {
        summary: String,
        #[serde(rename = "tokensBefore", default)]
        tokens_before: u64,
        timestamp: i64,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
}

/// 把 transcript 里的多条 system 消息**重放成一条**，对应 ref `transcript.ts:68-96`
/// 的 `getCurrentSystemMessage` + `text.ts:15-21` 的 `getSystemMessageText`：
///
/// - 各条的 `content` 按出现顺序用 `\n\n` 连接；
/// - `sections` 按**名字**覆盖，`null` 表示删除该段；输出顺序是首次出现顺序；
/// - 最终文本 = `content` + 各段文本，按 `\n\n` 连接、丢掉空串。
///
/// 为什么需要它：ref 每次提示/工具装载变化都会追加一条 `content:""`+`sections` 的 system
/// 消息（`agent-session.ts:1400-1428`）。不支持中途 system 的 provider 会把这些消息
/// **折叠**到头部（`collapseSystemMessages`）；pi-rs 的请求模型只有一个 `system` 字段，
/// 折叠就是等价形态。不折叠会丢掉后续 patch（例如扩展追加的 addendum、工具变更声明）。
#[must_use]
pub fn collapse_system_messages(messages: &[Message]) -> (Option<String>, Vec<Message>) {
    fn content_text(content: &UserContent) -> String {
        match content {
            UserContent::Text(text) => text.clone(),
            UserContent::Blocks(blocks) => blocks
                .iter()
                .filter_map(|block| match block {
                    Content::Text { text, .. } => Some(text.as_str()),
                    _other => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }

    let mut contents: Vec<String> = Vec::new();
    let mut sections: Vec<(String, Option<String>)> = Vec::new();
    let mut rest: Vec<Message> = Vec::new();
    for message in messages {
        let Message::System { content, extra, .. } = message else {
            rest.push(message.clone());
            continue;
        };
        let text = content_text(content);
        if !text.is_empty() {
            contents.push(text);
        }
        // 优先用 `sections` 的原文（保序）；没有原文时退化成已排序的 map。
        let ordered: Vec<(String, Option<String>)> = match extra
            .get(SECTIONS_RAW_KEY)
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        {
            Some(Value::Object(map)) => map
                .iter()
                .map(|(name, value)| (name.clone(), value.as_str().map(str::to_string)))
                .collect(),
            Some(_other) => match extra.get("sections") {
                Some(Value::Object(map)) => map
                    .iter()
                    .map(|(name, value)| (name.clone(), value.as_str().map(str::to_string)))
                    .collect(),
                Some(_other_inner) => Vec::new(),
                None => Vec::new(),
            },
            None => match extra.get("sections") {
                Some(Value::Object(map)) => map
                    .iter()
                    .map(|(name, value)| (name.clone(), value.as_str().map(str::to_string)))
                    .collect(),
                Some(_other_inner) => Vec::new(),
                None => Vec::new(),
            },
        };
        for (name, value) in ordered {
            match sections
                .iter_mut()
                .find(|(existing, _text)| *existing == name)
            {
                Some(slot) => slot.1 = value,
                None => sections.push((name, value)),
            }
        }
    }

    let mut parts: Vec<String> = Vec::new();
    let base = contents.join("\n\n");
    if !base.is_empty() {
        parts.push(base);
    }
    for (_name, value) in sections {
        if let Some(text) = value {
            if !text.is_empty() {
                parts.push(text);
            }
        }
    }
    let collapsed = parts.join("\n\n");
    let system = if collapsed.is_empty() {
        None
    } else {
        Some(collapsed)
    };
    (system, rest)
}

/// `extra` 里存"原样写出的 `toolsAdded` 文本"的内部键。
///
/// 为什么要有它：`serde_json` 的 `Map` 是 `BTreeMap`，序列化会把 `parameters` 的键排序；
/// 而 TS 的 `declarationsEqual`（`transcript.ts:140-141`）用 `JSON.stringify` 比对工具声明，
/// **键序参与判等**。把按 TS 键序排好的数组文本放在这个键下，
/// 手写的 `Serialize` 就能用 `RawValue` **原样写出**（见 `impl Serialize for Message`）。
pub const TOOLS_ADDED_RAW_KEY: &str = "__toolsAddedRaw";

/// `extra` 里存"原样写出的 `sections` 文本"的内部键。
///
/// 与 [`TOOLS_ADDED_RAW_KEY`] 同理：TS 重放会话时会**按 `sections` 的文件顺序**拼系统提示
/// （`transcript.ts` 的 replay 逐段拼接），而 `serde_json::Map` 会把它排序成字母序
/// （`cwd, docs, preamble, rules, tools`），于是重放出来的提示与 TS 自己写的不同 ✗。
pub const SECTIONS_RAW_KEY: &str = "__sectionsRaw";

/// 其余三个变体的镜像：**只为了复用派生 Serialize**，字段与顺序与 `Message` 完全一致。
#[derive(Serialize)]
#[serde(tag = "role", rename_all = "camelCase")]
enum MessageMirror<'a> {
    User {
        content: &'a UserContent,
        timestamp: i64,
        #[serde(flatten)]
        extra: &'a Map<String, Value>,
    },
    Assistant(&'a AssistantMessage),
    ToolResult {
        #[serde(rename = "toolCallId")]
        tool_call_id: &'a str,
        #[serde(rename = "toolName")]
        tool_name: &'a str,
        content: &'a Vec<ToolResultContent>,
        #[serde(rename = "isError")]
        is_error: bool,
        timestamp: i64,
        #[serde(flatten)]
        extra: &'a Map<String, Value>,
    },
    Custom {
        #[serde(rename = "customType")]
        custom_type: &'a str,
        content: &'a UserContent,
        display: bool,
        details: &'a Value,
        timestamp: i64,
        #[serde(flatten)]
        extra: &'a Map<String, Value>,
    },
    BranchSummary {
        summary: &'a str,
        #[serde(rename = "fromId")]
        from_id: &'a Option<String>,
        timestamp: i64,
        #[serde(flatten)]
        extra: &'a Map<String, Value>,
    },
    CompactionSummary {
        summary: &'a str,
        #[serde(rename = "tokensBefore")]
        tokens_before: u64,
        timestamp: i64,
        #[serde(flatten)]
        extra: &'a Map<String, Value>,
    },
}

/// 手写 `Serialize`：**只有 `System` 变体特殊**（要把 `toolsAdded` 原样写出），其余委托镜像。
///
/// `Deserialize` 仍是派生的（`flatten` 保留 → 未知字段照旧收进 `extra`）。
impl Serialize for Message {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        match self {
            Message::System {
                content,
                timestamp,
                extra,
            } => {
                // 与原派生实现相同的顺序：`role`（内部标签）→ `content` → `timestamp` → `extra` 各键。
                let mut map = serializer.serialize_map(None)?;
                map.serialize_entry("role", "system")?;
                map.serialize_entry("content", content)?;
                map.serialize_entry("timestamp", timestamp)?;
                for (key, value) in extra {
                    if key == SECTIONS_RAW_KEY {
                        // 原样写出（`RawValue` 不做任何重排）。
                        let raw = value.as_str().unwrap_or("{}");
                        let raw: &serde_json::value::RawValue =
                            serde_json::from_str(raw).map_err(serde::ser::Error::custom)?;
                        map.serialize_entry("sections", raw)?;
                        continue;
                    }
                    if key == TOOLS_ADDED_RAW_KEY {
                        // 原样写出（`RawValue` 不做任何重排）。
                        let raw = value.as_str().unwrap_or("[]");
                        let raw: &serde_json::value::RawValue =
                            serde_json::from_str(raw).map_err(serde::ser::Error::custom)?;
                        map.serialize_entry("toolsAdded", raw)?;
                        continue;
                    }
                    if key == "toolsAdded" && extra.contains_key(TOOLS_ADDED_RAW_KEY) {
                        // 有原样文本时，跳过被排序过的那份。
                        continue;
                    }
                    if key == "sections" && extra.contains_key(SECTIONS_RAW_KEY) {
                        // 同上：有原样文本时跳过被排序的那份。
                        continue;
                    }
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
            Message::User {
                content,
                timestamp,
                extra,
            } => MessageMirror::User {
                content,
                timestamp: *timestamp,
                extra,
            }
            .serialize(serializer),
            Message::Assistant(assistant) => {
                MessageMirror::Assistant(assistant).serialize(serializer)
            }
            Message::ToolResult {
                tool_call_id,
                tool_name,
                content,
                is_error,
                timestamp,
                extra,
            } => MessageMirror::ToolResult {
                tool_call_id,
                tool_name,
                content,
                is_error: *is_error,
                timestamp: *timestamp,
                extra,
            }
            .serialize(serializer),
            Message::Custom {
                custom_type,
                content,
                display,
                details,
                timestamp,
                extra,
            } => MessageMirror::Custom {
                custom_type,
                content,
                display: *display,
                details,
                timestamp: *timestamp,
                extra,
            }
            .serialize(serializer),
            Message::BashExecution {
                command,
                output,
                exit_code,
                cancelled,
                truncated,
                full_output_path,
                timestamp,
                exclude_from_context,
                extra,
            } => {
                // 字段顺序照 ref 的对象字面量（`agent-session.ts:3497-3508`）：
                // role → command → output → exitCode → cancelled → truncated →
                // fullOutputPath（可选）→ timestamp → excludeFromContext（可选）→ extra。
                let mut map = serializer.serialize_map(None)?;
                map.serialize_entry("role", "bashExecution")?;
                map.serialize_entry("command", command)?;
                map.serialize_entry("output", output)?;
                // TS 里 `exitCode` 是 `number | undefined`：`undefined` 时 JSON.stringify **省略该键**
                // （不是写 null）。所以 `None` 也不写出，否则与 TS 样本不是逐字节一致。
                if let Some(code) = exit_code {
                    map.serialize_entry("exitCode", code)?;
                }
                map.serialize_entry("cancelled", cancelled)?;
                map.serialize_entry("truncated", truncated)?;
                if let Some(path) = full_output_path {
                    map.serialize_entry("fullOutputPath", path)?;
                }
                map.serialize_entry("timestamp", timestamp)?;
                if let Some(excluded) = exclude_from_context {
                    map.serialize_entry("excludeFromContext", excluded)?;
                }
                for (key, value) in extra {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
            Message::BranchSummary {
                summary,
                from_id,
                timestamp,
                extra,
            } => MessageMirror::BranchSummary {
                summary,
                from_id,
                timestamp: *timestamp,
                extra,
            }
            .serialize(serializer),
            Message::CompactionSummary {
                summary,
                tokens_before,
                timestamp,
                extra,
            } => MessageMirror::CompactionSummary {
                summary,
                tokens_before: *tokens_before,
                timestamp: *timestamp,
                extra,
            }
            .serialize(serializer),
        }
    }
}

/// 三个前缀/后缀常量（ref `core/messages.ts:11-24`，逐字复制）。
pub const COMPACTION_SUMMARY_PREFIX: &str =
    "The conversation history before this point was compacted into the following summary:\n\n<summary>\n";
/// 压缩摘要的收尾（ref `:16-17`）。
pub const COMPACTION_SUMMARY_SUFFIX: &str = "\n</summary>";
/// 分支摘要的开头（ref `:19-22`）。
pub const BRANCH_SUMMARY_PREFIX: &str =
    "The following is a summary of a branch that this conversation came back from:\n\n<summary>\n";
/// 分支摘要的收尾（ref `:24`）。
pub const BRANCH_SUMMARY_SUFFIX: &str = "</summary>";

/// `BashExecutionMessage` → user 文本（ref `core/messages.ts:80-99` `bashExecutionToText`）。
///
/// 逐字照抄：`Ran \`cmd\`\n` + 三反引号包围的输出（无输出为 `(no output)`）+
/// 取消/非零退出码/截断三段补充说明。
#[must_use]
pub fn bash_execution_to_text(
    command: &str,
    output: &str,
    exit_code: Option<i64>,
    cancelled: bool,
    truncated: bool,
    full_output_path: Option<&str>,
) -> String {
    let mut text = format!("Ran `{command}`\n");
    if output.is_empty() {
        text.push_str("(no output)");
    } else {
        text.push_str(&format!("```\n{output}\n```"));
    }
    if cancelled {
        text.push_str("\n\n(command cancelled)");
    } else if let Some(code) = exit_code {
        if code != 0 {
            text.push_str(&format!("\n\nCommand exited with code {code}"));
        }
    }
    if truncated {
        if let Some(path) = full_output_path {
            text.push_str(&format!("\n\n[Output truncated. Full output: {path}]"));
        }
    }
    text
}

/// `settings.images.blockImages` 的过滤（ref `sdk.ts:266-300` 的
/// `convertToLlmWithBlockImages`）：把所有 user / toolResult 消息里的图片块换成
/// 文本占位 `Image reading is disabled.`，并**去掉相邻重复**的占位文本。
///
/// 上游是"纵深防御"——图片不进请求体，与 `supports_images` 的模态过滤是两条独立路径。
#[must_use]
pub fn block_images_in_llm(messages: Vec<Message>) -> Vec<Message> {
    /// 占位文本（ref 里的字面量，不要改写）。
    const PLACEHOLDER: &str = "Image reading is disabled.";

    fn placeholder() -> Content {
        Content::Text {
            text: PLACEHOLDER.to_string(),
            text_signature: None,
        }
    }

    fn filter_blocks(blocks: Vec<Content>) -> Vec<Content> {
        if !blocks
            .iter()
            .any(|block| matches!(block, Content::Image { .. }))
        {
            return blocks;
        }
        let mut filtered: Vec<Content> = Vec::with_capacity(blocks.len());
        for block in blocks {
            let mapped = match block {
                Content::Image { .. } => placeholder(),
                other => other,
            };
            // 只去掉"相邻"的占位文本，其它块原样保留。
            let is_placeholder =
                matches!(&mapped, Content::Text { text, .. } if text == PLACEHOLDER);
            if is_placeholder
                && matches!(
                    filtered.last(),
                    Some(Content::Text { text, .. }) if text == PLACEHOLDER
                )
            {
                continue;
            }
            filtered.push(mapped);
        }
        filtered
    }

    messages
        .into_iter()
        .map(|message| match message {
            Message::User {
                content,
                timestamp,
                extra,
            } => Message::User {
                content: match content {
                    UserContent::Blocks(blocks) => UserContent::Blocks(filter_blocks(blocks)),
                    text @ UserContent::Text(_) => text,
                },
                timestamp,
                extra,
            },
            Message::ToolResult {
                tool_call_id,
                tool_name,
                content,
                is_error,
                timestamp,
                extra,
            } => Message::ToolResult {
                tool_call_id,
                tool_name,
                content: filter_tool_result_blocks(content),
                is_error,
                timestamp,
                extra,
            },
            other => other,
        })
        .collect()
}

/// `block_images_in_llm` 的工具结果分支（`ToolResultContent` 与 `Content` 是两套类型）。
fn filter_tool_result_blocks(content: Vec<ToolResultContent>) -> Vec<ToolResultContent> {
    const PLACEHOLDER: &str = "Image reading is disabled.";
    if !content
        .iter()
        .any(|block| matches!(block, ToolResultContent::Image { .. }))
    {
        return content;
    }
    let mut filtered: Vec<ToolResultContent> = Vec::with_capacity(content.len());
    for block in content {
        let mapped = match block {
            ToolResultContent::Image { .. } => ToolResultContent::Text {
                text: PLACEHOLDER.to_string(),
                extra: Map::new(),
            },
            other => other,
        };
        let is_placeholder =
            matches!(&mapped, ToolResultContent::Text { text, .. } if text == PLACEHOLDER);
        if is_placeholder
            && matches!(
                filtered.last(),
                Some(ToolResultContent::Text { text, .. }) if text == PLACEHOLDER
            )
        {
            continue;
        }
        filtered.push(mapped);
    }
    filtered
}

/// ref `core/messages.ts:148-188` `convertToLlm`：把三个 **agent 层**角色折成 user 消息，其余原样。
///
/// 在 pi-core 构造 `ProviderRequest.context` 之前调用一次即可；provider 层因此只见到 4 个已知 role。
#[must_use]
pub fn to_llm_messages(messages: &[Message]) -> Vec<Message> {
    messages
        .iter()
        .filter_map(|message| match message {
            // `!!` 的记录不进上下文（ref `messages.ts:150-155`）。
            Message::BashExecution {
                command,
                output,
                exit_code,
                cancelled,
                truncated,
                full_output_path,
                timestamp,
                exclude_from_context,
                extra,
            } => {
                if exclude_from_context.unwrap_or(false) {
                    None
                } else {
                    Some(Message::User {
                        content: UserContent::Text(bash_execution_to_text(
                            command,
                            output,
                            *exit_code,
                            *cancelled,
                            *truncated,
                            full_output_path.as_deref(),
                        )),
                        timestamp: *timestamp,
                        extra: extra.clone(),
                    })
                }
            }
            Message::Custom {
                content,
                timestamp,
                extra,
                ..
            } => Some(Message::User {
                content: content.clone(),
                timestamp: *timestamp,
                extra: extra.clone(),
            }),
            Message::BranchSummary {
                summary,
                timestamp,
                extra,
                ..
            } => Some(Message::User {
                content: UserContent::Text(format!(
                    "{BRANCH_SUMMARY_PREFIX}{summary}{BRANCH_SUMMARY_SUFFIX}"
                )),
                timestamp: *timestamp,
                extra: extra.clone(),
            }),
            Message::CompactionSummary {
                summary,
                timestamp,
                extra,
                ..
            } => Some(Message::User {
                content: UserContent::Text(format!(
                    "{COMPACTION_SUMMARY_PREFIX}{summary}{COMPACTION_SUMMARY_SUFFIX}"
                )),
                timestamp: *timestamp,
                extra: extra.clone(),
            }),
            _not_agent_role => Some(message.clone()),
        })
        .collect()
}

impl Message {
    /// 消息的 role 字符串，与线上协议一致。
    pub fn role(&self) -> &'static str {
        match self {
            Self::System { .. } => "system",
            Self::User { .. } => "user",
            Self::Assistant(_) => "assistant",
            Self::ToolResult { .. } => "toolResult",
            Self::Custom { .. } => "custom",
            Self::BashExecution { .. } => "bashExecution",
            Self::BranchSummary { .. } => "branchSummary",
            Self::CompactionSummary { .. } => "compactionSummary",
        }
    }

    /// 时间戳（Unix 毫秒）。
    pub fn timestamp(&self) -> i64 {
        match self {
            Self::System { timestamp, .. }
            | Self::User { timestamp, .. }
            | Self::ToolResult { timestamp, .. }
            | Self::BashExecution { timestamp, .. }
            | Self::Custom { timestamp, .. }
            | Self::BranchSummary { timestamp, .. }
            | Self::CompactionSummary { timestamp, .. } => *timestamp,
            Self::Assistant(message) => message.timestamp,
        }
    }

    /// 把 `timestamp == 0` 的消息补成给定毫秒时间戳；已有时间戳保持不动。
    ///
    /// 用于旧会话/手工构造消息的落盘兜底与构造期补时间，避免会话文件里出现 epoch 0。
    pub fn fill_timestamp(&mut self, timestamp: i64) -> bool {
        if self.timestamp() != 0 {
            return false;
        }
        match self {
            Self::System {
                timestamp: value, ..
            }
            | Self::User {
                timestamp: value, ..
            }
            | Self::ToolResult {
                timestamp: value, ..
            }
            | Self::BashExecution {
                timestamp: value, ..
            }
            | Self::Custom {
                timestamp: value, ..
            }
            | Self::BranchSummary {
                timestamp: value, ..
            }
            | Self::CompactionSummary {
                timestamp: value, ..
            } => *value = timestamp,
            Self::Assistant(message) => message.timestamp = timestamp,
        }
        true
    }

    /// 内容块视图。system/user 的字符串形态会转成一个文本块；
    /// assistant 直接用其内容；toolResult 的块形状不同，返回空切片。
    pub fn blocks(&self) -> Vec<Content> {
        match self {
            Self::System { content, .. }
            | Self::User { content, .. }
            | Self::Custom { content, .. } => match content {
                UserContent::Text(text) => vec![Content::Text {
                    text: text.clone(),
                    text_signature: None,
                }],
                UserContent::Blocks(blocks) => blocks.clone(),
            },
            Self::Assistant(message) => message.content.clone(),
            Self::ToolResult { .. } => Vec::new(),
            // 执行记录不是内容块消息；上下文投影由 `bash_execution_to_text` 负责。
            Self::BashExecution { .. } => Vec::new(),
            Self::BranchSummary { summary, .. } | Self::CompactionSummary { summary, .. } => {
                vec![Content::Text {
                    text: summary.clone(),
                    text_signature: None,
                }]
            }
        }
    }
}

/// 消息级的转换规则（`transform-messages.ts:166-232`），**作用于 `Message` 本身**。
///
/// - assistant 的 `stopReason` 为 `error`/`aborted` → 整条丢弃（回放半截的 reasoning 或
///   未闭合的工具调用会让 provider 报错）；
/// - 未被应答的 tool call，在遇到下一条 user 消息或对话结束时，合成
///   `is_error: true` + `"No result provided"` 的 `ToolResult` 消息。
///
/// 返回**有序**的最终序列：合成结果排在触发它的 user 消息**之前**。
pub fn transform_messages(messages: &[Message]) -> Vec<Message> {
    transform_messages_impl(messages, None)
}

/// 按目标模型转换消息（ref `transform-messages.ts:74-160`）：除孤儿 tool call/错误
/// assistant 处理外，跨模型切换时把 thinking 降级为可见文本、丢弃 redacted 与空
/// thinking，并去掉跨模型的 `textSignature`/`thoughtSignature`。
pub fn transform_messages_for_model(
    messages: &[Message],
    provider: &str,
    api: &str,
    model: &str,
) -> Vec<Message> {
    transform_messages_impl(messages, Some((provider, api, model)))
}

fn transform_messages_impl(
    messages: &[Message],
    target: Option<(&str, &str, &str)>,
) -> Vec<Message> {
    fn tool_call_ids(message: &Message) -> Vec<(String, String)> {
        let Message::Assistant(assistant) = message else {
            return Vec::new();
        };
        assistant
            .content
            .iter()
            .filter_map(|block| match block {
                Content::ToolCall { id, name, .. } => Some((id.clone(), name.clone())),
                Content::Text { .. } | Content::Thinking { .. } | Content::Image { .. } => None,
            })
            .collect()
    }

    /// 该消息应答掉的 tool call id 集合。
    fn answered_ids(message: &Message) -> Vec<String> {
        match message {
            Message::ToolResult { tool_call_id, .. } => vec![tool_call_id.clone()],
            Message::System { .. }
            | Message::User { .. }
            | Message::Assistant(_)
            | Message::Custom { .. }
            | Message::BashExecution { .. }
            | Message::BranchSummary { .. }
            | Message::CompactionSummary { .. } => Vec::new(),
        }
    }

    fn synthetic(id: &str, name: &str, timestamp: i64) -> Message {
        Message::ToolResult {
            tool_call_id: id.to_string(),
            tool_name: name.to_string(),
            content: vec![ToolResultContent::Text {
                text: "No result provided".to_string(),
                extra: serde_json::Map::new(),
            }],
            is_error: true,
            timestamp,
            extra: serde_json::Map::new(),
        }
    }

    let transformed: Vec<Message> = messages
        .iter()
        .map(|message| {
            let Some((target_provider, target_api, target_model)) = target else {
                return message.clone();
            };
            let Message::Assistant(assistant) = message else {
                return message.clone();
            };
            let is_same_model = assistant.provider == target_provider
                && assistant.api == target_api
                && assistant.model == target_model;
            if is_same_model {
                return message.clone();
            }
            let content = assistant
                .content
                .iter()
                .flat_map(|block| match block {
                    Content::Thinking {
                        thinking, redacted, ..
                    } => {
                        if redacted == &Some(true) || thinking.trim().is_empty() {
                            Vec::new()
                        } else {
                            vec![Content::Text {
                                text: thinking.clone(),
                                text_signature: None,
                            }]
                        }
                    }
                    Content::Text { text, .. } => vec![Content::Text {
                        text: text.clone(),
                        text_signature: None,
                    }],
                    Content::ToolCall {
                        id,
                        name,
                        arguments,
                        thought_signature: _,
                    } => vec![Content::ToolCall {
                        id: id.clone(),
                        name: name.clone(),
                        arguments: arguments.clone(),
                        thought_signature: None,
                    }],
                    other => vec![other.clone()],
                })
                .collect();
            let mut cloned = assistant.clone();
            cloned.content = content;
            Message::Assistant(cloned)
        })
        .collect();

    let mut out: Vec<Message> = Vec::new();
    let mut pending: Vec<(String, String)> = Vec::new();

    for message in &transformed {
        let dropped = matches!(
            message,
            Message::Assistant(assistant)
                if matches!(assistant.stop_reason, crate::StopReason::Error | crate::StopReason::Aborted)
        );
        if dropped {
            // 丢弃前先补齐它之前遗留的待定 tool call。
            for (id, name) in pending.drain(..) {
                out.push(synthetic(&id, &name, message.timestamp()));
            }
            continue;
        }

        match message {
            Message::Assistant(_) => {
                let calls = tool_call_ids(message);
                if !calls.is_empty() {
                    for (id, name) in pending.drain(..) {
                        out.push(synthetic(&id, &name, message.timestamp()));
                    }
                    pending = calls;
                }
                out.push(message.clone());
            }
            Message::User { .. } => {
                // 该消息里的 toolResult 先应答掉对应的待定调用（`Message::User` 里不含
                // toolResult，这条留给 `ToolResult` 消息），剩下的才合成补齐。
                let answered = answered_ids(message);
                pending.retain(|(id, _)| !answered.contains(id));
                for (id, name) in pending.drain(..) {
                    out.push(synthetic(&id, &name, message.timestamp()));
                }
                out.push(message.clone());
            }
            Message::ToolResult { tool_call_id, .. } => {
                pending.retain(|(id, _)| id != tool_call_id);
                out.push(message.clone());
            }
            Message::System { .. }
            | Message::Custom { .. }
            | Message::BashExecution { .. }
            | Message::BranchSummary { .. }
            | Message::CompactionSummary { .. } => out.push(message.clone()),
        }
    }
    for (id, name) in pending.drain(..) {
        out.push(synthetic(&id, &name, 0));
    }
    out
}
