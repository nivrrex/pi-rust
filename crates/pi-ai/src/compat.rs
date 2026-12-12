//! provider 兼容性表，对应 ref `ai/src/api/openai-completions.ts:1580-1720` 的
//! `detectCompat`/`getCompat` 与 `api/openai-responses.ts:65-83` 的 `getCompat`。
//!
//! **为什么要这张表**：pi 的请求体不是对所有 OpenAI 兼容服务都一样——max tokens 的字段名、
//! 是否发 `store`、system 是否用 `developer` 角色、思考参数用哪个形状、要不要发
//! `prompt_cache_key`，都按 provider/baseUrl 分叉。此前 pi-rs 恒定一套形状，
//! 对 opencode-go / deepseek / zai 这类"非标准" provider 会发错字段。
//!
//! 检测顺序照 ref：先按 provider/baseUrl 自动探测，再用 `models.json` 的 `compat` 覆盖。

use serde_json::Value;

/// 提示缓存保留策略（ref `types.ts:205-212`，默认 `short`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CacheRetention {
    None,
    #[default]
    Short,
    Long,
}

impl CacheRetention {
    /// ref `openai-responses.ts:58-70` 的 `resolveCacheRetention`：显式值优先，
    /// 否则看 `PI_CACHE_RETENTION=long`（向后兼容开关），都不满足就是 `short`。
    #[must_use]
    pub fn resolve(explicit: Option<Self>) -> Self {
        if let Some(value) = explicit {
            return value;
        }
        match std::env::var("PI_CACHE_RETENTION") {
            Ok(value) if value == "long" => Self::Long,
            Ok(_other) => Self::Short,
            Err(_not_set) => Self::Short,
        }
    }

    #[must_use]
    pub fn is_long(self) -> bool {
        self == Self::Long
    }

    #[must_use]
    pub fn is_none(self) -> bool {
        self == Self::None
    }
}

/// `max_tokens` 还是 `max_completion_tokens`（ref `openai-completions.ts:1622-1632`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MaxTokensField {
    #[default]
    MaxCompletionTokens,
    MaxTokens,
}

/// 思考参数的形状（ref `types.ts` 的 `thinkingFormat` 联合类型）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThinkingFormat {
    #[default]
    OpenAi,
    OpenRouter,
    DeepSeek,
    Together,
    Zai,
    Qwen,
    QwenChatTemplate,
    ChatTemplate,
    StringThinking,
    AntLing,
}

/// `openai-completions` 的兼容性表（只保留 pi-rs 请求体用得上的字段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenAiCompat {
    pub supports_store: bool,
    pub supports_developer_role: bool,
    pub supports_reasoning_effort: bool,
    pub supports_usage_in_streaming: bool,
    pub max_tokens_field: MaxTokensField,
    pub requires_tool_result_name: bool,
    pub requires_assistant_after_tool_result: bool,
    pub requires_thinking_as_text: bool,
    pub requires_reasoning_content_on_assistant_messages: bool,
    pub thinking_format: ThinkingFormat,
    pub supports_long_cache_retention: bool,
    pub supports_mid_convo_system_messages: bool,
    /// anthropic 风格 cache_control（`provider=="openrouter" && model 以 anthropic/ 开头`）。
    pub anthropic_cache_control: bool,
    pub send_session_affinity_headers: bool,
    pub session_affinity_openrouter: bool,
}

impl Default for OpenAiCompat {
    fn default() -> Self {
        Self {
            supports_store: true,
            supports_developer_role: true,
            supports_reasoning_effort: true,
            supports_usage_in_streaming: true,
            max_tokens_field: MaxTokensField::MaxCompletionTokens,
            requires_tool_result_name: false,
            requires_assistant_after_tool_result: false,
            requires_thinking_as_text: false,
            requires_reasoning_content_on_assistant_messages: false,
            thinking_format: ThinkingFormat::OpenAi,
            supports_long_cache_retention: true,
            supports_mid_convo_system_messages: false,
            anthropic_cache_control: false,
            send_session_affinity_headers: false,
            session_affinity_openrouter: false,
        }
    }
}

impl OpenAiCompat {
    /// 自动探测（ref `detectCompat`，`openai-completions.ts:1580-1676`）。
    #[must_use]
    pub fn detect(provider: &str, base_url: &str, model_id: &str) -> Self {
        let base_lower = base_url.to_lowercase();
        let is_zai = provider == "zai"
            || provider == "zai-coding-cn"
            || base_url.contains("api.z.ai")
            || base_url.contains("open.bigmodel.cn");
        let is_together = provider == "together"
            || base_url.contains("api.together.ai")
            || base_url.contains("api.together.xyz");
        let is_moonshot = provider == "moonshotai"
            || provider == "moonshotai-cn"
            || base_url.contains("api.moonshot.");
        let is_openrouter = provider == "openrouter" || base_url.contains("openrouter.ai");
        let is_cloudflare_workers_ai =
            provider == "cloudflare-workers-ai" || base_url.contains("api.cloudflare.com");
        let is_cloudflare_ai_gateway =
            provider == "cloudflare-ai-gateway" || base_url.contains("gateway.ai.cloudflare.com");
        let is_nvidia = provider == "nvidia" || base_url.contains("integrate.api.nvidia.com");
        let is_ant_ling = provider == "ant-ling" || base_url.contains("api.ant-ling.com");
        let is_cerebras = provider == "cerebras" || base_url.contains("cerebras.ai");
        let is_deepseek = provider == "deepseek" || base_lower.contains("deepseek.com");

        let is_non_standard = is_nvidia
            || is_cerebras
            || provider == "xai"
            || base_url.contains("api.x.ai")
            || is_together
            || base_url.contains("chutes.ai")
            || is_deepseek
            || is_zai
            || is_moonshot
            || provider == "opencode"
            || base_url.contains("opencode.ai")
            || is_cloudflare_workers_ai
            || is_cloudflare_ai_gateway
            || is_ant_ling;

        let use_max_tokens = base_url.contains("chutes.ai")
            || is_deepseek
            || is_moonshot
            || is_cloudflare_ai_gateway
            || is_together
            || is_nvidia
            || is_ant_ling
            || is_zai;

        let is_grok = provider == "xai" || base_url.contains("api.x.ai");
        // ref `:1630-1632`：openrouter 只有 `anthropic/*`、`openai/*` 这类模型的 system
        // 才能用 `developer` 角色，按**模型 id** 判定。
        let is_openrouter_developer_role_model = is_openrouter
            && (model_id.starts_with("anthropic/") || model_id.starts_with("openai/"));

        let thinking_format = if is_deepseek {
            ThinkingFormat::DeepSeek
        } else if is_zai {
            ThinkingFormat::Zai
        } else if is_together {
            ThinkingFormat::Together
        } else if is_ant_ling {
            ThinkingFormat::AntLing
        } else if is_openrouter {
            ThinkingFormat::OpenRouter
        } else {
            ThinkingFormat::OpenAi
        };

        Self {
            supports_store: !is_non_standard,
            supports_developer_role: is_openrouter_developer_role_model
                || (!is_non_standard && !is_openrouter),
            supports_reasoning_effort: !is_grok
                && !is_zai
                && !is_moonshot
                && !is_together
                && !is_cloudflare_ai_gateway
                && !is_nvidia
                && !is_ant_ling,
            supports_usage_in_streaming: true,
            max_tokens_field: if use_max_tokens {
                MaxTokensField::MaxTokens
            } else {
                MaxTokensField::MaxCompletionTokens
            },
            requires_tool_result_name: false,
            requires_assistant_after_tool_result: false,
            requires_thinking_as_text: false,
            requires_reasoning_content_on_assistant_messages: is_deepseek,
            thinking_format,
            supports_long_cache_retention: !(is_together
                || is_cloudflare_workers_ai
                || is_cloudflare_ai_gateway
                || is_nvidia
                || is_ant_ling),
            supports_mid_convo_system_messages: false,
            anthropic_cache_control: provider == "openrouter" && base_url.contains("openrouter.ai"),
            send_session_affinity_headers: is_openrouter,
            session_affinity_openrouter: is_openrouter,
        }
    }

    /// 用 `models.json` 的 `compat` 覆盖探测结果（ref `getCompat`，`:1684-1720`）。
    ///
    /// 只认本结构声明过的键；未知键忽略（ref 的字段集合更大，pi-rs 未实现的项忽略）。
    pub fn apply_overrides(&mut self, compat: &Value) {
        let Some(object) = compat.as_object() else {
            return;
        };
        if let Some(value) = object.get("supportsStore").and_then(Value::as_bool) {
            self.supports_store = value;
        }
        if let Some(value) = object.get("supportsDeveloperRole").and_then(Value::as_bool) {
            self.supports_developer_role = value;
        }
        if let Some(value) = object
            .get("supportsReasoningEffort")
            .and_then(Value::as_bool)
        {
            self.supports_reasoning_effort = value;
        }
        if let Some(value) = object
            .get("supportsUsageInStreaming")
            .and_then(Value::as_bool)
        {
            self.supports_usage_in_streaming = value;
        }
        if let Some(value) = object.get("maxTokensField").and_then(Value::as_str) {
            self.max_tokens_field = if value == "max_tokens" {
                MaxTokensField::MaxTokens
            } else {
                MaxTokensField::MaxCompletionTokens
            };
        }
        if let Some(value) = object
            .get("requiresToolResultName")
            .and_then(Value::as_bool)
        {
            self.requires_tool_result_name = value;
        }
        if let Some(value) = object
            .get("requiresAssistantAfterToolResult")
            .and_then(Value::as_bool)
        {
            self.requires_assistant_after_tool_result = value;
        }
        if let Some(value) = object
            .get("requiresThinkingAsText")
            .and_then(Value::as_bool)
        {
            self.requires_thinking_as_text = value;
        }
        if let Some(value) = object
            .get("requiresReasoningContentOnAssistantMessages")
            .and_then(Value::as_bool)
        {
            self.requires_reasoning_content_on_assistant_messages = value;
        }
        if let Some(value) = object.get("thinkingFormat").and_then(Value::as_str) {
            self.thinking_format = match value {
                "openrouter" => ThinkingFormat::OpenRouter,
                "deepseek" => ThinkingFormat::DeepSeek,
                "together" => ThinkingFormat::Together,
                "zai" => ThinkingFormat::Zai,
                "qwen" => ThinkingFormat::Qwen,
                "qwen-chat-template" => ThinkingFormat::QwenChatTemplate,
                "chat-template" => ThinkingFormat::ChatTemplate,
                "string-thinking" => ThinkingFormat::StringThinking,
                "ant-ling" => ThinkingFormat::AntLing,
                "openai" | "baseten" => ThinkingFormat::OpenAi,
                _other => ThinkingFormat::OpenAi,
            };
        }
        if let Some(value) = object
            .get("supportsLongCacheRetention")
            .and_then(Value::as_bool)
        {
            self.supports_long_cache_retention = value;
        }
        if let Some(value) = object
            .get("supportsMidConvoSystemMessages")
            .and_then(Value::as_bool)
        {
            self.supports_mid_convo_system_messages = value;
        }
        if let Some(value) = object
            .get("sendSessionAffinityHeaders")
            .and_then(Value::as_bool)
        {
            self.send_session_affinity_headers = value;
        }
        if let Some(value) = object.get("sessionAffinityFormat").and_then(Value::as_str) {
            self.session_affinity_openrouter = value == "openrouter";
        }
    }
}

/// `openai-responses` 的兼容性表（ref `openai-responses.ts:65-83`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponsesCompat {
    pub supports_developer_role: bool,
    pub supports_long_cache_retention: bool,
    pub supports_explicit_prompt_cache_mode: bool,
    pub session_affinity_openrouter: bool,
}

impl Default for ResponsesCompat {
    fn default() -> Self {
        Self {
            supports_developer_role: true,
            supports_long_cache_retention: true,
            supports_explicit_prompt_cache_mode: false,
            session_affinity_openrouter: false,
        }
    }
}

impl ResponsesCompat {
    /// ref 的 responses 侧默认值几乎都是 `true`，只按 provider/baseUrl 定 session affinity 格式。
    #[must_use]
    pub fn detect(provider: &str, base_url: &str) -> Self {
        let is_openrouter = provider == "openrouter" || base_url.contains("openrouter.ai");
        Self {
            supports_developer_role: true,
            supports_long_cache_retention: true,
            supports_explicit_prompt_cache_mode: false,
            session_affinity_openrouter: is_openrouter,
        }
    }

    pub fn apply_overrides(&mut self, compat: &Value) {
        let Some(object) = compat.as_object() else {
            return;
        };
        if let Some(value) = object.get("supportsDeveloperRole").and_then(Value::as_bool) {
            self.supports_developer_role = value;
        }
        if let Some(value) = object
            .get("supportsLongCacheRetention")
            .and_then(Value::as_bool)
        {
            self.supports_long_cache_retention = value;
        }
        if let Some(value) = object
            .get("supportsExplicitPromptCacheMode")
            .and_then(Value::as_bool)
        {
            self.supports_explicit_prompt_cache_mode = value;
        }
        if let Some(value) = object.get("sessionAffinityFormat").and_then(Value::as_str) {
            self.session_affinity_openrouter = value == "openrouter";
        }
    }
}
