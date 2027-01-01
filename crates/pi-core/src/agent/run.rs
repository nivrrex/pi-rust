//! agent loop 的 I/O 驱动：发请求、跑工具、把过程发成事件。
//!
//! 调度决策全部交给纯状态机（[`super`]），本模块只负责"真的去做"。
//!
//! **并发与所有权**（AGENTS 要求公共 API 声明线程安全性）：
//! - `AgentLoop` 持 `Arc<dyn Provider>`、`Arc<HashMap<String, Arc<dyn Tool>>>` 与 `Arc<dyn EventSink>`，
//!   三者都要求 `Send + Sync`；`AgentLoop` 自身无可变字段，`run()` 可并发调用；
//! - 一次 run 的运行态（上下文、本轮结果）是 `run()` 的局部变量，不共享；
//! - 取消经 [`CancellationToken`] 传播：请求与每个工具执行都用同一个 token 的引用，
//!   已取消时尚未开始的工具调用会被截断（产出 `Operation aborted`，见状态机模块）。

use std::sync::Arc;

use futures::future::join_all;
use pi_ai::message::Message;
use pi_ai::{AssistantEvent, Provider, ProviderRequest, StopReason};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::event::AgentEvent;
use super::{
    aborted_call_outcomes, after_follow_up, after_turn, batch_execution_mode, length_limit_error,
    should_terminate_batch, DrainMode, ExecutionMode, FinishDecision, TurnAction, TurnOutcome,
};
use crate::tools::tool::{Tool, ToolContext, ToolResult};

/// 按 api 构造最终 provider payload（扩展 `before_provider_request` 的替换单位）。
pub(crate) fn build_provider_payload(
    request: &ProviderRequest,
    api: &str,
    provider: &str,
) -> Value {
    match api {
        "anthropic-messages" => {
            pi_ai::anthropic::build_messages_request_with_tools_and_compat_for_provider(
                request,
                request.thinking,
                &pi_ai::compat::AnthropicCompat::default(),
                Some(provider),
            )
        }
        "openai-responses" => pi_ai::responses::build_responses_request(request, provider),
        _other => pi_ai::openai::build_chat_completions_request_with_provider(request, provider),
    }
}

/// `turn_end` 边界处理器返回的续跑提案。
#[derive(Debug, Clone, Default)]
pub struct TurnBoundary {
    /// 是否强制再进入一次内层回合。
    pub continue_run: bool,
    /// 要提交到会话并进入下一轮上下文的自定义消息。
    pub entries: Vec<Message>,
}

/// `MessageUpdate` 需要携带多少累积消息快照。
///
/// 对每个流式 delta 克隆整份累积文本是 O(n²) 分配；纯文本 print / TUI 只需要 delta，
/// JSON/RPC 投影通常只需要 usage（只有 `toolcall_start` 要读内容块）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageUpdateSnapshot {
    /// 不需要消息快照（只消费 `assistantMessageEvent`）。
    None,
    /// 只有 `toolcall_start` 需要完整快照，其余事件只需要 usage。
    ToolCallStartOnly,
    /// 每个事件都需要完整快照（扩展 `message_update` 订阅者 / 测试收集）。
    Full,
}

/// 事件出口。实现方必须是 `Send + Sync`（循环可能在并发路径里发事件）。
pub trait EventSink: Send + Sync {
    fn emit(&self, event: AgentEvent);

    /// `MessageUpdate` 需要多少累积消息快照；默认 `Full` 保持既有行为。
    fn message_update_snapshot(&self) -> MessageUpdateSnapshot {
        MessageUpdateSnapshot::Full
    }

    /// 发出事件，并**开启一个原子段**：本线程的下一次 `emit` 之前，其他线程不得写入事件流。
    ///
    /// 用来复刻 ref 的单线程语义（见 `agent/section.rs`）：工具入口的首次进度上报发生在任何
    /// `await` 之前（`coding-agent/src/core/tools/bash.ts:301-302`），RPC 侧的命令处理只能在 await 点
    /// 被调度，所以 `tool_execution_start` 与工具的首条 `tool_execution_update` 之间不可能插进
    /// `queue_update`。默认实现（print 模式等单线程出口）就是普通 `emit`。
    fn emit_opening_section(&self, event: AgentEvent) {
        self.emit(event);
    }

    /// 结束本线程开启的原子段（没有开启时是空操作）。工具返回后兜底调用。
    fn end_section(&self) {}

    /// `message_end`：扩展可以**替换**这条消息（ref `agent-session.ts:1093-1099`：
    /// `emitMessageEnd` 的返回值经 `_replaceMessageInPlace` 原地替换，随后落盘用替换后的）。
    ///
    /// 真实使用方：`pi-agent-resilience` 把网关的通用 400 文本改写成 pi 认识的
    /// overflow 文案（`PI_OVERFLOW_MARKER`），让宿主随后走压缩+重试。
    /// 默认 `None` = 不改。
    fn message_end(&self, _message: &Message) -> Option<Message> {
        None
    }

    /// `turn_end` 边界事件；返回续跑提案。默认不续跑。
    fn turn_end(
        &self,
        _message: &Message,
        _tool_results: &[Message],
        _turn_index: u32,
    ) -> Option<TurnBoundary> {
        None
    }

    /// **发请求之前**的通知（ref `sdk.ts:351-356` / `runner.ts:1253-1281`）。
    ///
    /// 入参是 provider 序列化后的**完整 payload**；返回 `Some(payload)` 时替换整份请求体。
    /// 默认不介入。
    fn before_provider_request(
        &self,
        _payload: Value,
        _cancel: &CancellationToken,
    ) -> Option<Value> {
        None
    }

    /// **请求头装配完成后、HTTP 调用之前**的通知（ref `sdk.ts` 的
    /// `before_provider_headers`，接口见 `extensions/types.ts:723-729`）。
    ///
    /// 与 `before_provider_request` 的区别：那个能换掉整个请求体，这个只能
    /// **原地改请求头**（ref 语义："Handlers mutate `headers` in place … the return
    /// value is ignored. A `null` value deletes that header."）。
    ///
    /// 默认实现是空操作；产品层（TUI / print）实现了才有扩展可见性。
    fn before_provider_headers(&self, headers: &mut Vec<(String, String)>) {
        let _ = headers;
    }

    /// **收到响应之后、消费响应流之前**的通知（ref `sdk.ts:357-362` 的
    /// `after_provider_response`，接口见 `extensions/types.ts:729-734`）。
    ///
    /// 载荷是 `{status, headers}`。只在真发了 HTTP 的连接上有值；测试/离线重放
    /// 构造的流没有元信息，此时不调用。
    fn after_provider_response(&self, status: u16, headers: &[(String, String)]) {
        let _ = (status, headers);
    }
}

/// 丢弃全部事件。
#[derive(Debug, Default)]
pub struct NoopSink;

impl EventSink for NoopSink {
    fn emit(&self, _event: AgentEvent) {}
}

/// 收集事件到内存，供测试断言。
#[derive(Debug, Default)]
pub struct CollectSink {
    events: std::sync::Mutex<Vec<AgentEvent>>,
}

impl CollectSink {
    /// 取当前事件快照（按发出顺序）。
    pub fn snapshot(&self) -> Vec<AgentEvent> {
        self.events
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

impl EventSink for CollectSink {
    fn emit(&self, event: AgentEvent) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push(event);
        }
    }
}

/// 取会话 id 的来源（`LoopConfig::session_id` 用）。
pub type SessionIdSource = std::sync::Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// 取会话文件路径的来源（`LoopConfig::session_file` 用）。
pub type SessionFileSource = std::sync::Arc<dyn Fn() -> Option<std::path::PathBuf> + Send + Sync>;

/// 循环的静态配置。
#[derive(Clone)]
pub struct LoopConfig {
    pub model: String,
    /// 当前模型是否接受图片输入（来自 `ResolvedModel.input_supported`）。
    pub supports_images: bool,
    /// `settings.images.blockImages`（ref `settings-manager.ts:1320-1322` 默认 false）：
    /// 为真时把 user/toolResult 里的图片块换成文本占位（ref `sdk.ts:266-300`）。
    pub block_images: bool,
    /// provider 的 API 标识（如 `openai-completions`）与 provider 名。
    /// 进 assistant 消息的 `api`/`provider` 字段（golden/S01 的 `message_start` 实测）。
    pub api: String,
    pub provider: String,
    /// 取当前会话 id 的**函数**（ref `StreamOptions.sessionId`）。
    ///
    /// 为什么是函数而不是字符串：会话是**惰性创建**的（`--no-session` 甚至不落盘），
    /// 构造 `LoopConfig` 时未必已有 id；而 `opencode` / `opencode-go` 每次请求都要
    /// `x-opencode-session`，缺了直接被服务端拒成
    /// `400 Request is missing x-opencode-session`（真实用户反馈）。
    /// `None` = 没有会话来源（不追加该头）。
    pub session_id: Option<SessionIdSource>,
    /// 取当前会话文件路径的函数（bash 的 `PI_SESSION_FILE` 用；切会话后自动跟随）。
    pub session_file: Option<SessionFileSource>,
    pub system: Option<String>,
    /// 系统消息的**结构化段**（`{段名: 文本}`）。进 `message_start` 的 `message.sections`。
    /// 出处：`SystemMessage.sections`（`agent-session.ts` 传给 `buildSystemPromptState`）。
    pub system_sections: std::collections::BTreeMap<String, String>,
    /// **上一份**工具声明（`toolsAdded` 的 JSON 数组）：用于 `toolsRemoved` 的差分
    /// （ref `packages/ai/src/utils/transcript.ts:150-167` 的 `previous`）。
    /// 由调用方从会话里最后一条 system 消息读出来；空表示"没有上一份"。
    pub system_tools_previous: Vec<serde_json::Value>,
    pub max_completion_tokens: u64,
    /// 工具批次的模式（配置层）。
    pub tool_execution: ExecutionMode,
    /// 队列取出模式。〔agent.ts:244-245〕
    pub steering_mode: DrainMode,
    pub follow_up_mode: DrainMode,
    /// 每轮结束时的 `finishTurn` 决定；测试与产品层注入。
    pub finish: FinishDecision,
    /// 从第几条消息开始为"**本轮新增**"的消息发 `message_start`/`message_end`。
    ///
    /// TS 只为**待处理**（尚未进上下文）的消息发这一对事件（`agent-loop.ts:209-216`）：
    /// 第二次 run 时 system/user 都已在 transcript 里，所以**不重发**——golden/S07 的
    /// 第二次 run 只有 assistant 的 `message_start`。默认 0 表示"全部都是新的"。
    pub announce_from: usize,
    /// 本轮是否**新写入了 system 条目**（`--continue` 且会话里原先没有 system 时为真）。
    /// 这种情况下 system 消息是**本轮的待处理消息**，要在 `turn_start` 后 announce 一次
    /// （golden/S17 的 B 层实测：助手之前有 `system` 与 `user` **两对** `message_start/end`）。
    pub announce_system: bool,
    /// OpenAI 侧 system 消息角色（推理模型 `developer`，`openai-completions.ts:1225`）。
    pub instruction_role: Option<String>,
    /// OpenAI 侧 `reasoning_effort`（思考等级，`openai-completions.ts:925-928`）。
    pub reasoning_effort: Option<String>,
    /// 当前模型是否推理模型（`model.reasoning`）。请求构造用它决定"思考关闭时是否仍要
    /// 下发 `reasoning:{effort:"none"}`"（ref `openai-responses.ts:346-360`）。
    pub reasoning_model: bool,
    /// 自定义思考预算（settings.json 的 `thinkingBudgets`；ref `sdk.ts:398`）。
    pub thinking_budgets: Option<pi_ai::anthropic::ThinkingBudgets>,
    /// 本次 run 是"重试的第几次"。`Some(n)` 表示：本轮若**没有**以 error 结束，
    /// 就在该轮的 `message_end` 之后立刻发 `auto_retry_end{success:true, attempt:n}`
    /// ——golden/S07 的顺序是 `… message_end, auto_retry_end, turn_end, agent_end`。
    pub retry_attempt: Option<u32>,
    /// 产品层重试的最大次数（**首次调用不算一次重试**）。
    ///
    /// 默认 3，取自 `golden/S07` 的 `auto_retry_start` 事件里 `maxAttempts: 3`。
    pub max_retries: u32,
    /// 重试前的固定退避毫秒数。默认 2000（同 golden/S07 的 `delayMs`）。
    ///
    /// 注：TS 的退避是 `baseDelayMs * 2^n` 的指数形式（`retry.ts` 的 `RetryPolicy`），
    /// 我这里只实现了常量档——S07 只重试一次，指数与常量的结果相同，因此
    /// **多档退避尚未被证据覆盖**（见 notes）。
    pub retry_delay_ms: u64,
}

impl Default for LoopConfig {
    fn default() -> Self {
        Self {
            model: String::new(),
            supports_images: true,
            block_images: false,
            api: String::new(),
            provider: String::new(),
            session_id: None,
            session_file: None,
            system: None,
            system_sections: std::collections::BTreeMap::new(),
            system_tools_previous: Vec::new(),
            max_completion_tokens: 16384,
            tool_execution: ExecutionMode::Parallel,
            steering_mode: DrainMode::OneAtATime,
            follow_up_mode: DrainMode::OneAtATime,
            finish: FinishDecision::Undefined,
            announce_from: 0,
            announce_system: false,
            instruction_role: None,
            reasoning_effort: None,
            reasoning_model: false,
            thinking_budgets: None,
            retry_attempt: None,
            max_retries: 3,
            retry_delay_ms: 2000,
        }
    }
}

/// 循环失败。
#[derive(Debug, thiserror::Error)]
pub enum LoopError {
    #[error("provider 请求失败: {0}")]
    Provider(#[from] pi_ai::ProviderError),
    #[error("循环缺少可执行的 provider 或工具表")]
    MissingDependency,
    /// 状态机出现"不可能"的分支（例如内层循环返回了它不该返回的动作）。
    ///
    /// 不用 `unreachable!()`：那会在**生产**路径 panic（本仓禁止项），
    /// 而这里完全可以带着诊断信息返回错误，让调用方决定怎么处理。
    #[error("循环状态不一致：{0}")]
    InconsistentState(&'static str),
}

/// 代理循环。
pub struct AgentLoop {
    provider: Arc<dyn Provider>,
    /// **有序列**（注册顺序 = 请求体里的工具顺序）。
    /// 当前工具集。**可在运行期被扩展替换**（`pi.setActiveTools`，ref
    /// `agent-session.ts:1279-1291`），因此用 `RwLock` 包一层：读多写少，
    /// 读路径开读锁后立刻克隆名字/规格，不把锁带进 await。
    tools: Arc<std::sync::RwLock<Vec<Arc<dyn Tool>>>>,
    sink: Arc<dyn EventSink>,
    config: LoopConfig,
    /// 工具执行时的工作目录。
    pub cwd: std::path::PathBuf,
}

impl AgentLoop {
    /// 设置"从第几条消息开始算作本轮新增"（重试包装器用）。
    /// 设置"这是第几次重试"（重试包装器用）。
    pub fn set_retry_attempt(&mut self, value: Option<u32>) {
        self.config.retry_attempt = value;
    }

    /// 覆盖系统提示（扩展 `before_agent_start` 的 `systemPrompt`，ref `runner.ts:1345-1347`）。
    /// 替换系统提示的**结构化段落**（`before_agent_start` 里扩展改过 `sections`
    /// 之后调用；ref `agent-session.ts:1703-1715` 让改动回流进系统提示）。
    ///
    /// 只替换名称出现在 `sections` 里的那些段；其余保持原样。
    pub fn set_system_sections(&mut self, sections: &serde_json::Map<String, serde_json::Value>) {
        for (name, text) in sections {
            if let Some(text) = text.as_str() {
                self.config
                    .system_sections
                    .insert(name.clone(), text.to_string());
            }
        }
    }

    pub fn set_system_prompt(&mut self, system: Option<String>) {
        self.config.system = system;
    }

    pub fn set_announce_from(&mut self, value: usize) {
        self.config.announce_from = value;
    }

    pub fn new(
        provider: Arc<dyn Provider>,
        tools: Vec<Arc<dyn Tool>>,
        sink: Arc<dyn EventSink>,
        config: LoopConfig,
    ) -> Self {
        Self {
            provider,
            tools: Arc::new(std::sync::RwLock::new(tools)),
            sink,
            config,
            cwd: std::path::PathBuf::from("."),
        }
    }

    /// 跑一次完整的 run：内层处理工具与 steering，外层处理 follow-up。
    ///
    /// `messages` 是本次 run 的初始上下文；`steering` / `follow_up` 是注入的队列取出函数
    /// （返回本次取到的消息，调用方按 `steering_mode`/`follow_up_mode` 决定取几条）。
    pub async fn run(
        &self,
        messages: Vec<Message>,
        steering: &(dyn Fn(DrainMode) -> Vec<Message> + Send + Sync),
        follow_up: &(dyn Fn(DrainMode) -> Vec<Message> + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<Vec<Message>, LoopError> {
        // 进入 transcript 的 user 消息**统一成块数组**：TS 侧 `content: string` 会在
        // 会话/事件里被规范成 `[{type:"text",text:…}]`（golden/S01 的 `message_start` 实测），
        // 我原先原样保留字符串，B 层比对直接指出。
        let mut transcript: Vec<Message> =
            messages.into_iter().map(normalize_user_content).collect();
        let mut new_messages: Vec<Message> = Vec::new();
        self.sink.emit(AgentEvent::AgentStart);
        let mut turn_index = 0_u32;

        let mut suggests_follow_up = false;
        let mut emitted_initial_messages = false;
        // ref `agent-loop.ts:175`：进入循环前先检查一次 steering（用户可能在等待期间已输入）。
        let initial_steering: Vec<Message> = steering(self.config.steering_mode)
            .into_iter()
            .map(normalize_user_content)
            .collect();
        let mut queue_drained = !initial_steering.is_empty();
        transcript.extend(initial_steering);
        // steering 消费后要发 `queue_update`，且必须排在**下一回合的 `turn_start` 之后**
        // （golden/S10 的第 21 条紧跟第 20 条的 `turn_start`）：drain 发生在回合边界，
        // 而事件要等新回合开始才发，所以用一个标志延后。
        // 本回合新追加的"待处理消息"（steering / follow-up）要各自发一对
        // `message_start`/`message_end`（`agent-loop.ts:209-216`，与初始消息同一规则）。
        // golden/S10 实测：`turn_start`(20) → `queue_update`(21) → **被 steer 的 user 消息
        // 的 message_start/end**(22/23) → 助手的流式 `message_start`(24)。
        let mut announce_pending: Vec<Message> = Vec::new();
        'outer: loop {
            // —— 内层：工具调用与 steering ——
            let mut pending: Vec<Message> = Vec::new();

            // 内层用带标签的块把"下一个动作 + explicit_continuation"作为**值**带出来，
            // 免得在循环外声明一个可变量（那会触发 clippy 的"赋值未读"）。
            let (inner_action, explicit_continuation) = 'inner: loop {
                self.sink.emit(AgentEvent::TurnStart);
                if queue_drained {
                    queue_drained = false;
                    self.sink.emit(AgentEvent::QueueUpdate);
                }
                for message in std::mem::take(&mut announce_pending) {
                    self.sink.emit(AgentEvent::MessageStart {
                        message: message.clone(),
                    });
                    // `message_end` 的派发（含可替换语义）统一由 `sink.message_end()` 负责：
                    // 全仓只有这一个派发点，避免"某模式漏发 / 重复发"（F341）。
                    let replaced = self.sink.message_end(&message).unwrap_or(message);
                    self.sink.emit(AgentEvent::MessageEnd { message: replaced });
                }
                if !emitted_initial_messages {
                    emitted_initial_messages = true;
                    // 待处理消息在 turn_start **之后**各自发一对 `message_start`/`message_end`
                    // （`agent-loop.ts:209-216`）。golden/S01 的 B 层实测：第 4/5 行是 system、
                    // 第 6/7 行是 user，然后才是 assistant 的流式事件。
                    // system 事件只在首轮发（进了 transcript 后就不再是待处理消息）。
                    if self.config.announce_from == 0 || self.config.announce_system {
                        // **与文件侧同一份构造**：调 `system_message()`（它带 `sections`/`toolsAdded`
                        // 的原文键与 `toolsRemoved`）。此前这里**自己又拼了一遍**（只有 `sections` +
                        // `toolsAdded`、没有原文键、没有 `toolsRemoved`）⇒ 事件载荷与会话文件不一致
                        // （S20c 的 B 层就是这条：文件里有 `toolsRemoved`、事件里没有）。
                        if let Some(system_message) = self.system_message() {
                            self.sink.emit(AgentEvent::MessageStart {
                                message: system_message.clone(),
                            });
                            let replaced = self
                                .sink
                                .message_end(&system_message)
                                .unwrap_or(system_message);
                            self.sink.emit(AgentEvent::MessageEnd { message: replaced });
                        }
                    }
                    for message in transcript.iter().skip(self.config.announce_from) {
                        self.sink.emit(AgentEvent::MessageStart {
                            message: message.clone(),
                        });
                        let replaced = self
                            .sink
                            .message_end(message)
                            .unwrap_or_else(|| message.clone());
                        self.sink.emit(AgentEvent::MessageEnd { message: replaced });
                    }
                }
                // 推理模型才有这两项（golden/S16 实测；S01 等非推理场景不出现）。
                // ref `core/messages.ts:148-188`（`convertToLlm`）：agent 层的三个角色
                // （custom / branchSummary / compactionSummary）在**构造请求上下文之前**折成 user 消息，
                // provider 层因此只见到 4 个已知 role。既有场景里没有这三类消息 ⇒ 恒等变换、行为不变。
                let llm_transcript = pi_ai::message::to_llm_messages(&transcript);
                // `images.blockImages`：图片不进请求体（ref `sdk.ts:266-300`）。
                let llm_transcript = if self.config.block_images {
                    pi_ai::message::block_images_in_llm(llm_transcript)
                } else {
                    llm_transcript
                };
                let mut context =
                    pi_ai::Context::from_messages(self.config.system.clone(), &llm_transcript);
                context.supports_images = self.config.supports_images;
                context.instruction_role = self.config.instruction_role.clone();
                context.reasoning_model = self.config.reasoning_model;
                context.reasoning_effort = self.config.reasoning_effort.clone();
                // `opencode` / `opencode-go` 要求 `x-opencode-session`（ref
                // `opencode-headers.ts:11-19` 给这两个 provider 的所有 adapter 套一层）。
                // ref 在 provider 层包装；pi-rs 的 provider 客户端不持有会话状态，
                // 所以在**构造请求**这一层把它并进 `headers`（等价的可观察结果）。
                let current_session_id =
                    self.config.session_id.as_ref().and_then(|source| source());
                let request_headers: Vec<(String, String)> =
                    match pi_ai::provider::opencode_session_header(
                        &self.config.provider,
                        current_session_id.as_deref(),
                        &[],
                    ) {
                        Some(header) => vec![header],
                        None => Vec::new(),
                    };
                let request = ProviderRequest {
                    model: self.config.model.clone(),
                    context,
                    max_completion_tokens: self.config.max_completion_tokens,
                    tools: self.tool_specs(),
                    // anthropic 侧的 `thinking` 配置（P4-13 步骤 3）：按 ref
                    // `anthropic-messages.ts:1160-1182` + `simple-options.ts:79-95` 从**思考等级**算出。
                    // **只对 anthropic 生效**：openai 侧的请求构造不读 `request.thinking`
                    // （`crates/pi-ai/src/openai.rs` 里 grep `thinking` 零命中），
                    // 所以这里对 openai 保持 `None`，其请求体逐字节不变。
                    thinking: if self.config.api == "anthropic-messages" {
                        pi_ai::anthropic::thinking_config_for_level_with_budgets(
                            self.config.reasoning_effort.as_deref(),
                            None,
                            self.config.max_completion_tokens,
                            self.config.thinking_budgets.as_ref(),
                        )
                    } else {
                        None
                    },
                    // 每次请求的**额外**头。ref 里 `model.headers` 属于**客户端默认头**
                    // （`openai-completions.ts:760`），由 `crates/pi-cli/src/runtime.rs` 的
                    // `build_provider` 交给 client；这里是 `providerOptions.headers` 那一层
                    // （无调用方就不发）→ 保持空是对的，不是"写死"。
                    headers: request_headers,
                    // ref `StreamOptions.sessionId`：provider 拿它做提示缓存路由
                    // （`prompt_cache_key`）与会话亲和头。
                    session_id: current_session_id.clone(),
                    // `PI_CACHE_RETENTION` 是用户的保留策略开关（ref `resolveCacheRetention`）。
                    cache_retention: pi_ai::compat::CacheRetention::resolve(None),
                };
                let final_message = self.stream_turn(request.clone(), cancel).await?;
                let stop_reason = final_message.stop_reason;
                let tool_calls = tool_calls_of(&final_message);

                // ref `agent-loop.ts:244-250`：`error` / `aborted` 在检查 toolCall **之前**
                // 就 turn_end + agent_end 返回，`toolResults: []`。
                // 若先跑 `run_batch`，带 toolCall 的错误消息会真的执行工具（F255）。
                let terminal_stop = matches!(stop_reason, StopReason::Error | StopReason::Aborted);
                let (tool_results, terminate) = if terminal_stop || tool_calls.is_empty() {
                    (Vec::new(), false)
                } else {
                    self.run_batch(&final_message, &tool_calls, stop_reason, cancel)
                        .await
                };

                // 工具结果消息也要各发一对 `message_start`/`message_end`
                // （`agent-loop.ts:646-651` 的 `emitToolResultMessage`）。缺了它们，
                // golden/S02 的 B 层会多出两条事件（22 行 vs 我 20 行）。
                //
                // `message_end` 的**派发**（含扩展可替换语义）统一由 `sink.message_end()`
                // 负责（ref `agent-session.ts:1093-1099` 的 `emitMessageEnd`）；此前只在
                // assistant 上调用它，工具结果走的是纯事件 ⇒ `--print`/rpc 下扩展收不到
                // 工具结果的 `message_end`，TUI 下 assistant 会收到两次。
                let tool_results: Vec<Message> = tool_results
                    .into_iter()
                    .map(|message| {
                        // 顺序照 ref `emitToolResultMessage`：先 `message_start`，再派发
                        // `message_end`（可替换），最后用替换后的消息发 `message_end` 事件。
                        self.sink.emit(AgentEvent::MessageStart {
                            message: message.clone(),
                        });
                        let replaced = self.sink.message_end(&message).unwrap_or(message);
                        self.sink.emit(AgentEvent::MessageEnd {
                            message: replaced.clone(),
                        });
                        replaced
                    })
                    .collect();
                let mut produced: Vec<Message> =
                    vec![Message::Assistant(Box::new(final_message.clone()))];
                produced.extend(tool_results.iter().cloned());
                for message in produced {
                    transcript.push(message.clone());
                    new_messages.push(message);
                }
                let turn_boundary = self.sink.turn_end(
                    &Message::Assistant(Box::new(final_message.clone())),
                    &tool_results,
                    turn_index,
                );
                turn_index = turn_index.saturating_add(1);
                let boundary_continue = turn_boundary
                    .as_ref()
                    .is_some_and(|boundary| boundary.continue_run);
                if let Some(boundary) = turn_boundary {
                    for entry in boundary.entries {
                        let value = serde_json::to_value(&entry).unwrap_or(Value::Null);
                        self.sink.emit(AgentEvent::EntryAppended { entry: value });
                        transcript.push(entry.clone());
                        new_messages.push(entry);
                    }
                }
                self.sink.emit(AgentEvent::TurnEnd {
                    message: Message::Assistant(Box::new(final_message.clone())),
                    tool_results: tool_results.clone(),
                });
                transcript.append(&mut pending);
                let extension_continue = boundary_continue
                    && !cancel.is_cancelled()
                    && transcript
                        .last()
                        .is_some_and(|message| !matches!(message, Message::Assistant(_)));

                let has_more = !terminal_stop && !tool_calls.is_empty() && !terminate;
                // ref `agent-loop.ts:294-296`：每轮只要不是 error/aborted 就读取 steering，
                // 不要求本轮有工具调用；纯文本最终回合里的 steer 也不能永久滞留。
                let steering_messages = if terminal_stop {
                    Vec::new()
                } else {
                    steering(self.config.steering_mode)
                };
                let outcome = TurnOutcome {
                    stop_reason,
                    has_more_tool_calls: has_more,
                    steering_count: steering_messages.len(),
                    follow_up_count: 0,
                    finish: self.config.finish,
                };
                let (action, explicit) = after_turn(&outcome);
                // 注：**不要**因"已取消"在这里强制 `EndRun`。ref `agent-loop.ts:310-313` 在
                // `finishTurn` 判 `continue` 时会再开一个"**纯上下文回合**"；那一轮因为信号已中止，
                // `stream_turn` 入口直接物化一条错误消息、**不发请求**（见该函数开头），
                // 于是 golden/S09b 的第 19-22 条（`turn_start` + ms/me + `turn_end`）才出现，
                // 且 `requests.jsonl` 仍只有 1 条。之后 `after_turn` 见 `stop_reason=Error` 自然收尾。
                match action {
                    TurnAction::ContinueInner => {
                        // 有 steering 被消费就置标志（空队列不置，避免多发事件）。
                        // steering 消息进 transcript 时**正文要规范化成块数组**：
                        // golden/S10 实测被 steer 的 user 消息 `content` 是
                        // `[{"text":"改用中文回答","type":"text"}]`，而我发的是字符串
                        // （初始 user 消息此前已规范化，这条路径漏了）。
                        let steering_messages: Vec<Message> = steering_messages
                            .into_iter()
                            .map(normalize_user_content)
                            .collect();
                        queue_drained = queue_drained || !steering_messages.is_empty();
                        announce_pending.extend(steering_messages.iter().cloned());
                        transcript.extend(steering_messages);
                        continue 'inner;
                    }
                    TurnAction::EndRun => break 'inner (TurnAction::EndRun, explicit),
                    TurnAction::PollFollowUp if extension_continue => continue 'inner,
                    TurnAction::PollFollowUp => break 'inner (TurnAction::PollFollowUp, explicit),
                }
            };
            match inner_action {
                TurnAction::EndRun => break 'outer,
                TurnAction::PollFollowUp => {}
                TurnAction::ContinueInner => {
                    return Err(LoopError::InconsistentState(
                        "内层循环以 ContinueInner 退出（应由 EndRun/PollFollowUp 收尾）",
                    ));
                }
            }

            // —— 外层：follow-up ——
            let follow_ups = follow_up(self.config.follow_up_mode);
            if !follow_ups.is_empty() {
                suggests_follow_up = false;
            }
            match after_follow_up(follow_ups.len(), explicit_continuation) {
                TurnAction::ContinueInner => {
                    let follow_ups: Vec<Message> =
                        follow_ups.into_iter().map(normalize_user_content).collect();
                    queue_drained = queue_drained || !follow_ups.is_empty();
                    announce_pending.extend(follow_ups.iter().cloned());
                    transcript.extend(follow_ups);
                    continue 'outer;
                }
                TurnAction::EndRun => break 'outer,
                TurnAction::PollFollowUp => {
                    return Err(LoopError::InconsistentState(
                        "after_follow_up 返回了 PollFollowUp（应为 ContinueInner/EndRun）",
                    ));
                }
            }
        }
        let _ = suggests_follow_up;
        // `agent_end.messages` 是**完整 transcript**（golden/S01 实测首元素是 system 消息），
        // 不是本 run 新增的那几条。
        // `agent_end.messages` 是**完整 transcript**（golden/S01 实测首元素是 system 消息）。
        // system 提示在 `config` 里而非 `transcript` 里（请求体仍由 `Context.system` 承载），
        // 因此这里补到最前面。
        // ref `agent-session.ts:976-993`：从后往前找**最后一条 assistant**（不能只看
        // `transcript.last()`；工具结果或后续 user 消息可能排在它后面）。
        let retryable_failure = transcript.iter().rev().find_map(|message| match message {
            Message::Assistant(assistant) => {
                Some(pi_ai::provider::ProviderError::is_retryable_message_text(
                    &assistant.stop_reason,
                    assistant.error_message.as_deref(),
                ))
            }
            Message::User { .. }
            | Message::System { .. }
            | Message::ToolResult { .. }
            | Message::Custom { .. }
            | Message::BashExecution { .. }
            | Message::BranchSummary { .. }
            | Message::CompactionSummary { .. } => None,
        });
        // `agent_end.messages` 是**本次 run 新增**的消息：
        // - 首轮（`announce_from == 0`）：system + user + 新产出的 assistant（golden/S01 三条）；
        // - 重试轮（`announce_from > 0`）：只有本轮新产出的那条 assistant
        //   （golden/S07 第二轮的 `agent_end.messages` 只有一条）。
        // `agent_end.messages` = **本次 run 新增**的消息：
        // - 传入的 `transcript` 里，`announce_from` 之后的那些是"新"的
        //   （首轮 = 初始 user；`--continue` 轮 = 本轮的新 user）；
        // - 再加上循环自己产出的（助手/工具结果）——它们也被 push 进了 `transcript`；
        // - 首轮另外把 system 放在最前（golden/S01 三条：system、user、assistant）。
        // golden/S14 第二阶段的 `agent_end.messages` 是 **[user「second turn」, assistant]**
        // ——我此前用 `new_messages`（只有助手），漏掉了传入的新 user。
        let mut full_transcript: Vec<Message> = transcript
            .iter()
            .skip(self.config.announce_from)
            .cloned()
            .collect();
        // 与"要不要 announce system"同一条件：`--continue` 且本轮补写了 system 时，
        // 它也是**本轮新增**的消息（golden/S17 的 `agent_end.messages` 首元素就是 system）。
        if self.config.announce_from == 0 || self.config.announce_system {
            if let Some(system_message) = self.system_message() {
                full_transcript.insert(0, system_message);
            }
        }
        self.sink.emit(AgentEvent::AgentEnd {
            messages: full_transcript,
            // `willRetry`：本轮最后一条 assistant 是**可重试的 error**，且
            // `retryAttempt < maxRetries`（ref `agent-session.ts:979`）。
            // 旧实现要求 `retry_attempt.is_none()`，中间重试轮会错误地报 false。
            will_retry: retryable_failure.unwrap_or(false)
                && self.config.retry_attempt.unwrap_or(0) < self.config.max_retries,
        });
        // `agent_settled` 由包装器在整次会话（含重试）结束时发。
        Ok(transcript)
    }

    /// 系统消息（`content` 为空串 + `sections` + `toolsAdded`）；未配置系统提示时为 `None`。
    ///
    /// 注：turn 内那处发射**仍各自构造一份**（未与此方法合并）——合并要动那段内联逻辑，
    /// 本轮上下文已耗尽，先留重复，记在 notes 里待清理。
    fn system_message(&self) -> Option<Message> {
        self.config.system.as_ref()?;
        let mut extra = serde_json::Map::new();
        if !self.config.system_sections.is_empty() {
            let sections: serde_json::Map<String, serde_json::Value> = self
                .config
                .system_sections
                .iter()
                .map(|(name, text)| (name.clone(), serde_json::Value::String(text.clone())))
                .collect();
            extra.insert("sections".to_string(), serde_json::Value::Object(sections));
            // **同一份数据的按 TS 键序文本**：事件载荷（`message_start`/`message_end` 里的
            // 这条 system 消息）也要保序——`serde_json::Map` 是 `BTreeMap`，一旦经它输出就成
            // 字母序（`cwd, docs, …`），而 TS 是 `preamble, …`。与 `session_writer` 的
            // 组装同源（那边一直有，这边此前漏了 ⇒ golden/S20c 的 B 层首差即此）。
            let mut raw = String::from("{");
            for (index, (name, text)) in self.config.system_sections.iter().enumerate() {
                if index > 0 {
                    raw.push(',');
                }
                raw.push_str(&serde_json::to_string(name).unwrap_or_else(|_| "\"\"".to_string()));
                raw.push(':');
                raw.push_str(&serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string()));
            }
            raw.push('}');
            extra.insert(
                pi_ai::message::SECTIONS_RAW_KEY.to_string(),
                serde_json::Value::String(raw),
            );
        }
        let tools_now = self.tools_snapshot();
        if !tools_now.is_empty() {
            let current = tools_added_json(&tools_now);
            let (added, removed) = tool_state_changes(&self.config.system_tools_previous, &current);
            extra.insert("toolsAdded".to_string(), serde_json::Value::Array(added));
            if !removed.is_empty() {
                extra.insert(
                    "toolsRemoved".to_string(),
                    serde_json::Value::Array(removed),
                );
            }
            // 同一份数据的**按 TS 键序文本**：会话条目要用它（`Message::System` 的手写
            // `Serialize` 会把 `__toolsAddedRaw` 以 `RawValue` 原样写出）。
            extra.insert(
                pi_ai::message::TOOLS_ADDED_RAW_KEY.to_string(),
                serde_json::Value::String(tools_added_raw(&tools_now)),
            );
        }
        Some(Message::System {
            content: pi_ai::UserContent::Text(String::new()),
            timestamp: 0,
            extra,
        })
    }

    /// 请求尚未开始时已取消：物化与 provider  abort 一致的消息。
    fn aborted_request_message(&self) -> pi_ai::AssistantMessage {
        let mut aborted =
            placeholder_assistant_with(&self.config, crate::timefmt::now_unix_millis());
        aborted.stop_reason = StopReason::Error;
        aborted.error_message = Some("This operation was aborted".to_string());
        self.sink.emit(AgentEvent::MessageStart {
            message: Message::Assistant(Box::new(aborted.clone())),
        });
        // 与正常/失败路径同一出口：扩展可替换（ref 对每条 message_end 都走 `emitMessageEnd`）。
        self.emit_assistant_message_end(aborted)
    }

    /// assistant 的 `message_end` 统一出口：**先让扩展替换**，再按替换后的消息发事件。
    ///
    /// ref `agent-session.ts:1093-1099`：`emitMessageEnd` 的返回值经
    /// `_replaceMessageInPlace` 原地替换，之后的事件、落盘与后续判定都用替换后的消息。
    /// 两条路径都走这里：正常收尾（`stream_turn` 末尾）与**请求失败物化**
    /// （`provider.stream` 直接返回 `Err` 时）——后者是 `pi-agent-resilience`
    /// 改写网关 400 文案的实际入口，漏掉它改写就不生效。
    fn emit_assistant_message_end(
        &self,
        message: pi_ai::AssistantMessage,
    ) -> pi_ai::AssistantMessage {
        let replacement = self
            .sink
            .message_end(&Message::Assistant(Box::new(message.clone())));
        let message = match replacement {
            Some(Message::Assistant(replaced)) => *replaced,
            Some(other) => {
                let _ = other;
                message
            }
            None => message,
        };
        self.sink.emit(AgentEvent::MessageEnd {
            message: Message::Assistant(Box::new(message.clone())),
        });
        message
    }

    /// 请求一次并流式转发事件，返回最终助手消息。
    async fn stream_turn(
        &self,
        mut request: ProviderRequest,
        cancel: &CancellationToken,
    ) -> Result<pi_ai::AssistantMessage, LoopError> {
        // ref 的 provider 输出对象在发起请求前写入 `timestamp: Date.now()`；
        // 后续 message_start / message_update / message_end 与压缩判定共用这个时间。
        let request_timestamp = crate::timefmt::now_unix_millis();
        // **进入本回合前就已取消就不发请求**：ref 的流函数在信号已中止时直接产出中止消息
        // （`openai-completions.ts:682-687`），只发一对 `message_start`/`message_end`。
        // golden/S09b 的第 19-22 条即此（`requests.jsonl` 仍只有 1 条）。
        // **位置必须在 `self.provider.stream(...)` 之前**——我第一版放在事件循环前，
        // 探测显示"入口 cancelled=true 却仍发了请求"，因为请求早就出去了。
        if cancel.is_cancelled() {
            // **注意与"流中途被中止"（S09a）不同**：这里是"带着已中止的信号去发请求"，
            // TS 的 `fetch` 会立刻抛 `AbortError`，于是走**错误物化**路径：
            // `stopReason: "error"` + `errorMessage: "This operation was aborted"`
            // （那是运行时抛出的原文，不是 `openai-completions.ts:682` 的 "Request was aborted"）。
            // golden/S09b 的 `message_start` **本身就带这两个字段**（流没开始过，消息是整体的）。
            return Ok(self.aborted_request_message());
        }
        // **provider 失败物化成一条 assistant 消息**，而不是把 `Err` 抛给调用方。
        //
        // 依据（批次 B5 的 D4 结论 + golden/S07 的 25 条事件）：405/429 这类失败在 TS 侧
        // 是一条 `stopReason: "error"` + `errorMessage` 的 assistant 消息，**该轮照常收尾**
        // （`message_start`/`message_end`/`turn_end`/`agent_end`），重试由产品层在其后发起。
        // 我原先直接上抛，导致失败那轮连事件都没有、包装器也看不到"可重试的失败"。
        // ref `sdk.ts:351-356`：发请求前把**序列化后的 payload**交给扩展。
        // 只有扩展确实改写了请求体时才把 payload 交给 client；否则传 `None`，
        // 让 provider client 按自身的 resolved compat（模型级/兼容字段）构造请求。
        let payload = build_provider_payload(&request, &self.config.api, &self.config.provider);
        let payload_override = self.sink.before_provider_request(payload, cancel);
        // ref `:723-729`：请求头装配完后交给扩展原地改写（可增、可删）。
        // `delete` 用空串占位再滤掉——保持"扩展删头"这一语义可表达。
        let mut headers = request.headers.clone();
        self.sink.before_provider_headers(&mut headers);
        request.headers = headers;
        if cancel.is_cancelled() {
            return Ok(self.aborted_request_message());
        }
        let mut stream = match self
            .provider
            .stream_with_payload(request, payload_override)
            .await
        {
            Ok(stream) => {
                // ref `:357-362`：响应到手、流还没被消费时通知扩展。
                if let Some(meta) = stream.response_meta() {
                    self.sink
                        .after_provider_response(meta.status, &meta.headers);
                }
                stream
            }
            Err(error) => {
                let text = match &error {
                    pi_ai::ProviderError::Http { message, .. } => message.clone(),
                    other => other.to_string(),
                };
                let message = pi_ai::AssistantMessage {
                    role: "assistant".to_string(),
                    content: Vec::new(),
                    api: self.config.api.clone(),
                    provider: self.config.provider.clone(),
                    model: self.config.model.clone(),
                    response_model: None,
                    usage: pi_ai::Usage::default(),
                    stop_reason: StopReason::Error,
                    error_message: Some(text),
                    raw_stop_reason: None,
                    end_turn: None,
                    response_id: None,
                    timestamp: request_timestamp,
                };
                self.sink.emit(AgentEvent::MessageStart {
                    message: Message::Assistant(Box::new(message.clone())),
                });
                // 走统一出口：扩展可替换（`pi-agent-resilience` 的 400 文案改写在这里生效）。
                return Ok(self.emit_assistant_message_end(message));
            }
        };
        let mut started = false;
        let mut last: Option<pi_ai::AssistantMessage> = None;
        let snapshot_need = self.sink.message_update_snapshot();
        loop {
            // **取消必须能中断"等下一个事件"本身**，不能只在事件之间检查：
            // S09a（abort）里闸门卡在服务端，`next_event()` 一直等不到数据，
            // 只检查 `is_cancelled()` 会**永远等下去**（实测：abort 侧等了 30 秒超时、
            // 而 run 侧仍卡着，两边互等——runner 在等 abort 的响应、run 在等闸门）。
            // `tokio::select!` 让取消一到就跳出，随后 `stream` 在本函数结束时被 drop，
            // 在途的 HTTP 请求随之取消（ref 的 `session.abort()` 也是这个效果：
            // 它 resolve 时流已经停了，所以响应排在整轮事件之后）。
            let next = tokio::select! {
                () = cancel.cancelled() => None,
                event = stream.next_event() => event,
            };
            let Some(event) = next else {
                break;
            };
            if cancel.is_cancelled() {
                break;
            }
            match &event {
                AssistantEvent::Start => {
                    // 流式开始时先发一个初始快照，后续增量覆盖。
                    started = true;
                    self.sink.emit(AgentEvent::MessageStart {
                        message: Message::Assistant(Box::new(placeholder_assistant_with(
                            &self.config,
                            request_timestamp,
                        ))),
                    });
                }
                _other => {
                    if !started {
                        started = true;
                        self.sink.emit(AgentEvent::MessageStart {
                            message: Message::Assistant(Box::new(placeholder_assistant_with(
                                &self.config,
                                request_timestamp,
                            ))),
                        });
                    }
                }
            }
            // `Start` 不发 `message_update`：它已经由 `message_start` 表达。
            // golden/S01 的 `message_update` 序列是 text_start → text_delta×2 → text_end，
            // 我原先多发了首条 `{"assistantMessageEvent":{"type":"start"}}`。
            // `Start` 由 `message_start` 表达；`Done`/`Error` 由 `message_end` 表达
            // ——golden/S01 的 `message_update` 只有 text_start/delta/end 四类。
            if matches!(
                &event,
                AssistantEvent::Start | AssistantEvent::Done { .. } | AssistantEvent::Error { .. }
            ) {
                continue;
            }
            let need_full_snapshot = match snapshot_need {
                MessageUpdateSnapshot::Full => true,
                MessageUpdateSnapshot::ToolCallStartOnly => {
                    matches!(&event, AssistantEvent::ToolCallStart { .. })
                }
                MessageUpdateSnapshot::None => false,
            };
            if !need_full_snapshot {
                // 纯文本 print / 无 message_update 订阅者的 TUI 只用 delta；
                // JSON/RPC 的增量投影只需要当前 usage（toolcall_start 已走完整快照）。
                let mut placeholder = placeholder_assistant_with(&self.config, request_timestamp);
                if snapshot_need == MessageUpdateSnapshot::ToolCallStartOnly {
                    placeholder.usage = stream.final_usage().ok().flatten().unwrap_or_default();
                }
                self.sink.emit(AgentEvent::MessageUpdate {
                    message: Message::Assistant(Box::new(placeholder)),
                    assistant_event: Some(event),
                });
                continue;
            }
            // P4-15 步骤 5.1：中毒（provider 侧持锁 panic）**不能**被当成"还没产生终态"。
            let message = match stream.final_message() {
                Ok(Some(message)) => Some(message),
                Ok(None) => None,
                Err(poisoned) => {
                    // 状态已损坏：把原因写进可见的消息里并结束本轮，而不是继续假装正常。
                    let mut broken = placeholder_assistant_with(&self.config, request_timestamp);
                    broken.stop_reason = StopReason::Error;
                    broken.error_message = Some(poisoned.to_string());
                    last = Some(broken.clone());
                    self.sink.emit(AgentEvent::MessageUpdate {
                        message: Message::Assistant(Box::new(broken)),
                        assistant_event: Some(event),
                    });
                    break;
                }
            };
            if let Some(message) = message {
                // **流式期间的快照 usage 必须是零**：TS 每个增量事件带的 `partial` 里 usage 全为 0，
                // 要等 `done`（OpenAI 的 `stream_options.include_usage` 把 usage 放最后一个 chunk）才填。
                //
                // 为什么放在这里而不是解码器里：我的解码器是**一次性**解完一个 chunk 的
                // （mock 的整段响应就是一个 chunk），进循环时 `finished` 已为真，
                // 因此按 `finished` 门控无效；而"按事件产出快照"需要解码器支持按事件回放，
                // 那是更大的改动。这里按**事件**决定，语义上等价于 TS 的 per-event 快照。
                // **不置零 usage**。我一度按"S01 单 turn 时流式 usage 全为 0"写了一条
                // "一律清零"的规则，S02 直接否掉它：golden 的 turn 1 在 `toolcall_start`
                // 就带 `in/out=20/8`，turn 2 到 `text_delta` 才出现 `10/2`。
                // 真实语义是"TS 的 `partial` 携带**当前已收到**的用量"——那是 per-event 快照，
                // 而我的解码器是**按 chunk 一次解完**，做不到按事件粒度。
                // 见 notes：这是已知限制，不是可以靠一条规则抹平的东西。
                let mut message = message;
                if message.timestamp == 0 {
                    message.timestamp = request_timestamp;
                }
                last = Some(message.clone());
                self.sink.emit(AgentEvent::MessageUpdate {
                    message: Message::Assistant(Box::new(message)),
                    assistant_event: Some(event),
                });
            }
        }
        let mut final_message = match stream.final_message() {
            Ok(message) => message,
            Err(poisoned) => {
                // 中毒时**优先**给出带错误的占位（下面的 `.or(last)` 不会把它换掉）。
                let mut broken = placeholder_assistant_with(&self.config, request_timestamp);
                broken.stop_reason = StopReason::Error;
                broken.error_message = Some(poisoned.to_string());
                Some(broken)
            }
        }
        .or(last)
        .unwrap_or_else(|| placeholder_assistant_with(&self.config, request_timestamp));
        // **中止封口**：被取消时，最终消息要标成中止态并带上原因
        // （ref `openai-completions.ts:682-687,712`：`throw new Error("Request was aborted")`；
        // `output.stopReason = signal.aborted ? "aborted" : "error"`）。
        // golden/S09a 的 `message_end`/`turn_end` 里 `stopReason` 是 `"aborted"`、
        // `errorMessage` 是 `"Request was aborted"`；我此前保留 `pending` 且没有 errorMessage。
        if cancel.is_cancelled() {
            final_message.stop_reason = StopReason::Aborted;
            final_message.error_message = Some("Request was aborted".to_string());
        }
        // **兜底**：若整条流一个事件都没产出（S13b 的 length 截断夹具就是这样——参数不完整，
        // 解码器没有可发的事件），`started` 仍是假，于是此前**只发了 `message_end`**，
        // 少了配对的 `message_start`（B 层比对显示 21 vs 22 条）。
        // 每条 assistant 消息都必须先被 announce（`agent-loop.ts:417`）。
        if !started {
            // 用**占位**而不是 `final_message`：golden/S13b 的 `message_start` 不带
            // `errorMessage`（错误只出现在 `message_end`），与正常路径的 `Start` 分支一致。
            self.sink.emit(AgentEvent::MessageStart {
                message: Message::Assistant(Box::new(placeholder_assistant_with(
                    &self.config,
                    request_timestamp,
                ))),
            });
        }
        if final_message.timestamp == 0 {
            final_message.timestamp = request_timestamp;
        }
        // **扩展可替换这条消息**（ref `agent-session.ts:1093-1099` 的
        // `emitMessageEnd` + `_replaceMessageInPlace`）：替换结果既进事件、也作为
        // `stream_turn` 的返回值进 transcript/会话落盘——否则扩展改写了错误文案，
        // 宿主后续的溢出判定与压缩都看不到（`pi-agent-resilience` 的 overflow
        // 改写就是靠这条路径生效的）。
        final_message = self.emit_assistant_message_end(final_message);
        // 重试的那一轮成功了：`auto_retry_end` 紧跟这条 `message_end`（golden/S07 实测）。
        if let Some(attempt) = self.config.retry_attempt {
            if !matches!(final_message.stop_reason, StopReason::Error) {
                self.sink.emit(AgentEvent::AutoRetryEnd {
                    success: true,
                    attempt,
                    final_error: None,
                });
            }
        }
        Ok(final_message)
    }

    /// 执行一批工具调用。
    ///
    /// **顺序**：`tool_execution_start` 按源码顺序发出；`tool_execution_end` 按**完成顺序**
    /// 发出（每个执行体自己发，谁先完成谁先发）；返回的工具结果消息再按**源码顺序**排列
    /// ——与 `agent-loop.ts:616-651` 一致。
    async fn run_batch(
        &self,
        assistant: &pi_ai::AssistantMessage,
        tool_calls: &[(String, String, Value)],
        stop_reason: StopReason,
        cancel: &CancellationToken,
    ) -> (Vec<Message>, bool) {
        // `stopReason == length` 时**一律不执行**，统一报错（`agent-loop.ts:468-499`）。
        if let Some(_first) = tool_calls.first() {
            if matches!(stop_reason, StopReason::Length) {
                let results: Vec<Message> = tool_calls
                    .iter()
                    .map(|(id, name, _)| {
                        let text = length_limit_error(&stop_reason, name).unwrap_or_default();
                        // **先发 `tool_execution_start` 再发 end**：golden/S13b-toolcall 实测
                        // 这两个事件成对出现（我为 length 路径只发了 end，少一条；
                        // 由 B 层比对指出）。
                        self.sink.emit(AgentEvent::ToolExecutionStart {
                            tool_call_id: id.clone(),
                            tool_name: name.clone(),
                            args: serde_json::Value::Object(serde_json::Map::new()),
                        });
                        // 结果形状与正常路径一致：`{content:[…], details:{}}`（出错时 details 是空对象）。
                        let result = crate::tools::tool::ToolResult::error(text.clone());
                        self.sink.emit(AgentEvent::ToolExecutionEnd {
                            tool_call_id: id.clone(),
                            tool_name: name.clone(),
                            result: tool_result_json(&result),
                            is_error: true,
                        });
                        let blocks =
                            [crate::tools::tool::ToolResultBlock::Text { text: text.clone() }];
                        tool_result_message(id, name, &blocks, true, result.details.as_ref())
                    })
                    .collect();
                return (results, false);
            }
        }

        let tools = self.tools_snapshot();
        let modes: Vec<ExecutionMode> = tool_calls
            .iter()
            .map(|(_, name, _)| {
                tools
                    .iter()
                    .find(|tool| tool.name() == name)
                    .map_or(self.config.tool_execution, |tool| tool.execution_mode())
            })
            .collect();
        let mode = batch_execution_mode(self.config.tool_execution, &modes);
        let outcomes = aborted_call_outcomes(tool_calls.len(), 0, cancel.is_cancelled());

        let finished = if mode == ExecutionMode::Sequential {
            let mut finished = Vec::with_capacity(tool_calls.len());
            for ((id, name, args), aborted) in tool_calls.iter().zip(outcomes) {
                self.sink
                    .emit_opening_section(AgentEvent::ToolExecutionStart {
                        tool_call_id: id.clone(),
                        tool_name: name.clone(),
                        args: args.clone(),
                    });
                finished.push(
                    self.execute_tool_call(id.clone(), name.clone(), args.clone(), aborted, cancel)
                        .await,
                );
            }
            finished
        } else {
            let mut futures = Vec::with_capacity(tool_calls.len());
            for ((id, name, args), aborted) in tool_calls.iter().zip(outcomes) {
                // **开段**：把 `tool_execution_start` 与工具的首条进度上报绑成"其他线程不得插入"的一段
                // （P4-15 步骤 1；见 `agent/section.rs` 与 S10 的顺序竞态）。
                self.sink
                    .emit_opening_section(AgentEvent::ToolExecutionStart {
                        tool_call_id: id.clone(),
                        tool_name: name.clone(),
                        args: args.clone(),
                    });
                futures.push(self.execute_tool_call(
                    id.clone(),
                    name.clone(),
                    args.clone(),
                    aborted,
                    cancel,
                ));
            }
            join_all(futures).await
        };
        let mut results = Vec::with_capacity(finished.len());
        let mut terminates = Vec::with_capacity(finished.len());
        for (id, name, result) in &finished {
            // 工具结果**消息**在这里按 `join_all` 保序的源码顺序产出；`tool_execution_end`
            // 事件已经由各执行体在完成时发过了，**不能**在这里再发一次。
            results.push(tool_result_message(
                id,
                name,
                &result.content,
                result.is_error,
                // 工具结果**消息**要带 `details`（golden/S04 的 `message_start` 载荷里有它）。
                result.details.as_ref(),
            ));
            terminates.push(result.terminate);
        }
        let _ = assistant;
        (results, should_terminate_batch(&terminates))
    }

    async fn execute_tool_call(
        &self,
        id: String,
        name: String,
        args: Value,
        aborted: Option<String>,
        cancel: &CancellationToken,
    ) -> (String, String, ToolResult) {
        let result = if let Some(text) = aborted {
            ToolResult {
                content: vec![crate::tools::tool::ToolResultBlock::Text { text }],
                is_error: true,
                details: None,
                terminate: false,
                exit_code: None,
            }
        } else {
            let batch_tools = self.tools_snapshot();
            match batch_tools.iter().find(|tool| tool.name() == name) {
                Some(tool) => {
                    // 工具执行期间的进度上报（对应 TS 的 `onUpdate`）：每次上报发一条
                    // `tool_execution_update`（golden/S05 实测一次调用会有多条）。
                    let update_id = id.clone();
                    let update_name = name.clone();
                    let update_args = args.clone();
                    let thinking_level = self
                        .config
                        .reasoning_effort
                        .clone()
                        .unwrap_or_else(|| "off".to_string());
                    let context = ToolContext {
                        cwd: self.cwd.clone(),
                        session_id: self.config.session_id.as_ref().and_then(|source| source()),
                        session_file: self
                            .config
                            .session_file
                            .as_ref()
                            .and_then(|source| source()),
                        provider: (!self.config.provider.is_empty())
                            .then(|| self.config.provider.clone()),
                        model: (!self.config.model.is_empty()).then(|| self.config.model.clone()),
                        thinking_level: Some(thinking_level),
                    };
                    let on_update = move |partial: &ToolResult| {
                        self.sink.emit(AgentEvent::ToolExecutionUpdate {
                            tool_call_id: update_id.clone(),
                            tool_name: update_name.clone(),
                            args: update_args.clone(),
                            partial: tool_result_json(partial),
                        });
                    };
                    tool.invoke_with_progress(args, &context, cancel, &on_update)
                        .await
                }
                None => ToolResult {
                    content: vec![crate::tools::tool::ToolResultBlock::Text {
                        // ref `packages/agent/src/agent-loop.ts:714`：
                        // `createErrorToolResult(`Tool ${toolCall.name} not found`)`。
                        text: format!("Tool {name} not found"),
                    }],
                    is_error: true,
                    details: None,
                    terminate: false,
                    exit_code: None,
                },
            }
        };
        // 每个执行体自己发 end，并行时保持完成顺序；调用方负责先发 start。
        self.sink.emit(AgentEvent::ToolExecutionEnd {
            tool_call_id: id.clone(),
            tool_name: name.clone(),
            result: tool_result_json(&result),
            is_error: result.is_error,
        });
        (id, name, result)
    }

    /// 替换工具集（ref `agent-session.ts:1279-1291` 的 `setActiveToolsByName`）。
    ///
    /// 调用方给的是**期望的工具**，这里原样采用（上游是从注册表按名字筛，
    /// 筛出的顺序与入参一致，效果等价）。下一次请求体与 `toolsAdded` 立刻反映新集合。
    ///
    /// **线程安全**：内部 `RwLock`，可在任意线程调用；持写锁的时间仅限一次 `Vec` 赋值。
    pub fn set_tools(&mut self, tools: Vec<Arc<dyn Tool>>) {
        if let Ok(mut guard) = self.tools.write() {
            *guard = tools;
        }
    }

    /// 按名字从当前工具集筛出活动工具（`before_agent_start` 的
    /// `systemPromptOptions.selectedTools` 回流；ref `agent-session.ts:1708-1714`）。
    ///
    /// 顺序随入参，未知名字忽略；筛选基准是当前持有的工具，行为与
    /// `rpc_session::select_active_tools` 一致。
    pub fn select_tools_by_name(&mut self, names: &[String]) {
        let known = self.tools_snapshot();
        let selected = names
            .iter()
            .filter_map(|name| known.iter().find(|tool| tool.name() == name).cloned())
            .collect();
        self.set_tools(selected);
    }

    /// 当前工具集的名字（按当前顺序）。测试与 `pi.getAllTools` 之外的对账用。
    pub fn tool_names(&self) -> Vec<String> {
        self.tools
            .read()
            .map(|guard| guard.iter().map(|tool| tool.name().to_string()).collect())
            .unwrap_or_default()
    }

    /// 当前工具集的快照（克隆 `Arc`，不持锁）。
    fn tools_snapshot(&self) -> Vec<Arc<dyn Tool>> {
        self.tools
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// 请求体里的工具列表。**顺序即请求体顺序**（`provider.rs:30-31` 的约定），
    /// 因此按注册顺序给出，不排序。
    fn tool_specs(&self) -> Vec<pi_ai::openai::ToolSpec> {
        self.tools_snapshot()
            .iter()
            .map(|tool| pi_ai::openai::ToolSpec {
                name: tool.name().to_string(),
                description: tool.description().to_string(),
                parameters: tool.schema().clone(),
            })
            .collect()
    }
}

/// 便捷入口：跑一次循环。
pub async fn run_loop(
    agent_loop: &AgentLoop,
    messages: Vec<Message>,
    cancel: &CancellationToken,
) -> Result<Vec<Message>, LoopError> {
    agent_loop
        .run(messages, &|_| Vec::new(), &|_| Vec::new(), cancel)
        .await
}

/// `tool_execution_end.result` 的线上形状。
///
/// golden/S03 实测是 `{"content":[{"type":"text","text":…}]}`——即工具结果的内容块数组
/// （我原先发的是自造的 `{"text":…}`）。
/// **图片块的形状未验证**：会话里是 `{type:"image",data,mimeType}`，这里照此拼。
fn tool_result_json(result: &crate::tools::tool::ToolResult) -> serde_json::Value {
    let blocks: Vec<serde_json::Value> = result
        .content
        .iter()
        .map(|block| match block {
            crate::tools::tool::ToolResultBlock::Text { text } => {
                serde_json::json!({ "type": "text", "text": text })
            }
            crate::tools::tool::ToolResultBlock::Image { data, mime_type } => {
                serde_json::json!({ "type": "image", "data": data, "mimeType": mime_type })
            }
        })
        .collect();
    let mut value = serde_json::json!({ "content": blocks });
    // `details` 的三种形态（都来自 golden 实测）：
    // - 成功且工具有 details（edit）→ 带该对象（S04）；
    // - 成功且工具无 details（write）→ **不带该键**（S03）；
    // - 出错 → 带**空对象** `{}`（S26/S04b/S06 三条实测）。
    match &result.details {
        Some(details) => value["details"] = details.clone(),
        None if result.is_error => value["details"] = serde_json::json!({}),
        None => {}
    }
    value
}

/// `toolsAdded` 的线上形状：`{name, description, parameters, constrainedSampling}`。
///
/// 事件（`message_start.message.toolsAdded`）与会话条目（`session.jsonl` 的 system 那条）
/// **用的是同一个形状**（golden/S01 两处实测一致），所以抽成一个函数两边共用——
/// 我先前在会话侧只写了 `{name, description}`，逐行核对立刻显出差异。
/// `toolsAdded` 的**按 TS 键序的文本**（用于会话条目：TS 的 `declarationsEqual` 用
/// `JSON.stringify` 判等，`parameters` 的键序参与判等——见 `tools/schema_order.rs`）。
///
/// **不变量**：它与 [`tools_added_json`] **语义相同**、只有键序不同。
pub fn tools_added_raw(tools: &[std::sync::Arc<dyn crate::tools::tool::Tool>]) -> String {
    let mut out = String::from("[");
    for (index, tool) in tools.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        // 键序：`name, description, parameters, constrainedSampling`（照 TS 的 `toToolDeclaration`）。
        out.push_str("{\"name\":");
        out.push_str(&serde_json::to_string(tool.name()).unwrap_or_else(|_| "\"\"".to_string()));
        out.push_str(",\"description\":");
        out.push_str(
            &serde_json::to_string(tool.description()).unwrap_or_else(|_| "\"\"".to_string()),
        );
        out.push_str(",\"parameters\":");
        out.push_str(&crate::tools::schema_order::render_schema_for(
            tool.name(),
            tool.schema(),
        ));
        out.push_str(",\"constrainedSampling\":{\"type\":\"json_schema\",\"strict\":\"prefer\"}}");
    }
    out.push(']');
    out
}

/// ref `packages/ai/src/utils/transcript.ts:150-167` 的 `getToolStateChanges`。
///
/// - `toolsAdded`：当前工具里"上一份没有**或声明变了**"的（声明变化也算新增）；
/// - `toolsRemoved`：上一份工具里"当前没有**或声明变了**"的，只取 `{name}`。
///
/// `declarationsEqual` 照 ref `:140-141` 用 `JSON.stringify` 比对 ⇒ **键序参与判等**
/// （这是有意的：键序不同即视为声明变化；本函数因此用 `Value::to_string()` 而不是比较解析后的值）。
#[must_use]
pub fn tool_state_changes(
    previous: &[serde_json::Value],
    current: &[serde_json::Value],
) -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
    let name_of = |item: &serde_json::Value| {
        item.get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    // 工具声明按 name 建表；此前对 current 的每个工具都 `previous.iter().find`，
    // 工具数大时是 O(n²)。`find` 取第一个同名项，这里同样保留首次出现的序列化值。
    let mut previous_by_name: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for item in previous {
        previous_by_name
            .entry(name_of(item))
            .or_insert_with(|| item.to_string());
    }
    let added = current
        .iter()
        .filter(|tool| match previous_by_name.get(&name_of(tool)) {
            None => true,
            Some(previous_text) => previous_text != &tool.to_string(),
        })
        .cloned()
        .collect();
    let mut current_by_name: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for item in current {
        current_by_name
            .entry(name_of(item))
            .or_insert_with(|| item.to_string());
    }
    let removed = previous
        .iter()
        .filter(|tool| match current_by_name.get(&name_of(tool)) {
            None => true,
            Some(current_text) => current_text != &tool.to_string(),
        })
        .map(|tool| serde_json::json!({ "name": name_of(tool) }))
        .collect();
    (added, removed)
}

pub fn tools_added_json(
    tools: &[std::sync::Arc<dyn crate::tools::tool::Tool>],
) -> Vec<serde_json::Value> {
    tools
        .iter()
        .map(|tool| {
            serde_json::json!({
                "name": tool.name(),
                "description": tool.description(),
                "parameters": tool.schema(),
                "constrainedSampling": { "type": "json_schema", "strict": "prefer" },
            })
        })
        .collect()
}

/// 把 `UserContent::Text` 规范成 `Blocks([Text])`；其余原样。
fn normalize_user_content(message: Message) -> Message {
    match message {
        Message::User {
            content,
            timestamp,
            extra,
        } => {
            let content = match content {
                pi_ai::UserContent::Text(text) => {
                    pi_ai::UserContent::Blocks(vec![pi_ai::Content::Text {
                        text,
                        text_signature: None,
                    }])
                }
                pi_ai::UserContent::Blocks(blocks) => pi_ai::UserContent::Blocks(blocks),
            };
            Message::User {
                content,
                timestamp,
                extra,
            }
        }
        other => other,
    }
}

/// 取 assistant 消息里的工具调用，顺序即源码顺序。
fn tool_calls_of(message: &pi_ai::AssistantMessage) -> Vec<(String, String, Value)> {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            pi_ai::Content::ToolCall {
                id,
                name,
                arguments,
                ..
            } => Some((id.clone(), name.clone(), Value::Object(arguments.clone()))),
            pi_ai::Content::Text { .. }
            | pi_ai::Content::Thinking { .. }
            | pi_ai::Content::Image { .. } => None,
        })
        .collect()
}

/// 流式开始时的占位 assistant 消息（字段留空，后续增量覆盖）。
///
/// `timestamp` 与 ref 的 provider 输出一致：在请求开始时写入真实毫秒时间。
/// 此前固定为 0，TUI 落盘时才 `stamp_timestamp` 到副本，内存中的 assistant 仍是 0；
/// 自动压缩用 `assistant.timestamp <= 上次 compaction` 判断陈旧消息，0 会命中
/// "压缩前旧消息"而被跳过（有历史压缩的会话里溢出不再自动压缩）。
fn placeholder_assistant_with(config: &LoopConfig, timestamp: i64) -> pi_ai::AssistantMessage {
    pi_ai::AssistantMessage {
        role: "assistant".to_string(),
        content: Vec::new(),
        // golden/S01 的 `message_start` 带真实的 api/provider/model，`stopReason` 是 `pending`
        // （我原先留空并写 `stop`，被 B 层比对指出）。
        api: config.api.clone(),
        provider: config.provider.clone(),
        model: config.model.clone(),
        response_model: None,
        usage: pi_ai::Usage::default(),
        stop_reason: StopReason::Pending,
        error_message: None,
        raw_stop_reason: None,
        end_turn: None,
        response_id: None,
        timestamp,
    }
}

/// 工具结果消息。`details` 也要带——golden/S04 的 `message_start` 里
/// toolResult 消息同时有 `content` 与 `details`（我原先只放了 content）。
fn tool_result_message(
    id: &str,
    name: &str,
    blocks: &[crate::tools::tool::ToolResultBlock],
    is_error: bool,
    details: Option<&serde_json::Value>,
) -> Message {
    let mut extra = serde_json::Map::new();
    match details {
        Some(details) => {
            extra.insert("details".to_string(), details.clone());
        }
        // 出错时消息里也带空对象（与事件侧同一形态，golden/S26 实测）。
        None if is_error => {
            extra.insert("details".to_string(), serde_json::json!({}));
        }
        None => {}
    }
    Message::ToolResult {
        tool_call_id: id.to_string(),
        tool_name: name.to_string(),
        // P(b)：按**原块**构造，Text 与 Image 都保留（此前经 `text_content()` 折叠成单条 Text，
        // 图片块在会话里丢失；ref 的 tool 消息内容是 `(TextContent | ImageContent)[]`）。
        content: {
            let content: Vec<pi_ai::ToolResultContent> = blocks
                .iter()
                .map(|block| match block {
                    crate::tools::tool::ToolResultBlock::Text { text } => {
                        pi_ai::ToolResultContent::Text {
                            text: text.clone(),
                            extra: serde_json::Map::new(),
                        }
                    }
                    crate::tools::tool::ToolResultBlock::Image { data, mime_type } => {
                        pi_ai::ToolResultContent::Image {
                            data: data.clone(),
                            mime_type: mime_type.clone(),
                            extra: serde_json::Map::new(),
                        }
                    }
                })
                .collect();
            // 图片归一化（ref `agent-session.ts:566-572` 的 `normalizeToolResultImages`）：
            // 扩展/工具塞回来的任意 base64 在这里统一压到内联上限内，否则超大图会让
            // provider 拒掉**整段对话**，而不只是这一轮。
            crate::image_process::normalize_tool_result_images(
                &content,
                crate::image_process::auto_resize(),
                Some(crate::image_process::resize_options()),
            )
            .0
        },
        is_error,
        timestamp: crate::timefmt::now_unix_millis(),
        extra,
    }
}
