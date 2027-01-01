//! print 模式的输出与退出码（`modes/print-mode.ts:143-161`、`main.ts:976-979`）。
//!
//! **纯函数在此**：`text_output` 与 `exit_code_for` 不碰 I/O，便于单测；
//! 真正跑循环的 `run_print` 只做编排。

use std::path::PathBuf;
use std::sync::Arc;

use pi_ai::message::Message;
use pi_ai::{Provider, StopReason};
use pi_core::agent::{AgentEvent, AgentLoop, EventSink, LoopConfig};

/// 输出子模式。〔main.ts:124-126〕
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintOutput {
    Text,
    Json,
}

/// `settings.images.blockImages`（默认 false）。print 路径没有把 `Settings` 一路传进来，
/// 这里按 agent 目录读一次——该开关只在构造 `LoopConfig` 时用一次。
fn block_images_setting() -> bool {
    let agent_dir = default_agent_dir();
    std::fs::read_to_string(agent_dir.join("settings.json"))
        .ok()
        .and_then(|text| crate::settings::parse(&text).ok())
        .and_then(|settings| settings.images)
        .and_then(|images| images.block_images)
        .unwrap_or(false)
}

/// text 模式的正文：只取 assistant 消息里 `type === "text"` 的块，**逐块加换行**。
/// 〔print-mode.ts:149-153〕
pub fn text_output(messages: &[Message]) -> String {
    // ref `print-mode.ts:140-154`：只输出 state.messages 最后一条 assistant 的 text 块。
    let mut out = String::new();
    if let Some(Message::Assistant(assistant)) = messages.last() {
        for block in &assistant.content {
            if let pi_ai::Content::Text { text, .. } = block {
                out.push_str(text);
                out.push('\n');
            }
        }
    }
    out
}

/// 退出码：只有**最后一条消息**是 assistant 且 `stopReason` 为 `error`/`aborted` 时才置 1。
///
/// 返回 `(退出码, 要写到 stderr 的行)`。stderr 行是 `errorMessage`，缺省时是
/// `Request ${stopReason}`。〔print-mode.ts:143-158〕
pub fn exit_code_for(messages: &[Message]) -> (u8, Vec<String>) {
    let Some(Message::Assistant(assistant)) = messages.last() else {
        return (0, Vec::new());
    };
    match assistant.stop_reason {
        StopReason::Error => {
            let text = assistant
                .error_message
                .clone()
                .unwrap_or_else(|| String::from("Request error"));
            (1, vec![text])
        }
        StopReason::Aborted => {
            let text = assistant
                .error_message
                .clone()
                .unwrap_or_else(|| String::from("Request aborted"));
            (1, vec![text])
        }
        // 正常结束、工具调用中、长度截断都不置错误码；`Pending`/`Deferred` 是流中途的
        // 占位状态（`types.ts` 的 `StopReason` 成员），按"没有错误"处理。
        StopReason::Stop
        | StopReason::ToolUse
        | StopReason::Length
        | StopReason::Pending
        | StopReason::Deferred => (0, Vec::new()),
    }
}

/// 按命令行开关准备工具集。〔args.ts:141-156 的开关语义〕
/// 配置目录（`PI_CODING_AGENT_DIR` → `$HOME/.pi/agent`）：与 `runtime::resolve_paths` 同口径。
fn default_agent_dir() -> std::path::PathBuf {
    let env = |key: &str| std::env::var(key).ok();
    let home = crate::runtime::home_from(&env);
    let paths = crate::runtime::resolve_paths(&env, &home, None, std::path::Path::new("."));
    paths.agent_dir
}

/// 按命令行开关准备工具集（内置 + 扩展）。
///
/// P9-1-B：扩展工具追加在内置之后；没有扩展目录 / 没有 node / 握手失败 ⇒ 只返回内置，
/// 并在 stderr 给一条警告（`ext_tools::extension_tools` 内部处理）。
pub fn default_tools(parsed: &crate::args::Args) -> Vec<Arc<dyn pi_core::tools::tool::Tool>> {
    // ref `sdk.ts:258-265` + `agent-session.ts:3146-3234`：
    // 注册表 Map 先放 allowed 的内置，再用扩展 `set(name, ...)` 覆盖同名键（保留内置原插入位），
    // 新扩展键按注册顺序追加；激活名列表再按 `initialActiveToolNames` 与 allowed/extension 规则组装。
    let allow_list: Option<&[String]> = if !parsed.tools.is_empty() {
        // `options.tools` 优先于 `noTools`（`sdk.ts:260,264` 与活跑对拍一致）。
        Some(parsed.tools.as_slice())
    } else if parsed.no_tools {
        // `noTools === "all"` ⇒ `allowedToolNames = []`。
        Some(&[])
    } else {
        None
    };
    let is_allowed = |name: &str| {
        allow_list.is_none_or(|list| list.iter().any(|item| item == name))
            && !parsed.exclude_tools.iter().any(|item| item == name)
    };

    let mut registry: Vec<Arc<dyn pi_core::tools::tool::Tool>> = Vec::new();
    for tool in raw_all_builtin_tools() {
        if is_allowed(tool.name()) {
            registry.push(tool);
        }
    }
    // 扩展注册不被跳过：`session_start` 仍需正常派发；只按 isAllowed 决定进不进激活结果。
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let ext_tools = crate::ext_tools::extension_tools(&default_agent_dir(), &cwd);
    let mut extension_names: Vec<String> = Vec::new();
    for tool in ext_tools {
        let name = tool.name().to_string();
        if !is_allowed(&name) {
            continue;
        }
        if !extension_names.contains(&name) {
            extension_names.push(name.clone());
        }
        if let Some(slot) = registry.iter_mut().find(|existing| existing.name() == name) {
            *slot = tool;
        } else {
            registry.push(tool);
        }
    }

    // `initialActiveToolNames`（sdk.ts:263-265）+ exclude/allow 过滤 + includeAllExtensionTools 追加。
    let initial: Vec<String> = if !parsed.tools.is_empty() {
        parsed.tools.clone()
    } else if parsed.no_tools || parsed.no_builtin_tools {
        // ref `noTools: "all" | "builtin"` 都是非空字符串 ⇒ initialActive 为空。
        Vec::new()
    } else {
        crate::settings::default_tools(&default_agent_dir()).unwrap_or_else(|| {
            vec![
                "read".to_string(),
                "bash".to_string(),
                "edit".to_string(),
                "write".to_string(),
            ]
        })
    };
    let mut active_names: Vec<String> = Vec::new();
    for name in initial {
        if is_allowed(&name) && !active_names.contains(&name) {
            active_names.push(name);
        }
    }
    if let Some(allow) = allow_list {
        // allowedToolNames 分支：按合并注册表键序补齐 allow 中的名字（`agent-session.ts:3216-3221`）。
        for item in &registry {
            let name = item.name().to_string();
            if allow.iter().any(|a| a == &name) && !active_names.contains(&name) {
                active_names.push(name);
            }
        }
    } else {
        // includeAllExtensionTools（`agent-session.ts:443/3222-3225`）。
        for name in extension_names {
            if !active_names.contains(&name) {
                active_names.push(name);
            }
        }
    }

    let mut selected: Vec<Arc<dyn pi_core::tools::tool::Tool>> =
        Vec::with_capacity(active_names.len());
    for name in active_names {
        if let Some(tool) = registry.iter().find(|item| item.name() == name) {
            selected.push(Arc::clone(tool));
        }
    }
    crate::ext_tools::wrap_with_hooks(selected)
}

/// 只取内置工具（`--list-tools` 要把扩展工具排在内置之后，且不能因扩展失败而丢内置）。
#[must_use]
pub fn builtin_tools(parsed: &crate::args::Args) -> Vec<Arc<dyn pi_core::tools::tool::Tool>> {
    default_tools_without_extensions(parsed)
}

fn raw_all_builtin_tools() -> Vec<Arc<dyn pi_core::tools::tool::Tool>> {
    vec![
        Arc::new(pi_core::tools::read::ReadTool),
        Arc::new(pi_core::tools::bash::BashTool),
        Arc::new(pi_core::tools::powershell::PowerShellTool),
        Arc::new(pi_core::tools::edit::EditTool),
        Arc::new(pi_core::tools::write::WriteTool),
        Arc::new(pi_core::tools::grep::GrepTool),
        Arc::new(pi_core::tools::find::FindTool),
        Arc::new(pi_core::tools::ls::LsTool),
    ]
}

/// **全部**内置工具定义（`pi.getAllTools()` 的数据源；不受"当前激活集"裁剪）。
///
/// ref `core/tools/index.ts:182-193` `createAllToolDefinitions()` 返回 8 个定义
/// （read/bash/powershell/edit/write/grep/find/ls），`agent-session.ts:3160-3177`
/// 只按 `--tools`（allowedToolNames）与 `--exclude-tools` 过滤后再入注册表 ——
/// `defaultTools` 设置与 `-nbt` 只改**激活集**，不把定义从 `getAllTools()` 里删掉。
///
/// 此前 pi-rs 只把激活集（默认 4 个）下发给扩展 ⇒ `pi-subagent` 启动时的白名单
/// 漂移检查报缺 `grep`/`find`/`ls`（`src/validate.ts` 按 0.87.1 的 8 个名字比对）。
#[must_use]
pub fn all_builtin_tools(parsed: &crate::args::Args) -> Vec<Arc<dyn pi_core::tools::tool::Tool>> {
    let all = raw_all_builtin_tools();
    all.into_iter()
        .filter(|tool| {
            let name = tool.name();
            let in_allow =
                parsed.tools.is_empty() || parsed.tools.iter().any(|n| n.as_str() == name);
            let excluded = parsed.exclude_tools.iter().any(|n| n.as_str() == name);
            in_allow && !excluded
        })
        .collect()
}

fn default_tools_without_extensions(
    parsed: &crate::args::Args,
) -> Vec<Arc<dyn pi_core::tools::tool::Tool>> {
    if parsed.no_tools {
        return Vec::new();
    }
    // **顺序照 TS 的默认 selectedTools**：`["read","bash","edit","write"]`
    // （`system-prompt.ts:48`）。这个顺序同时决定系统提示的 `<tools>` 段与请求体的 tools 数组
    // ——我原先按 `[read,write,edit,bash]` 排列，被 C 层比对抓出（golden 是 read,bash,edit,write）。
    let all: Vec<Arc<dyn pi_core::tools::tool::Tool>> = vec![
        Arc::new(pi_core::tools::read::ReadTool),
        Arc::new(pi_core::tools::bash::BashTool),
        Arc::new(pi_core::tools::edit::EditTool),
        Arc::new(pi_core::tools::write::WriteTool),
    ];
    // `powershell` **不在默认激活集**（上游 `sdk.ts:258` / `agent-session.ts:3283` 都是
    // `["read","bash","edit","write"]`），但要让 `--tools powershell` 能选中它。
    let optional: Vec<Arc<dyn pi_core::tools::tool::Tool>> = vec![
        Arc::new(pi_core::tools::powershell::PowerShellTool),
        // 只读工具（上游默认也不启用，需要 `--tools` 选中）
        Arc::new(pi_core::tools::ls::LsTool),
        Arc::new(pi_core::tools::grep::GrepTool),
        Arc::new(pi_core::tools::find::FindTool),
    ];
    // `--no-builtin-tools` / `-nbt`：**禁用内置工具、保留扩展/自定义工具**
    // （ref `cli/args.ts` 的 `noBuiltinTools`；与 `--tools` 的 allowlist 是两回事）。
    // 此前这个 flag 被解析、本函数**从未读过它** ⇒ 传了内置工具照样全在。
    // 注意 `default_tools()` 之后仍会**追加扩展工具**，所以这里只需把内置清空。
    let (all, optional) = if parsed.no_builtin_tools {
        (Vec::new(), Vec::new())
    } else {
        (all, optional)
    };
    // 优先级照 ref `sdk.ts:263-265`：
    // `--tools` > （`--no-tools` ⇒ 空）> **设置的 `defaultTools`** > 内置默认集。
    //
    // 此前只有 `--tools`，`settings.json` 的 `defaultTools` 被完全忽略——
    // 用户在设置里配了工具集，启动后却还是四个默认工具。
    let configured = if parsed.tools.is_empty() {
        crate::settings::default_tools(&default_agent_dir())
    } else {
        None
    };
    if !parsed.tools.is_empty() {
        return all
            .into_iter()
            .chain(optional)
            .filter(|tool| parsed.tools.iter().any(|name| name == tool.name()))
            .collect();
    }
    if let Some(names) = configured {
        // 设置里的名字可能命中三类：
        // ① 默认激活集（`read`/`bash`/`edit`/`write`）；
        // ② 可选内置工具（`ls`/`grep`/`find`/`powershell`）；
        // ③ **扩展注册的工具**（如 `web_search`）——它们不在上面两个列表里，
        //    但 `default_tools()` 会把扩展工具**追加在返回值的尾部**
        //    （见本函数末尾的 `extension_tools`），因此不能在这里过滤掉。
        //
        // 此前只按 ①② 过滤，设置里写扩展工具名会导致工具集**变空**
        // （实测 `defaultTools:["web_search"]` 时系统提示的工具段是 `(none)`）。
        // 现在：内置工具按名字过滤，**扩展工具原样保留**（它们是否激活由扩展自身
        // 注册决定，`defaultTools` 无法把它们"关掉"——那需要扩展级开关，ref 也没有）。
        let mut selected: Vec<Arc<dyn pi_core::tools::tool::Tool>> = all
            .into_iter()
            .filter(|tool| names.iter().any(|name| name == tool.name()))
            .collect();
        for tool in optional {
            if names.iter().any(|name| name == tool.name()) {
                selected.push(tool);
            }
        }
        // `defaultTools` 里的顺序即用户期望的顺序（与 `--tools` 一致）；
        // 内置工具按该顺序排列，扩展工具追加在末尾（随后由 `default_tools` 追加）。
        selected.sort_by_key(|tool| {
            names
                .iter()
                .position(|name| name == tool.name())
                .unwrap_or(usize::MAX)
        });
        return selected;
    }
    if parsed.exclude_tools.is_empty() {
        return all;
    }
    all.into_iter()
        .filter(|tool| !parsed.exclude_tools.iter().any(|name| name == tool.name()))
        .collect()
}

/// 跑一次 print 模式。
pub struct PrintRun {
    pub provider: Arc<dyn Provider>,
    pub model: String,
    pub api: String,
    /// provider **名**（与上面那个 `provider: Arc<dyn Provider>` 不是一回事）。
    pub provider_name: String,
    pub system: Option<String>,
    /// 系统消息的结构化段（进 `message_start` 的 `message.sections`）。
    pub system_sections: std::collections::BTreeMap<String, String>,
    /// `--continue`/`--resume` 时从已有会话重建的消息（非继续时为空）。
    pub initial_messages: Vec<Message>,
    /// 启动时（从复用条目或尾读）算好的上一份工具声明，供 `LoopConfig` 的
    /// `toolsRemoved` 差分使用；条目本体不再常驻到 execute 阶段。
    pub system_tools_previous: Vec<serde_json::Value>,
    /// OpenAI 侧 system 消息角色（推理模型 `developer`）。
    pub instruction_role: Option<String>,
    /// OpenAI 侧 `reasoning_effort`（思考等级）。
    pub reasoning_effort: Option<String>,
    /// 当前模型是否推理模型（决定思考关闭时的 `reasoning:{effort:"none"}`）。
    pub reasoning_model: bool,
    /// `settings.thinkingBudgets`：自定义思考预算。
    pub thinking_budgets: Option<pi_ai::anthropic::ThinkingBudgets>,
    /// `settings.retry`（ref `getRetrySettings()`）：auto-retry 的次数与退避。
    pub retry: crate::settings::RetrySettings,
    /// 队列取出模式（`settings.steeringMode` / `followUpMode`）。
    pub steering_mode: pi_core::agent::DrainMode,
    pub follow_up_mode: pi_core::agent::DrainMode,
    /// 当前模型是否接受图片输入。
    pub supports_images: bool,
    /// 本轮是否新写了 system 条目（`--continue` 且会话里原先没有 system）。
    pub announce_system: bool,

    /// 模型上下文窗口（F30/S1：回合结束刷新 `ctx.getContextUsage()` 用）。
    pub context_window: u64,
    pub prompt: String,
    /// 首条之后逐个发出的附加位置参数（ref `print-mode.ts` `messages` 参数）。
    pub extra_prompts: Vec<String>,
    /// `@file` 图片附件（`(base64, mime)`）：随首条 user 消息一起发出
    /// （ref `initial-message.ts:36-39` 的 `initialImages`）。
    pub prompt_images: Vec<(String, String)>,
    pub max_completion_tokens: u64,
    pub cwd: PathBuf,
    pub tools: Vec<Arc<dyn pi_core::tools::tool::Tool>>,
    pub output: PrintOutput,
    /// 事件出口（json 模式实时写 stdout；text 模式传 `NoopEventSink`）。
    pub sink: Arc<dyn EventSink>,
    /// 会话写入器（重试包装器要同时拿到它与事件出口）。
    pub writer: Option<crate::session_writer::SessionWriter>,
    /// 已写进会话文件的消息条数（含 `main` 建写入器时写的 system 那条）。
    pub written: usize,
    /// P5-3c：自动压缩的参数（`--no-session` 时为 `None`，没有会话文件就没有可压缩的上下文）。
    pub compaction: Option<crate::auto_compaction::CompactionConfig>,
}

/// `agent_before_settle` 允许的额外回合上限（ref 无显式上限，这里防扩展死循环）。
const SETTLE_ROUND_LIMIT: usize = 10;

impl PrintRun {
    /// 返回 `(stdout 文本, stderr 行, 退出码, 本次运行的消息)`。
    ///
    /// 把消息一并返回，是为了让调用方决定要不要落会话文件（`--no-session` 时不落）。
    pub async fn execute(mut self) -> (String, Vec<String>, u8, Vec<Message>) {
        let mut prompts: Vec<(String, Vec<(String, String)>)> = Vec::new();
        // ref `print-mode.ts:131`：`if (initialMessage)` 对空字符串为假；附加 messages 不 filter 空串。
        if !self.prompt.is_empty() {
            prompts.push((self.prompt.clone(), self.prompt_images.clone()));
        }
        for extra in self.extra_prompts.iter().cloned() {
            prompts.push((extra, Vec::new()));
        }
        if prompts.is_empty() {
            let (code, stderr) = exit_code_for(&self.initial_messages);
            let text = text_output(&self.initial_messages);
            return (text, stderr, code, self.initial_messages);
        }
        let mut last: Option<(String, Vec<String>, u8, Vec<Message>)> = None;
        let total_prompts = prompts.len();
        for (index, (prompt_input, prompt_images)) in prompts.into_iter().enumerate() {
            let outcome = self.execute_one(&prompt_input, &prompt_images).await;
            let hard_failure = outcome.2 != 0 && outcome.3.is_empty();
            if hard_failure {
                return outcome;
            }
            if index + 1 < total_prompts {
                // 非末轮只推进下一轮上下文：移动 Vec 所有权，不克隆整段会话消息。
                if !outcome.3.is_empty() {
                    self.initial_messages = outcome.3;
                    self.announce_system = false;
                }
            } else {
                last = Some(outcome);
            }
        }
        match last {
            Some(value) => value,
            None => {
                let (code, stderr) = exit_code_for(&self.initial_messages);
                let text = text_output(&self.initial_messages);
                (text, stderr, code, self.initial_messages)
            }
        }
    }

    /// 单条 prompt 的一轮（含重试/溢出/settle）；`&mut self` 以便连续执行后续 prompt。
    async fn execute_one(
        &mut self,
        prompt_input: &str,
        prompt_images: &[(String, String)],
    ) -> (String, Vec<String>, u8, Vec<Message>) {
        // F30/S1：估算投影需要 system 段；`self.system` 在后面被 move 掉，先留一份。
        let system_text_for_estimate = self.system.clone();
        // 同上：`system_sections` 也会被 move 进 agent 配置，先留一份。
        let sections_for_estimate = self.system_sections.clone();
        let cancel = tokio_util::sync::CancellationToken::new();
        let retry_max = self.retry.max_retries;
        let retry_enabled = self.retry.enabled;
        // 供 `before_agent_start` 用的系统提示副本（`self.system` 随后会被移进 LoopConfig）。
        let system_prompt_for_hooks = self.system.clone().unwrap_or_default();
        let mut agent_loop = AgentLoop::new(
            // 循环拿一份 Arc（压缩阶段还要用同一个 provider 发摘要请求）。
            std::sync::Arc::clone(&self.provider),
            self.tools.clone(),
            match self.output {
                PrintOutput::Text => Arc::new(NoopEventSink) as Arc<dyn EventSink>,
                PrintOutput::Json => self.sink.clone(),
            },
            LoopConfig {
                // 队列取出模式（ref `getSteeringMode`/`getFollowUpMode`）。
                steering_mode: self.steering_mode,
                follow_up_mode: self.follow_up_mode,
                model: self.model.clone(),
                supports_images: self.supports_images,
                // `images.blockImages`（ref `settings-manager.ts:1320-1322`，默认 false）。
                block_images: block_images_setting(),
                api: self.api.clone(),
                provider: self.provider_name.clone(),
                session_id: Some(std::sync::Arc::new(|| {
                    Some(crate::ext_tools::provider_session_id())
                })),
                session_file: Some(std::sync::Arc::new(crate::ext_tools::session_file_path)),
                system: self.system.clone(),
                system_sections: self.system_sections.clone(),
                max_completion_tokens: self.max_completion_tokens,
                // `--continue` 时开头那几条（`initial_messages`）**不是新消息**，
                // 不该再发它们的 `message_start`/`message_end`——golden/S14 第二阶段直接发
                // 新 user 消息的事件；我此前恒为 0，于是先发了一条 system 的开始事件。
                announce_from: self.initial_messages.len(),
                announce_system: self.announce_system,
                instruction_role: self.instruction_role.clone(),
                reasoning_effort: self.reasoning_effort.clone(),
                reasoning_model: self.reasoning_model,
                thinking_budgets: self.thinking_budgets.clone(),
                // `toolsRemoved` 的差分依据：会话里最后一份已声明的工具（含 compaction 的
                // `systemMessage`，见 `last_declared_tools`）。读不到会话时为空 = 没有上一份。
                system_tools_previous: self.system_tools_previous.clone(),
                ..LoopConfig::default()
            },
        );
        agent_loop.cwd = self.cwd.clone();

        // —— 重试包装器（产品层）——
        // golden/S07：失败那轮**正常收尾**（`turn_end`+`agent_end`）→ `auto_retry_start`
        // → `entry_appended` → 新的一次 `agent_start` → … → `auto_retry_end` → `agent_settled`。
        // 第二轮输入是**累积 transcript 去掉失败 assistant**之后的序列
        // （`context_edit` 的 `replacement: null` 就是这个语义）。
        // `--continue` 时这里先放**已有会话的消息**（按文件顺序），再追加本轮的用户消息。
        // 非继续时 `initial_messages` 为空，行为与以前一致。
        if let Some(_args) = crate::llama::parse_command(prompt_input) {
            eprintln!("Warning: {}", crate::llama::non_tui_notice());
            return (String::new(), Vec::new(), 0, Vec::new());
        }
        // P9 E3：扩展命令优先于 prompt（ref `agent-session.ts:1615-1625`）。
        if crate::ext_tools::try_run_command(prompt_input) {
            return (String::new(), Vec::new(), 0, Vec::new());
        }
        // P9 E2：`input` 钩子（ref `agent-session.ts:1553-1572`）：可改写文本，
        // 也可直接接管（`handled` ⇒ 不跑 agent，退出码 0、无正文）。
        let prompt = match crate::ext_tools::run_input_hooks(prompt_input, "interactive", None) {
            crate::ext_tools::InputOutcome::Handled => {
                return (String::new(), Vec::new(), 0, Vec::new());
            }
            crate::ext_tools::InputOutcome::Transform(text) => text,
            crate::ext_tools::InputOutcome::Continue => prompt_input.to_string(),
        };
        // `before_agent_start`（ref `agent-session.ts:1703`、`runner.ts:1312-1365`）：
        // `systemPrompt` 覆盖生效；返回的 `message` 在用户消息之后以 `role:"custom"` 入列
        // （ref `agent-session.ts:1724-1745`）。
        let before_start =
            crate::ext_tools::emit_before_agent_start(&prompt, &system_prompt_for_hooks);
        if let Some(system) = before_start.system_prompt.clone() {
            agent_loop.set_system_prompt(Some(system));
        }
        // 扩展改过的 `sections` 回流进系统提示（ref `types.ts:745-746`）。
        if let Some(sections) = before_start.sections.clone() {
            agent_loop.set_system_sections(&sections);
        }
        if let Some(selected) = before_start.selected_tools.clone() {
            agent_loop.select_tools_by_name(&selected);
        }
        let mut transcript = self.initial_messages.clone();
        // 首条 user 消息：正文 + 图片附件（ref `agent-session.ts:1716-1723`：
        // 正文里的提示用 `\n\n` 接在原文之后，图片块紧随其后）。
        let (prompt, prompt_images) = crate::file_args::build_user_content(&prompt, prompt_images);
        let content = if prompt_images.is_empty() {
            pi_ai::UserContent::Text(prompt)
        } else {
            let mut blocks = vec![pi_ai::Content::Text {
                text: prompt,
                text_signature: None,
            }];
            for (data, mime_type) in prompt_images {
                blocks.push(pi_ai::Content::Image {
                    data,
                    mime_type,
                    extra: serde_json::Map::new(),
                });
            }
            pi_ai::UserContent::Blocks(blocks)
        };
        transcript.push(Message::User {
            content,
            timestamp: pi_core::timefmt::now_unix_millis(),
            extra: serde_json::Map::new(),
        });
        // `before_agent_start` 返回的 custom 消息在 user 之后（ref `agent-session.ts:1736-1745`）。
        transcript.extend(crate::ext_tools::before_agent_start_custom_messages(
            &before_start.messages,
        ));
        // **外层：溢出恢复的重试回合**（ref `agent-session.ts:2693-2696` 的 `willRetry`；
        // 压缩后要**重跑该回合**，golden/S13e 的事件序列里 `compaction_end` 之后有第二个
        // `agent_start`）。`overflow_recovered` 就是 ref 的 `_overflowRecoveryAttempted`。
        let mut overflow_recovered = false;
        // `agent_before_settle` 触发的额外回合数（上限见 `SETTLE_ROUND_LIMIT`）。
        let mut settle_rounds: usize = 0;
        // 外层循环每轮都会重新产生 `messages`；收尾代码（退出码/正文/返回）用它。
        // 循环体至少执行一次、且**跳出前**一定赋值 ⇒ 这里只声明不初始化（否则 clippy 报 never-read）。
        let final_messages: Vec<Message>;
        loop {
            let mut retry_overflow = false;
            let mut attempts: u32 = 0;
            let mut messages: Vec<Message>;
            loop {
                // 第二轮起：transcript 里的消息都已存在，不再重发它们的事件
                // （golden/S07 第二次 run 只有 assistant 的 `message_start`）。
                // 但 system 那条的事件是**每次 run 都会发**的（golden 第二轮没有它）——
                // 见下方对 system 分支的处理。
                // 第 0 轮：`--continue` 时开头那几条已在会话里、不是新消息（`initial_messages`）；
                // 重试轮：这一轮传进去的 `transcript` 都不是新消息。
                let transcript_len = transcript.len();
                agent_loop.set_announce_from(if attempts == 0 {
                    self.initial_messages.len()
                } else {
                    transcript_len
                });
                // 第二轮起告诉循环"这是第几次重试"：它在成功那轮的 `message_end` 后发 `auto_retry_end`。
                agent_loop.set_retry_attempt(if attempts == 0 { None } else { Some(attempts) });
                // 请求前的 `context` 变换（ref `runner.ts:1190-1219` 的 `emitContext`）：
                // `context-gateway` 在这里做投影层老化。只作用于**本次请求**，
                // `transcript` 本身不变（ref 同样是投影语义）。
                let request_messages =
                    crate::ext_tools::transform_context(std::mem::take(&mut transcript));
                messages = match agent_loop
                    .run(request_messages, &|_| Vec::new(), &|_| Vec::new(), &cancel)
                    .await
                {
                    Ok(round) => round,
                    Err(error) => return (String::new(), vec![error.to_string()], 1, Vec::new()),
                };
                // **跳过数与 `announce_from` 同源**：第 n 轮传进来的那几条（`transcript`）
                // 已在上一轮写过了，只有其后的新产出才是要写的。
                // 我原先用 `self.written`（累计条数），重试轮 `transcript` 被 `pop` 缩短后
                // 累计值对不上，导致**成功的 assistant 没写进会话**（golden/S07 第 8 行）。
                // `--continue` 时开头那几条已在文件里（`initial_messages`），不能再写一遍。
                let to_write_from = if attempts == 0 {
                    self.initial_messages.len()
                } else {
                    transcript_len
                };
                if let Some(writer) = self.writer.as_mut() {
                    for message in messages.iter().skip(to_write_from) {
                        if let Err(error) = writer.append_message(message) {
                            eprintln!("pi-rs: 写会话失败：{error}");
                            break;
                        }
                    }
                }

                let has_error_assistant = matches!(messages.last(), Some(Message::Assistant(_)));
                let error_message = match messages.last() {
                    Some(Message::Assistant(assistant)) => assistant.error_message.clone(),
                    Some(Message::User { .. })
                    | Some(Message::System { .. })
                    | Some(Message::ToolResult { .. })
                    | Some(Message::Custom { .. })
                    | Some(Message::BashExecution { .. })
                    | Some(Message::BranchSummary { .. })
                    | Some(Message::CompactionSummary { .. })
                    | None => None,
                };
                let retryable = messages.last().is_some_and(|message| match message {
                    Message::Assistant(assistant) => {
                        pi_ai::provider::ProviderError::is_retryable_message_text(
                            &assistant.stop_reason,
                            assistant.error_message.as_deref(),
                        )
                    }
                    Message::User { .. }
                    | Message::System { .. }
                    | Message::ToolResult { .. }
                    | Message::Custom { .. }
                    | Message::BashExecution { .. }
                    | Message::BranchSummary { .. }
                    | Message::CompactionSummary { .. } => false,
                });
                if !retryable || !retry_enabled || attempts >= retry_max {
                    // **成功时不发** `auto_retry_end`——它已由循环在该轮的 `message_end` 之后发出
                    // （golden/S07 的位置）。这里只在"最后仍是失败"时补发。
                    if attempts > 0 && (has_error_assistant && error_message.is_some()) {
                        self.sink.emit(AgentEvent::AutoRetryEnd {
                            success: false,
                            attempt: attempts,
                            final_error: error_message,
                        });
                    }
                    break;
                }

                attempts += 1;
                // ref `retryDelayMs`：`baseDelayMs * 2^(attempt-1)`，按 `maxAgentDelayMs` 封顶。
                let retry_delay_ms = self.retry.delay_ms(attempts);
                self.sink.emit(AgentEvent::AutoRetryStart {
                    attempt: attempts,
                    max_attempts: retry_max,
                    delay_ms: retry_delay_ms,
                    error_message: error_message.unwrap_or_else(|| String::from("Unknown error")),
                });
                transcript = messages.clone();
                transcript.pop();
                if let Some(writer) = self.writer.as_mut() {
                    if let Some(target) = writer.last_entry_id().map(str::to_string) {
                        match writer.append_context_edit(&target) {
                            Ok(entry) => self.sink.emit(AgentEvent::EntryAppended { entry }),
                            Err(error) => eprintln!("pi-rs: 写 context_edit 失败：{error}"),
                        }
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(retry_delay_ms)).await;
            }
            // P5-3c：**回合结束后的自动压缩**（ref `agent-session.ts:2579-2598`："Dispatch automatic
            // compaction after `agent_end`"；golden/S19 的事件顺序即 `agent_end` → `compaction_start`
            // → `compaction_end` → `agent_settled`）。
            let compaction_config = self.compaction.clone();
            let compaction_provider = std::sync::Arc::clone(&self.provider);
            let compaction_sink = std::sync::Arc::clone(&self.sink);
            if let Some(config) = compaction_config {
                if let Some(writer) = self.writer.as_mut() {
                    let assistant = messages.iter().rev().find_map(|message| {
                        if let Message::Assistant(assistant) = message {
                            Some((**assistant).clone())
                        } else {
                            None
                        }
                    });
                    if let Some(assistant) = assistant {
                        if let Ok(file) = pi_core::session_io::SessionFile::read(writer.path()) {
                            let mut entries = file.entries;
                            // **可变**：`_omitRecoveryAttempt` 会补一条 `context_edit`，必须并进这份 entries——
                            // 否则下面用的是**省略前的快照**，`prepare_compaction` 因"两个集合都空"
                            // 返回 None（S13e 实测：errorMessage="nothing to compact"、请求数 1）。
                            if let Some(plan) = crate::auto_compaction::auto_compaction_plan(
                                &entries, &config, &assistant, true,
                            ) {
                                // `compaction_start` 必须在**摘要调用之前**发出（ref `:2769` 早于 `:2828`
                                // 的 `compact()`），所以先发事件再跑压缩。
                                if let Some(error_message) = plan.failure {
                                    // 只发失败事件、不压缩（ref `agent-session.ts:2671-2690`）。
                                    compaction_sink.emit(AgentEvent::CompactionEnd {
                                        reason: plan.reason.to_string(),
                                        result: None,
                                        aborted: false,
                                        will_retry: false,
                                        error_message: Some(error_message.to_string()),
                                    });
                                } else {
                                    // **`_omitRecoveryAttempt`**（ref `agent-session.ts:1015-1031`，调用点 `:2695`）：
                                    // Case 1（`will_retry`）先对**失败的助手消息**写一条 `appendContextEdit(targetId, null)`
                                    // 并 emit `entry_appended`——投影因此省略它，压缩才有切点（golden/S13e 的重试上下文即压缩摘要）。
                                    // ref `agent-session.ts:2655-2700`：回应以 context overflow或**可恢复的 length** 收尾时先写 `context_edit(replacement:null)` 并 emit `entry_appended`，与 `will_retry` 无关。
                                    {
                                        let target = entries.iter().rev().find_map(|entry| {
                                            if let pi_core::session::SessionEntry::Message {
                                                id,
                                                message: Message::Assistant(assistant),
                                                ..
                                            } = entry
                                            {
                                                matches!(
                                                    assistant.stop_reason,
                                                    pi_ai::types::StopReason::Error
                                                        | pi_ai::types::StopReason::Length
                                                )
                                                .then(|| id.clone())
                                            } else {
                                                None
                                            }
                                        });
                                        if let Some(target) = target {
                                            match writer.append_context_edit(&target) {
                                                Ok(entry) => {
                                                    // 把刚写的 `context_edit` 并进 entries（否则压缩用的是省略前的快照）。
                                                    if let Ok(parsed) = serde_json::from_value::<
                                                        pi_core::session::SessionEntry,
                                                    >(
                                                        entry.clone()
                                                    ) {
                                                        entries.push(parsed);
                                                    }
                                                    compaction_sink
                                                        .emit(AgentEvent::EntryAppended { entry });
                                                }
                                                Err(error) => {
                                                    eprintln!(
                                                        "pi-rs: 写 context_edit 失败：{error}"
                                                    )
                                                }
                                            }
                                        }
                                    }
                                    // ref `agent-session.ts:2761-2772`：`prepareCompaction`
                                    // 返回 `Some` ⇒ **立刻**发 `compaction_start`，**然后**才做
                                    // 摘要请求——所以摘要重试事件（`summarization_retry_*`）
                                    // 排在它之后。此前 pi-rs 在压缩成功后才发 start ⇒ 顺序反了
                                    // （单次运行下 S13c 的 B 层第 15 行即此差异）。
                                    //
                                    // **已知隐患**：`perform_auto_compaction` 仍可能返回
                                    // `Ok(None)`（"没有可压内容"），而 ref 那种情况**一个事件都不发**。
                                    // 这里因为 start 已提前发出，会留下**只有 start 没有 end** 的一对。
                                    // 可达路径是 `OverflowRetry`：`auto_compaction_plan` 在该分支
                                    // **跳过**前置的 `prepare_compaction`（切点要等
                                    // `_omitRecoveryAttempt` 之后才出现），所以 `plan` 存在
                                    // 并不保证真的会压。当前 125 个 TUI + 92 个 CLI 场景都未触发；
                                    // 彻底修需把派发移进内部 `prepare_compaction` 之后，但那条路
                                    // 会与 rpc 自己写的那行重复（S13g 实测），需一并调整 rpc 侧。
                                    // ref `:2761-2769`：**先** `prepareCompaction`，拿到方案才发
                                    // `compaction_start`；给不出方案时一个事件都不发。此前无条件先发
                                    // start ⇒ 无切点时留下"只有 start 没有 end"（`--mode json` 实测
                                    // start=2 / end=1）。
                                    let has_cut_point =
                                        pi_core::agent::compaction::prepare_compaction(
                                            &entries,
                                            &config.settings,
                                        )
                                        .ok()
                                        .flatten()
                                        .is_some();
                                    // 无切点 ⇒ 与 ref 一致：**一个事件都不发**。这里只挡 start；
                                    // 接着的 `perform_auto_compaction` 也会因 prepare 为 None 返回
                                    // `Ok(None)`（静默），因此不会出现"只有 start 没有 end"。
                                    if has_cut_point {
                                        compaction_sink.emit(AgentEvent::CompactionStart {
                                            reason: plan.reason.to_string(),
                                        });
                                    }
                                    match crate::auto_compaction::perform_auto_compaction(
                                        &entries,
                                        &config,
                                        None,
                                        Some(plan.reason),
                                        // `willRetry` 来自决策本身（`OverflowRetry` ⇒ true）。
                                        plan.will_retry,
                                        Some(compaction_sink.as_ref()),
                                        compaction_provider.as_ref(),
                                        writer,
                                    )
                                    .await
                                    {
                                        Ok(Some(run)) => {
                                            if plan.will_retry {
                                                // 换用重建后的上下文，稍后重跑该回合。
                                                retry_overflow = true;
                                                // **三处都要换**：`initial_messages`（写入/announce 的基准）、`transcript`（下一轮
                                                // 循环的**输入**）与 `written`（已写条数）。只改前者时，重试轮仍拿旧上下文跑、
                                                // 且新产物被当成"已写过"跳过（S13e 的 A/B 两处差异即此）。
                                                transcript = run.messages.clone();
                                                self.written = 1 + run.messages.len();
                                                self.initial_messages = run.messages.clone();
                                            }
                                            compaction_sink.emit(AgentEvent::CompactionEnd {
                                                reason: plan.reason.to_string(),
                                                result: Some(run.result_event),
                                                aborted: false,
                                                will_retry: plan.will_retry,
                                                error_message: None,
                                            });
                                        }
                                        Ok(None) => {
                                            // 没有可压缩内容：ref 的 `_runAutoCompaction`
                                            // **不产生任何 compaction 事件**（X03 实测 TS 只有
                                            // 那条 `entry_appended(context_edit)`）。保持静默。
                                        }
                                        Err(error) => {
                                            // ref `:2872-2879`：失败文案按 reason 加前缀
                                            // （溢出 / 阈值两套词），不是原始错误。
                                            let message = if plan.reason == "overflow" {
                                                format!("Context overflow recovery failed: {error}")
                                            } else {
                                                format!("Auto-compaction failed: {error}")
                                            };
                                            compaction_sink.emit(AgentEvent::CompactionEnd {
                                                reason: plan.reason.to_string(),
                                                result: None,
                                                aborted: false,
                                                will_retry: false,
                                                error_message: Some(message),
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if retry_overflow && !overflow_recovered {
                overflow_recovered = true;
                continue;
            }
            // `agent_before_settle`（ref `agent-session.ts:1532-1550`）：扩展可要求"再跑一轮"。
            // ref 没有显式上限；这里加一个上限保护，避免扩展把主循环拖死。
            // `agent_end`（ref `agent-session.ts:1061-1062`）：**每轮结束都派发**，且必须在
            // settle 之前——否则扩展在 `agent_end` 里排的消息（`pi.sendUserMessage`）赶不上本轮。
            // F30/S1：派发 `agent_end` 之前刷新 `ctx.getContextUsage()`（ref
            // `agent-session.ts:3893-3895`：tokens 取投影估算，percent = tokens/window*100）。
            if self.context_window > 0 {
                // ref 的估算基于**整段投影**（system + 会话消息），这里补上 system 段。
                let mut projection: Vec<pi_ai::message::Message> = Vec::new();
                // print 路径的 system 正文在 `system_sections` 里（`self.system` 为 None），
                // 估算要把 sections 一起算进去（ref `estimate.ts:44-50` 的 system 分支）。
                {
                    let mut extra = serde_json::Map::new();
                    if !sections_for_estimate.is_empty() {
                        let map: serde_json::Map<String, serde_json::Value> = sections_for_estimate
                            .iter()
                            .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                            .collect();
                        extra.insert("sections".to_string(), serde_json::Value::Object(map));
                    }
                    projection.push(pi_ai::message::Message::System {
                        content: pi_ai::UserContent::Text(
                            system_text_for_estimate.clone().unwrap_or_default(),
                        ),
                        timestamp: 0,
                        extra,
                    });
                }
                projection.extend(messages.iter().cloned());
                let est = pi_core::agent::compaction::estimate_context_tokens(&projection);
                let pct = est.tokens as f64 / self.context_window as f64 * 100.0;
                crate::ext_tools::update_ctx_usage(
                    Some(est.tokens),
                    self.context_window,
                    Some(pct),
                );
            }
            // `agent_end` 的扩展派发已在 sink 里同步等到处理器跑完
            // （`forward_extension_event_waited`，ref `agent-session.ts:1061-1062` 的
            // `await extensionRunner.emit`），这里直接消费它排入的用户消息
            // （`pi.sendUserMessage`，ref 的 pendingNextTurn），不再固定轮询等待。
            let pending = crate::ext_tools::take_pending_user_messages();
            if !pending.is_empty() && settle_rounds < SETTLE_ROUND_LIMIT {
                settle_rounds += 1;
                transcript = messages.clone();
                self.initial_messages = messages.clone();
                for text in pending {
                    transcript.push(Message::User {
                        content: pi_ai::UserContent::Text(text),
                        timestamp: pi_core::timefmt::now_unix_millis(),
                        extra: serde_json::Map::new(),
                    });
                }
                continue;
            }
            let settle = crate::ext_tools::emit_agent_before_settle_with_messages(
                crate::ext_tools::boundary_outcome(&messages),
                &messages,
            );
            // boundary entries 是 `custom_message` draft（字段 `content`，不是 `data`）；
            // 用统一转换器保留 content blocks/display/details/customType（F477）。
            let settle_messages = if settle.entries.is_empty() {
                Vec::new()
            } else {
                match crate::ext_tools::boundary_entries_to_messages(&settle.entries) {
                    Some(messages) => messages,
                    None => {
                        eprintln!(
                            "pi-rs: agent_before_settle 返回了无效的 boundary entries（整批忽略）"
                        );
                        Vec::new()
                    }
                }
            };
            if settle.should_continue && settle_messages.is_empty() {
                eprintln!(
                    "pi-rs: agent_before_settle requested continuation without runnable model context"
                );
            }
            let entries_valid = settle.entries.is_empty() || !settle_messages.is_empty();
            if settle_rounds < SETTLE_ROUND_LIMIT
                && settle.should_continue
                && entries_valid
                && !settle_messages.is_empty()
                && !cancel.is_cancelled()
            {
                settle_rounds += 1;
                // 下一轮的输入 = 本轮产出；同时更新 announce 基准，避免重发已有消息的事件。
                transcript = messages.clone();
                self.initial_messages = messages.clone();
                transcript.extend(settle_messages);
                continue;
            }
            // 不续跑时，settle 条目也要进入最终输出与会话（ref 同样写 custom_message 条目）。
            if !settle_messages.is_empty() {
                if let Some(writer) = self.writer.as_mut() {
                    for message in &settle_messages {
                        if let Err(error) = writer.append_message(message) {
                            eprintln!("pi-rs: 写 settle custom_message 失败：{error}");
                            break;
                        }
                    }
                }
                messages.extend(settle_messages);
            }
            // 只有确定要跳出时才记（否则这一轮的赋值会被下一轮覆盖 ⇒ clippy 的 never-read）。
            final_messages = messages.clone();
            break;
        }
        self.sink.emit(AgentEvent::AgentSettled);

        let (code, stderr) = exit_code_for(&final_messages);
        match self.output {
            PrintOutput::Text => (text_output(&final_messages), stderr, code, final_messages),
            // json 模式的正文由 sink 在循环中逐行写出；此处不再返回正文。
            PrintOutput::Json => (String::new(), stderr, code, final_messages),
        }
    }
}

/// json 投影失败的原因。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JsonEventError {
    /// `message_update` 的消息不是 assistant。〔json-event.ts:52-54〕
    #[error("message_update message is not an assistant message")]
    NotAnAssistantMessage,
    /// `toolcall_start` 指向的内容块不是工具调用。〔json-event.ts:23-30〕
    #[error("toolcall_start content at index {index} is not a tool call")]
    NotAToolCall { index: usize },
}

/// 把循环事件投影成 json 模式的线格式。〔`spec/b-agent-loop.md` 第 3 节〕
///
/// - `message_update` 重写成 `{ type, usage, assistantMessageEvent }`，`usage` 取**累积**
///   用量（`event.message.usage`）；
/// - **剥掉 `partial`**（`WithoutPartial<T>`）——累积快照不进线上协议；
/// - `toolcall_start` 额外附上从 `partial.content[contentIndex]` 取出的 `id` 与 `toolName`，
///   取不到就报错；
/// - 非 assistant 的 `message_update` 直接报错。
/// - 其余事件保留 `type` 与已有字段（本项目尚未逐字段对齐线上形状，见 notes）。
///
/// 事件行文本：与 [`to_json_event`] 相同，但对**带原始键的 system 消息**用原文拼。
///
/// 为什么需要：`Message::System` 的手写 `Serialize` 会用 `extra` 里的
/// `__toolsAddedRaw`/`__sectionsRaw` **原样写出**（会话文件那一行因此是对的），
/// 但 `serde_json::to_value(message)` 会把内部原始键"消费"成普通 `Value` ⇒ 键序被排序。
/// 而 `--continue` 载入**没有 system 条目**的会话时会新写并 announce 一条 system，
/// 事件载荷的键序差异就此显形（golden/S20c 的 B 层首差）。
pub fn to_json_event_line(event: &AgentEvent) -> String {
    let value = match to_json_event(event) {
        Ok(value) => value,
        Err(error) => serde_json::json!({
            "type": event.kind(),
            "projectionError": error.to_string(),
        }),
    };
    let mut line = value.to_string();
    if let AgentEvent::MessageStart { message } | AgentEvent::MessageEnd { message } = event {
        if matches!(message, Message::System { .. }) {
            // 手写 `Serialize` ⇒ 原文（内部键在这里被消费成 sections/toolsAdded 的原文）
            if let Ok(raw) = serde_json::to_string(message) {
                if let Some(replaced) =
                    pi_core::session_io::replace_json_field_value(&line, "message", &raw)
                {
                    line = replaced;
                }
            }
        }
    }
    line
}

pub fn to_json_event(event: &AgentEvent) -> Result<serde_json::Value, JsonEventError> {
    use serde_json::json;
    match event {
        AgentEvent::MessageUpdate {
            message,
            assistant_event,
        } => {
            let Message::Assistant(assistant) = message else {
                return Err(JsonEventError::NotAnAssistantMessage);
            };
            let event_value = match assistant_event {
                Some(pi_ai::AssistantEvent::ToolCallStart { content_index }) => {
                    // 从累积快照里取出该下标的内容块；不是工具调用就报错。
                    match assistant.content.get(*content_index) {
                        Some(pi_ai::Content::ToolCall { id, name, .. }) => json!({
                            "type": "toolcall_start",
                            "contentIndex": content_index,
                            "id": id,
                            "toolName": name,
                        }),
                        Some(_) | None => {
                            return Err(JsonEventError::NotAToolCall {
                                index: *content_index,
                            })
                        }
                    }
                }
                Some(pi_ai::AssistantEvent::Start) => json!({ "type": "start" }),
                Some(pi_ai::AssistantEvent::TextStart { content_index }) => {
                    json!({ "type": "text_start", "contentIndex": content_index })
                }
                Some(pi_ai::AssistantEvent::TextDelta {
                    content_index,
                    delta,
                }) => {
                    json!({ "type": "text_delta", "contentIndex": content_index, "delta": delta })
                }
                Some(pi_ai::AssistantEvent::TextEnd {
                    content_index,
                    content,
                }) => {
                    json!({ "type": "text_end", "contentIndex": content_index, "content": content })
                }
                Some(pi_ai::AssistantEvent::ThinkingStart { content_index }) => {
                    json!({ "type": "thinking_start", "contentIndex": content_index })
                }
                Some(pi_ai::AssistantEvent::ThinkingDelta {
                    content_index,
                    delta,
                }) => {
                    json!({ "type": "thinking_delta", "contentIndex": content_index, "delta": delta })
                }
                Some(pi_ai::AssistantEvent::ThinkingEnd {
                    content_index,
                    content,
                }) => {
                    json!({ "type": "thinking_end", "contentIndex": content_index, "content": content })
                }
                Some(pi_ai::AssistantEvent::ToolCallDelta {
                    content_index,
                    delta,
                }) => {
                    json!({ "type": "toolcall_delta", "contentIndex": content_index, "delta": delta })
                }
                Some(pi_ai::AssistantEvent::ToolCallEnd {
                    content_index,
                    tool_call,
                }) => json!({
                    "type": "toolcall_end",
                    "contentIndex": content_index,
                    // ref `openai-completions.ts:466-471`：收尾事件带**完整**工具调用块。
                    // 此前只有 `contentIndex` ⇒ 消费者拿不到 id/name/arguments。
                    "toolCall": serde_json::to_value(tool_call)
                        .unwrap_or(serde_json::Value::Null),
                }),
                // `done` / `error` 都带上当前累积消息：TS 分别是 `message` 与 `error`
                // 字段（`ai/src/types.ts:663-668`）。
                Some(pi_ai::AssistantEvent::Done { reason }) => json!({
                    "type": "done",
                    "reason": reason,
                    "message": serde_json::to_value(assistant).unwrap_or(serde_json::Value::Null),
                }),
                Some(pi_ai::AssistantEvent::Error { reason, .. }) => json!({
                    "type": "error",
                    "reason": reason,
                    "error": serde_json::to_value(assistant).unwrap_or(serde_json::Value::Null),
                }),
                None => json!({ "type": "start" }),
            };
            Ok(json!({
                "type": "message_update",
                "usage": serde_json::to_value(assistant.usage).unwrap_or(serde_json::Value::Null),
                "assistantMessageEvent": event_value,
            }))
        }
        AgentEvent::AutoRetryStart {
            attempt,
            max_attempts,
            delay_ms,
            error_message,
        } => Ok(json!({
            "type": "auto_retry_start",
            "attempt": attempt,
            "maxAttempts": max_attempts,
            "delayMs": delay_ms,
            "errorMessage": error_message,
        })),
        AgentEvent::AutoRetryEnd {
            success,
            attempt,
            final_error,
        } => {
            let mut value = json!({
                "type": "auto_retry_end",
                "success": success,
                "attempt": attempt,
            });
            if let Some(final_error) = final_error {
                value["finalError"] = json!(final_error);
            }
            Ok(value)
        }
        // 其余事件按线上形状带上载荷。golden/S01 的 B 层实测：
        // `message_start`/`message_end` 带 `message`，`turn_end` 带 `message` 与 `toolResults`，
        // `agent_end` 带 `messages`。我原先只输出 `type`，载荷全丢。
        AgentEvent::MessageStart { message } | AgentEvent::MessageEnd { message } => Ok(json!({
            "type": event.kind(),
            "message": serde_json::to_value(message).unwrap_or(serde_json::Value::Null),
        })),
        // print 模式没有 steer/follow-up 队列，两个列表恒为空。
        AgentEvent::QueueUpdate => Ok(json!({
            "type": "queue_update",
            "steering": [],
            "followUp": [],
        })),
        AgentEvent::TurnEnd {
            message,
            tool_results,
        } => Ok(json!({
            "type": "turn_end",
            "message": serde_json::to_value(message).unwrap_or(serde_json::Value::Null),
            "toolResults": serde_json::to_value(tool_results).unwrap_or(serde_json::Value::Null),
        })),
        AgentEvent::AgentEnd {
            messages,
            will_retry,
        } => Ok(json!({
            "type": "agent_end",
            "messages": serde_json::to_value(messages).unwrap_or(serde_json::Value::Null),
            "willRetry": will_retry,
        })),
        AgentEvent::TurnStart => Ok(json!({ "type": "turn_start" })),
        AgentEvent::EntryAppended { entry } => {
            Ok(json!({ "type": "entry_appended", "entry": entry }))
        }
        AgentEvent::CompactionStart { reason } => {
            Ok(json!({ "type": "compaction_start", "reason": reason }))
        }
        // ref `agent-session.ts:2866`（成功）/`:2882-2888`（失败或中止）：`result` 只在成功时有，
        // `errorMessage` 只在失败时有（golden/S19 的成功路径是 `result` + `aborted:false`）。
        AgentEvent::CompactionEnd {
            reason,
            result,
            aborted,
            will_retry,
            error_message,
        } => {
            let mut value = json!({
                "type": "compaction_end",
                "reason": reason,
                "aborted": aborted,
                "willRetry": will_retry,
            });
            if let Some(object) = value.as_object_mut() {
                if let Some(result) = result {
                    object.insert("result".to_string(), result.clone());
                }
                if let Some(error_message) = error_message {
                    object.insert("errorMessage".to_string(), json!(error_message));
                }
            }
            Ok(value)
        }
        AgentEvent::SummarizationRetryScheduled {
            attempt,
            max_attempts,
            delay_ms,
            error_message,
        } => Ok(json!({
            "type": "summarization_retry_scheduled",
            "attempt": attempt,
            "maxAttempts": max_attempts,
            "delayMs": delay_ms,
            "errorMessage": error_message,
        })),
        AgentEvent::SummarizationRetryAttemptStart { source, reason } => {
            let mut value = json!({
                "type": "summarization_retry_attempt_start",
                "source": source,
            });
            if let Some(reason) = reason {
                if let Some(object) = value.as_object_mut() {
                    object.insert("reason".to_string(), json!(reason));
                }
            }
            Ok(value)
        }
        AgentEvent::SummarizationRetryFinished => {
            Ok(json!({ "type": "summarization_retry_finished" }))
        }
        AgentEvent::AgentSettled => Ok(json!({ "type": "agent_settled" })),
        AgentEvent::AgentStart => Ok(json!({ "type": "agent_start" })),
        AgentEvent::ToolExecutionStart {
            tool_call_id,
            tool_name,
            args,
        } => Ok(json!({
            "type": "tool_execution_start",
            "toolCallId": tool_call_id,
            "toolName": tool_name,
            "args": args,
        })),
        AgentEvent::ToolExecutionUpdate {
            tool_call_id,
            tool_name,
            args,
            partial,
        } => Ok(json!({
            "type": "tool_execution_update",
            "toolCallId": tool_call_id,
            "toolName": tool_name,
            "args": args,
            // 字段名是 `partialResult`（golden/S05 实测；我原先写成 `partial`）。
            "partialResult": partial,
        })),
        AgentEvent::ToolExecutionEnd {
            tool_call_id,
            tool_name,
            result,
            is_error,
        } => Ok(json!({
            "type": "tool_execution_end",
            "toolCallId": tool_call_id,
            "toolName": tool_name,
            "result": result,
            "isError": is_error,
        })),
    }
}

/// `before_provider_request` 的 print 侧派发（ref `sdk.ts:351-356`）。
///
/// 三个 print sink 都要有：`--print` / `--json` 也会加载扩展，
/// `pi-agent-resilience` 的"provider 请求计数"与 `context-gateway` 的遥测
/// 在非交互路径上同样需要这次通知。
macro_rules! print_before_provider_request {
    () => {
        fn turn_end(
            &self,
            message: &pi_ai::message::Message,
            tool_results: &[pi_ai::message::Message],
            turn_index: u32,
        ) -> Option<pi_core::agent::TurnBoundary> {
            Some(crate::ext_tools::emit_turn_end_boundary(
                message,
                tool_results,
                turn_index,
            ))
        }

        fn before_provider_request(
            &self,
            payload: serde_json::Value,
            cancel: &tokio_util::sync::CancellationToken,
        ) -> Option<serde_json::Value> {
            crate::ext_tools::transform_before_provider_request(payload, cancel)
        }

        fn before_provider_headers(&self, headers: &mut Vec<(String, String)>) {
            *headers = crate::ext_tools::transform_provider_headers(headers.clone());
        }

        fn after_provider_response(&self, status: u16, headers: &[(String, String)]) {
            crate::ext_tools::emit_after_provider_response(status, headers);
        }
    };
}

/// 什么都不做的 sink（text 模式用）。
#[derive(Debug, Default)]
pub struct NoopEventSink;

/// **逐事件实时**写到 stdout 的 sink（json 模式用）。
///
/// 为什么必须实时：runner 的 `waitEvent` 要**在运行中**等到事件才能继续驱动场景
/// （放行闸门、创建文件）。把事件攒到运行结束再输出，S09a/S09b/S10/S11 这类场景会直接卡死
/// ——这正是它们此前"无输出"的原因。TS 的 json 模式也是逐事件写。
pub struct StdoutJsonSink;

impl EventSink for StdoutJsonSink {
    fn message_update_snapshot(&self) -> pi_core::agent::MessageUpdateSnapshot {
        if crate::ext_tools::has_event("message_update") {
            pi_core::agent::MessageUpdateSnapshot::Full
        } else {
            pi_core::agent::MessageUpdateSnapshot::ToolCallStartOnly
        }
    }

    fn message_end(&self, message: &pi_ai::message::Message) -> Option<pi_ai::message::Message> {
        crate::ext_tools::emit_message_end_replace(message)
    }

    print_before_provider_request!();

    fn emit(&self, event: AgentEvent) {
        crate::ext_tools::forward_extension_event_waited(&event);
        use std::io::Write;
        let line = to_json_event_line(&event);
        let mut stdout = std::io::stdout();
        // 写失败（下游关闭管道）不 panic：只丢弃这一行。
        let _ = writeln!(stdout, "{line}");
        let _ = stdout.flush();
    }
}

/// 把事件写成 JSON 行（json 模式的线格式）。
///
/// `message_update` 的**投影**见 `spec/b-agent-loop.md` 第 3 节：`{type, usage,
/// assistantMessageEvent}`，且**剥掉 `partial`**。本实现目前只输出 `type` 与
/// 关键字段，事件类型与 `AgentEvent::kind()` 一致——完整投影未做，见 notes。
pub struct JsonLineSink {
    lines: std::sync::Mutex<Vec<String>>,
}

impl Default for JsonLineSink {
    fn default() -> Self {
        Self {
            lines: std::sync::Mutex::new(Vec::new()),
        }
    }
}

impl JsonLineSink {
    pub fn snapshot(&self) -> Vec<String> {
        self.lines
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

impl EventSink for NoopEventSink {
    fn message_update_snapshot(&self) -> pi_core::agent::MessageUpdateSnapshot {
        if crate::ext_tools::has_event("message_update") {
            pi_core::agent::MessageUpdateSnapshot::Full
        } else {
            pi_core::agent::MessageUpdateSnapshot::None
        }
    }

    print_before_provider_request!();

    /// text 模式不写事件流，但**必须**把 `message_end` 派发给扩展，并接受替换：
    /// `--print` 同样加载扩展（`pi-agent-resilience` 的看门狗复位、overflow 文案改写，
    /// `pi-ai-summary` 的 token 累计都挂在这条事件上）。此前这里连派发都没有。
    fn message_end(&self, message: &pi_ai::message::Message) -> Option<pi_ai::message::Message> {
        crate::ext_tools::emit_message_end_replace(message)
    }

    fn emit(&self, event: AgentEvent) {
        crate::ext_tools::forward_extension_event_waited(&event);
    }
}

impl EventSink for JsonLineSink {
    fn message_update_snapshot(&self) -> pi_core::agent::MessageUpdateSnapshot {
        if crate::ext_tools::has_event("message_update") {
            pi_core::agent::MessageUpdateSnapshot::Full
        } else {
            pi_core::agent::MessageUpdateSnapshot::ToolCallStartOnly
        }
    }

    fn message_end(&self, message: &pi_ai::message::Message) -> Option<pi_ai::message::Message> {
        crate::ext_tools::emit_message_end_replace(message)
    }

    print_before_provider_request!();

    fn emit(&self, event: AgentEvent) {
        crate::ext_tools::forward_extension_event_waited(&event);
        // 投影失败**不静默吞掉**：写成一行带 `projectionError` 的记录，让问题可见
        // （TS 侧是直接抛错，见 `json-event.ts:23-30,52-54`）。
        let line = to_json_event_line(&event);
        if let Ok(mut guard) = self.lines.lock() {
            guard.push(line);
        }
    }
}
