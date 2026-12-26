//! rpc 的会话运行时：命令派发 + agent loop。
//!
//! **并发模型**（这是 S09b/S10/S11 的前提）：
//! - 主线程**只负责读 stdin 与派发**，`prompt` 立刻回响应后在**后台线程**跑；
//! - 后台线程与主线程共享：两个 `PendingQueue`（steer/follow_up）、取消令牌、
//!   消息账本、以及**一个加锁的 stdout**——事件与响应都经它写出，避免行交错；
//! - `abort` 取消当前运行的令牌；`steer`/`follow_up` 入队，由循环在自己的 turn 边界取
//!   （取法早已实现，见 `AgentLoop::run` 的两个回调）。
//!
//! 为什么必须这样：rpc 场景的脚本是"等到事件 → 发命令 → 继续等"，单线程顺序处理
//! stdin 会让运行期间的命令读不到，场景直接死等超时（S09b/S10/S11 就是这么被卡住的）。

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pi_ai::message::Message;
use pi_ai::Provider;
use pi_core::agent::{AgentEvent, EventSink, LoopConfig, PendingQueue};
use pi_core::prompt_templates::PromptTemplate;
use pi_core::skills::Skill;
use pi_core::tools::tool::Tool;
use pi_ext_host::handshake::CommandSpec;

use crate::rpc::{handle_line, RpcRuntime, RpcSessionState};

/// 主线程与后台运行线程共享的状态。
/// RPC 当前生效模型（`set_model` / `cycle_model` 会更新）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcCurrentModel {
    pub provider: String,
    pub model_id: String,
    pub context_window: u64,
    pub max_tokens: u64,
    pub reasoning: bool,
    pub api: String,
    pub supports_images: bool,
    pub instruction_role: Option<String>,
    pub available_thinking_levels: Vec<String>,
    pub model_json: serde_json::Value,
}

/// 压缩进行中的 RAII 标记（`get_state.isCompacting`）。
struct CompactingGuard<'a>(&'a AtomicBool);

impl<'a> CompactingGuard<'a> {
    fn new(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::SeqCst);
        Self(flag)
    }
}

impl Drop for CompactingGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// 回合后自动压缩的结果：`Retry` 表示溢出压缩成功且应继续该回合。
enum AutoCompactionOutcome {
    None,
    Retry(Vec<Message>),
}

/// 一条等待外部 RPC 客户端回答的扩展 UI 请求。
#[derive(Debug)]
pub struct PendingRpcUiRequest {
    pub title: String,
    pub sender: std::sync::mpsc::Sender<serde_json::Value>,
}

pub struct RpcShared {
    pub provider: std::sync::Mutex<Arc<dyn Provider>>,
    /// 当前工具集。可被 `pi.setActiveTools` 在运行期替换
    /// （ref `agent-session.ts:1279-1291`），因此放在锁里；每次 `run_prompt`
    /// 都读最新的那一份。
    pub tools: std::sync::Mutex<Vec<Arc<dyn Tool>>>,
    pub cwd: PathBuf,
    /// agent 配置目录（`get_commands` 的 `sourceInfo.baseDir` 用它，见 golden/S24b）。
    pub agent_dir: PathBuf,
    pub model: String,
    pub system: Option<String>,
    /// 组装出的系统提示段落（与 print 路径同源）；写会话的 system 条目要用它。
    pub sections: Vec<(String, String)>,
    /// 解析出的 api 标识（如 `openai-completions`）。**必须与 print 同源**：
    /// 此前 rpc 用 `api: String::new()`，事件里的 assistant 消息 `api` 是空串（S09a 的 B 层指出）。
    pub api: String,
    /// 已加载的技能（`/skill:` 展开用；ref `agent-session.ts:1649/1841` 与 print 共用）。
    pub skills: Vec<pi_core::skills::Skill>,
    /// 已加载的 prompt template（`/名字` 展开用；ref `agent-session.ts:1646-1651` 与 print 共用，
    /// 顺序为「先 `/skill:`、后模板」）。
    pub prompt_templates: Vec<pi_core::prompt_templates::PromptTemplate>,
    /// 是否推理模型（决定初始思考等级）。
    pub reasoning: bool,
    /// `settings.retry`（ref `getRetrySettings()`）：auto-retry 的次数与退避。
    pub retry: crate::settings::RetrySettings,
    /// OpenAI 侧 system 角色（`None` = `system`，推理模型且 provider 支持时 = `developer`）；
    /// 由 `main` 按 compat 算好传入（ref `openai-completions.ts:1225`）。
    pub instruction_role: Option<String>,
    /// 当前模型是否接受图片输入。
    pub supports_images: bool,
    /// `settings.images.blockImages`（ref `settings-manager.ts:1320-1322`，默认 false）。
    pub block_images: bool,
    /// 当前思考等级（`set_thinking_level` 会改它；`get_state` 会报它）。
    pub level: std::sync::Mutex<String>,
    /// `set_model` 的响应 `data`：**完整的模型对象**（golden/S16 实测含
    /// `id/name/api/provider/baseUrl/reasoning/input/cost/contextWindow/maxTokens`）。
    pub model_json: serde_json::Value,
    /// system 条目是否已写。**命令期建会话时不写**（golden/S16 的顺序），
    /// 首次运行时再写一次；所以需要这个标志避免重复。
    pub system_written: std::sync::Mutex<bool>,
    /// 组装出的系统提示段落（`LoopConfig` 用，决定 `message_start` 里的 `sections`）。
    pub system_sections: std::collections::BTreeMap<String, String>,
    pub max_tokens: u64,
    pub provider_name: String,
    /// 解析后的完整 settings（按当前模型解析 `compaction.modelOverrides`）。
    pub settings: crate::settings::Settings,
    /// 当前生效模型（`set_model`/`cycle_model` 更新；压缩配置按它解析）。
    pub current_model: std::sync::Mutex<RpcCurrentModel>,
    /// 模型的上下文窗口（压缩阈值判定要用）。
    pub context_window: u64,
    pub model_id: String,
    pub steering: Arc<PendingQueue>,
    pub follow_up: Arc<PendingQueue>,
    /// 队列取出模式（ref `getSteeringMode`/`getFollowUpMode`；运行期可改）。
    pub steering_mode: std::sync::Mutex<String>,
    pub follow_up_mode: std::sync::Mutex<String>,
    /// 正在运行的 `bash` 取消令牌（`abort_bash` 用）。
    pub bash_cancel: std::sync::Mutex<Option<tokio_util::sync::CancellationToken>>,
    /// 该模型可选的思考档位（ref `getSupportedThinkingLevels`；非推理模型只有 `off`）。
    pub available_thinking_levels: Vec<String>,
    /// 运行期开关：自动压缩（ref `setAutoCompactionEnabled`；初始值来自 settings）。
    pub auto_compaction_enabled: std::sync::atomic::AtomicBool,
    /// 运行期开关：自动重试（ref `setAutoRetryEnabled`）。
    pub auto_retry_enabled: std::sync::atomic::AtomicBool,
    /// `abort_retry` 用的取消令牌（只取消退避等待）。
    pub retry_cancel: std::sync::Mutex<Option<tokio_util::sync::CancellationToken>>,
    /// 当前运行的取消令牌；每次运行换一个新的。
    pub cancel: Mutex<tokio_util::sync::CancellationToken>,
    /// 已处理的消息（`get_state.messageCount`）。
    pub transcript: Mutex<Vec<Message>>,
    /// `get_state.messageCount` 缓存：`(path, count, size, mtime_nanos)`。
    /// `size/mtime` 为 `0` 表示“启动时 main 已算好初始投影计数、尚未绑定文件版本”，
    /// 首次取用时只记录当前版本不再重读；文件变更（append/compaction）后按元数据失效。
    pub message_count_cache: Mutex<Option<(PathBuf, usize, u64, u128)>>,
    /// 是否有运行在进行（`get_state.isStreaming`）。
    pub busy: AtomicBool,
    /// 是否正在压缩（`get_state.isCompacting`）。
    pub compacting: AtomicBool,
    /// 等待外部 RPC 客户端回答的 `extension_ui_request`。
    pub pending_ui_requests: Mutex<std::collections::HashMap<String, PendingRpcUiRequest>>,
    /// `busy` 状态变化的等待锁/条件变量（abort 不再 5ms sleep 轮询）。
    pub busy_lock: std::sync::Mutex<()>,
    pub busy_gate: std::sync::Condvar,
    /// 加锁的 stdout：事件行与响应行都从这里出，保证不交错。
    pub out: Mutex<Box<dyn Write + Send>>,
    /// 事件流的原子段闸门（P4-15 步骤 1）：agent 线程发出 `tool_execution_start` 后开段，
    /// 本线程的下一条事件（工具的首条进度上报）之后自动关段；期间**其他线程**（即 RPC 线程）
    /// 的写要等它结束。复刻 TS"RPC 命令处理只能发生在 agent await 点"的语义。
    pub section: pi_core::agent::section::SectionGate,
    pub runtime: Arc<tokio::runtime::Runtime>,
    /// 会话写入器（懒创建；`--no-session` 时为 `None` 且 `session_dir` 也为 `None`）。
    pub session: Mutex<Option<crate::session_writer::SessionWriter>>,
    pub session_dir: Option<PathBuf>,
    /// **启动时**固定的"当前会话文件"路径（`--continue`/`--resume` 载入的那份）。
    ///
    /// 为什么必须固定：`newest_session_file` 取目录里**字典序最大**的 `.jsonl`，而本进程
    /// 一建会话就会写出以时间戳开头的新文件（`2026-…` 排在 `seed.jsonl` 之后）⇒ 之后再去
    /// "找最新"就找不到 `--continue` 载入的种子了（S20c：事件侧 `toolsRemoved` 缺失即此）。
    pub loaded_session_path: Option<PathBuf>,
    /// **预生成**的会话（iso, id, path）；`--no-session` 时为 `None`。
    ///
    /// 与 TS 对齐：会话 id 与文件名在**启动时**确定，文件在首次写入时才创建——
    /// 所以 `get_state` 在写器还没建时也要报出它们（S35 暴露过这里的差异）。
    pub precomputed_session: Option<(String, String, std::path::PathBuf)>,
    /// 本轮的 system 消息是否要**当作新消息 announce**。
    ///
    /// 与 print 路径同规则：只有"会话**已存在**且里面没有 system"时为真（`--continue` 或
    /// `fork` 之后）。新建会话的首轮**不** announce system（TS 也是）。
    pub announce_system: std::sync::atomic::AtomicBool,
    /// 已经写进会话文件的消息条数（避免重复追加）。
    pub written: Mutex<usize>,
}

/// 按名字从**已知集合**里筛出活动工具（`pi.setActiveTools` 的核心规则）。
///
/// 与 ref `agent-session.ts:1283-1288` 一致：遍历入参、只在注册表里取到才推入，
/// 因此**顺序随入参**、未知名字静默忽略、重复名字会重复出现（ref 也如此）。
///
/// 抽成纯函数是为了能直接单测——`RpcShared` 的字段太多，测试里构造它不现实。
pub fn select_active_tools(known: &[Arc<dyn Tool>], names: &[String]) -> Vec<Arc<dyn Tool>> {
    names
        .iter()
        .filter_map(|name| known.iter().find(|tool| tool.name() == name).cloned())
        .collect()
}

/// 锁中毒时的兜底 provider：任何请求都返回明确错误（不让进程 panic）。
static POISONED_PROVIDER: std::sync::LazyLock<Arc<dyn Provider>> =
    std::sync::LazyLock::new(|| Arc::new(PoisonedProvider));

struct PoisonedProvider;

impl Provider for PoisonedProvider {
    fn stream<'a>(
        &'a self,
        _request: pi_ai::ProviderRequest,
    ) -> pi_ai::provider::BoxFuture<'a, Result<pi_ai::provider::Stream, pi_ai::ProviderError>> {
        Box::pin(async {
            Err(pi_ai::ProviderError::stream_error(
                "provider 状态锁中毒（内部错误）",
            ))
        })
    }
}

impl RpcShared {
    /// 当前生效模型（锁中毒时退回装配期字段）。
    pub fn current_model_state(&self) -> RpcCurrentModel {
        self.current_model.lock().map_or_else(
            |_| RpcCurrentModel {
                provider: self.provider_name.clone(),
                model_id: self.model_id.clone(),
                context_window: self.context_window,
                max_tokens: self.max_tokens,
                reasoning: self.reasoning,
                api: self.api.clone(),
                supports_images: self.supports_images,
                instruction_role: self.instruction_role.clone(),
                available_thinking_levels: self.available_thinking_levels.clone(),
                model_json: self.model_json.clone(),
            },
            |guard| guard.clone(),
        )
    }

    /// 设置 busy 状态；由忙转闲时唤醒等待者（abort / 并发观察者）。
    pub fn set_busy(&self, busy: bool) {
        self.busy.store(busy, Ordering::SeqCst);
        if !busy {
            let _guard = self
                .busy_lock
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            self.busy_gate.notify_all();
        }
    }

    /// 等到 busy 清除或超时；返回是否在时限内变为空闲。
    pub fn wait_until_idle(&self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let mut guard = self
            .busy_lock
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        while self.busy.load(Ordering::SeqCst) {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (next, _timeout) = self
                .busy_gate
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|error| error.into_inner());
            guard = next;
        }
        true
    }

    /// 按当前模型解析压缩设置（含 `compaction.modelOverrides`）。
    pub fn compaction_settings_current(&self) -> pi_core::agent::compaction::CompactionSettings {
        let model = self.current_model_state();
        self.settings
            .resolved_compaction_settings(&model.provider, &model.model_id)
    }

    /// 解析并切到另一个模型（ref `setModel`）：换 provider、上下文窗口、档位与模型对象。
    fn switch_model(
        &self,
        provider: &str,
        model_id: &str,
        source: &str,
    ) -> Result<serde_json::Value, String> {
        let path = self.agent_dir.join("models.json");
        let config = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str::<pi_ai::config::ModelsConfig>(&text)
                .map_err(|error| format!("models.json 解析失败：{error}"))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                pi_ai::config::ModelsConfig::default()
            }
            Err(error) => return Err(format!("{} 读取失败：{error}", path.display())),
        };
        let catalog = crate::runtime::load_builtin_catalog(&self.agent_dir);
        let resolved = config
            .resolve_with_catalog(provider, model_id, catalog.as_deref())
            .map_err(|_error| format!("Model not found: {provider}/{model_id}"))?;
        let built = crate::runtime::build_provider(&resolved, None)?;
        crate::runtime::apply_image_limits(&resolved);
        let model_json = crate::ext_tools::model_json(&resolved);
        let previous = self.current_model_state();
        let available_thinking_levels: Vec<String> = crate::thinking_selector::supported_levels(
            resolved.reasoning,
            resolved.thinking_level_map.as_ref(),
        )
        .into_iter()
        .map(str::to_string)
        .collect();
        if let Ok(mut guard) = self.provider.lock() {
            *guard = built;
        }
        if let Ok(mut guard) = self.current_model.lock() {
            *guard = RpcCurrentModel {
                provider: resolved.provider_name.clone(),
                model_id: resolved.model_id.clone(),
                context_window: resolved.context_window,
                max_tokens: resolved.max_tokens,
                reasoning: resolved.reasoning,
                api: resolved.api.clone(),
                supports_images: resolved.input_supported.iter().any(|kind| kind == "image"),
                instruction_role: resolved.instruction_role(),
                available_thinking_levels,
                model_json: model_json.clone(),
            };
        }
        // ref `agent-session.ts:2124-2135`：切模型后按每模型覆盖 → 全局默认 → 当前档位
        // 重新解析并 clamp 到新模型能力。
        let per_model = self
            .settings
            .model_thinking_levels
            .as_ref()
            .and_then(|map| map.get(&format!("{}/{}", resolved.provider_name, resolved.model_id)))
            .map(String::as_str);
        let current_level = self.level.lock().ok().map(|guard| guard.clone());
        let fallback_level = self
            .settings
            .default_thinking_level
            .as_deref()
            .or(current_level.as_deref());
        let next_level = crate::thinking_selector::resolve_thinking_level_with_map(
            None,
            None,
            per_model,
            fallback_level,
            resolved.reasoning,
            resolved.thinking_level_map.as_ref(),
        )
        .level;
        if let Ok(mut guard) = self.level.lock() {
            *guard = next_level;
        }
        // 扩展侧的 `ctx.model` 立刻跟着换（ref `types.ts:327` 是 Model 对象）。
        crate::ext_tools::set_ctx_model_object(
            &resolved.model_id,
            &resolved.provider_name,
            resolved.reasoning,
            resolved.context_window,
        );
        crate::ext_tools::emit_model_select_json(
            model_json.clone(),
            Some(previous.model_json),
            source,
        );
        Ok(model_json)
    }

    /// 可用模型清单（`get_available_models` / `cycle_model` 共用）。
    fn model_rows(&self) -> Vec<crate::list_models::ModelRow> {
        let models_json = std::fs::read_to_string(self.agent_dir.join("models.json")).ok();
        let catalog = crate::runtime::load_builtin_catalog(&self.agent_dir);
        let authenticated =
            crate::list_models::authenticated_providers(&self.agent_dir, models_json.as_deref());
        crate::list_models::collect_models(
            models_json.as_deref(),
            catalog.as_deref(),
            &authenticated,
        )
    }

    /// 取当前 provider 的 `Arc`（切模型后自动拿到新的）。
    fn provider(&self) -> Arc<dyn Provider> {
        match self.provider.lock() {
            Ok(guard) => Arc::clone(&guard),
            Err(_poisoned) => Arc::clone(&POISONED_PROVIDER),
        }
    }

    /// 把一次 `bash` 的结果写成 `bashExecution` 消息（ref `recordBashResult`）。
    ///
    /// 会话还没建时先建（ref 的 rpc 启动即有会话文件；pi-rs 是懒建）。
    fn append_bash_execution(&self, command: &str, value: &serde_json::Value, exclude: bool) {
        let message = Message::BashExecution {
            command: command.to_string(),
            output: value
                .get("output")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            exit_code: value.get("exitCode").and_then(serde_json::Value::as_i64),
            truncated: value
                .get("truncated")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            full_output_path: value
                .get("fullOutputPath")
                .and_then(serde_json::Value::as_str)
                .filter(|path| !path.is_empty())
                .map(str::to_string),
            cancelled: value
                .get("cancelled")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            timestamp: pi_core::timefmt::now_unix_millis(),
            exclude_from_context: Some(exclude),
            extra: serde_json::Map::new(),
        };
        self.with_writer(|writer| {
            if let Err(error) = writer.append_message(&message) {
                eprintln!("pi-rs: 写 bashExecution 失败：{error}");
            }
            // rpc 启动即视为"有会话"，所以这里强制落盘（会话文件是惰性创建的）。
            let _ = writer.flush_pending();
        });
    }

    /// `getSupportedThinkingLevels` 的 pi-rs 版：推理模型按 `thinkingLevelMap` 过滤，
    /// 非推理模型只有 `off`。
    fn thinking_levels(&self) -> Vec<String> {
        let current = self.current_model_state();
        if !current.reasoning {
            return vec!["off".to_string()];
        }
        current.available_thinking_levels
    }

    /// 当前工具集的快照（克隆 `Arc`，不持锁）。
    fn tools_snapshot(&self) -> Vec<Arc<dyn Tool>> {
        self.tools
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// 按名字替换活动工具集（`pi.setActiveTools`，ref `agent-session.ts:1279-1291`）。
    ///
    /// 上游按注册表筛：只保留注册表里存在的名字、顺序随入参。这里同样只保留
    /// **当前集合里已有**的那些（这就是本实现的"注册表"），未知名字静默忽略。
    pub fn set_active_tools(&self, names: &[String]) {
        if let Ok(mut guard) = self.tools.lock() {
            *guard = select_active_tools(&guard, names);
        }
    }

    /// 拿到（必要时创建）会话写入器并执行 `f`。`--no-session` 时返回 `None`。
    ///
    /// 抽出它是为了让 `set_thinking_level`/`set_model` 也能写条目——
    /// 这两条命令可能在**第一次运行之前**就被调用（golden/S16 就是先切换再 prompt）。
    /// 启动期就建好 writer（只建内存里的 header/前置条目，不落盘），让
    /// `set_session_file` 在 `session_start` 派发**之前**生效。
    ///
    /// F25：rpc 的 `session_start` 是启动期派发的，而 writer 原本懒创建 ⇒ 扩展在这个事件里
    /// `appendEntry` 拿不到路径（`p9_f11_entry_paths::rpc_entry_writes_append_entry` 一直 `#[ignore]`）。
    pub fn materialize_writer(&self) {
        let _ = self.with_writer(|_| ());
    }

    fn with_writer<R>(
        &self,
        f: impl FnOnce(&mut crate::session_writer::SessionWriter) -> R,
    ) -> Option<R> {
        let dir = self.session_dir.as_deref()?;
        let mut guard = self.session.lock().ok()?;
        if guard.is_none() {
            // F63/A：用**实时档位**（初值已在启动时按 ref `sdk.ts:230-254` 的
            // 完整链解析），不再写死 `medium` —— 否则设置里的 `defaultThinkingLevel`
            // 在 rpc 新建会话写 `thinking_level_change` 时不生效。
            let thinking =
                self.level
                    .lock()
                    .map(|guard| guard.clone())
                    .unwrap_or_else(|_poisoned| {
                        if self.current_model_state().reasoning {
                            "medium".to_string()
                        } else {
                            "off".to_string()
                        }
                    });
            let mut writer = match &self.precomputed_session {
                Some((iso, id, path)) => crate::session_writer::SessionWriter::create_precomputed(
                    dir,
                    &self.cwd,
                    &self.provider_name,
                    &self.model_id,
                    &thinking,
                    iso,
                    id,
                    path,
                )
                .ok()?,
                None => crate::session_writer::SessionWriter::create(
                    dir,
                    &self.cwd,
                    &self.provider_name,
                    &self.model_id,
                    &thinking,
                )
                .ok()?,
            };
            // **不在这里写 system 条目**：命令期只建会话；system 由首次运行时
            // `write_new_messages` 写（golden/S16 的顺序是 …切换条目、system、user…）。
            // F10：rpc 入口同样登记会话路径，否则 `pi.appendEntry` 的 sink 线程等不到路径。
            writer.set_chain(crate::ext_tools::session_chain());
            writer.sync_ctx_identity();
            crate::ext_tools::set_session_id(writer.session_id());
            // F28/S1：rpc 没有 system 条目，登记完会话即可派发 `session_start`。
            crate::ext_tools::flush_pending_session_start();
            *guard = Some(writer);
        }
        guard.as_mut().map(f)
    }

    /// 把本次运行新增的消息追加进会话文件。
    ///
    /// rpc 与 print 都必须落盘，否则差分器的 A 层永远是空的（这条是 S09b 暴露出来的）。
    fn write_new_messages(&self, transcript: &[Message]) {
        let Some(dir) = self.session_dir.as_deref() else {
            return;
        };
        let mut guard = match self.session.lock() {
            Ok(guard) => guard,
            Err(_) => return,
        };
        if guard.is_none() {
            // F63/N：实时档位（不再写死 `medium`，否则 rpc 建会话时
            // `defaultThinkingLevel` 不生效）。
            let thinking =
                self.level
                    .lock()
                    .map(|guard| guard.clone())
                    .unwrap_or_else(|_poisoned| {
                        if self.current_model_state().reasoning {
                            "medium".to_string()
                        } else {
                            "off".to_string()
                        }
                    });
            let created = match &self.precomputed_session {
                Some((iso, id, path)) => crate::session_writer::SessionWriter::create_precomputed(
                    dir,
                    &self.cwd,
                    &self.provider_name,
                    &self.model_id,
                    &thinking,
                    iso,
                    id,
                    path,
                ),
                None => crate::session_writer::SessionWriter::create(
                    dir,
                    &self.cwd,
                    &self.provider_name,
                    &self.model_id,
                    &thinking,
                ),
            };
            match created {
                Ok(writer) => {
                    if self.system.is_some() {
                        let mut writer = writer;
                        // 与 print 路径**同源**：组装的 sections + 四键 `toolsAdded`。
                        let snapshot = self.tools_snapshot();
                        let tools_added = pi_core::agent::tools_added_json(&snapshot);
                        let tools_added_raw = pi_core::agent::tools_added_raw(&snapshot);
                        if let Err(error) = writer.append_system_message(
                            &self.sections,
                            &tools_added,
                            &tools_added_raw,
                        ) {
                            eprintln!("pi-rs: 写 system 消息失败：{error}");
                        }
                        // **置位标志**：否则下面"命令期没写则补写"的分支会再写一遍
                        // （S09a 的 A 层立刻多出一条 message，6 → 7 行）。
                        if let Ok(mut written) = self.system_written.lock() {
                            *written = true;
                        }
                        *guard = Some(writer);
                    } else {
                        *guard = Some(writer);
                    }
                }
                Err(error) => {
                    eprintln!("pi-rs: 建会话失败：{error}");
                    return;
                }
            }
        }
        // **会话可能是命令期（`set_thinking_level`/`set_model`）已建好的**，
        // 那时没写 system 条目；这里补一次，并用标志防重。
        if self.system.is_some() {
            let mut need_system = false;
            if let Ok(mut written) = self.system_written.lock() {
                if !*written {
                    *written = true;
                    need_system = true;
                }
            }
            if need_system {
                if let Some(writer) = guard.as_mut() {
                    let snapshot = self.tools_snapshot();
                    let tools_added = pi_core::agent::tools_added_json(&snapshot);
                    let tools_added_raw = pi_core::agent::tools_added_raw(&snapshot);
                    if let Err(error) =
                        writer.append_system_message(&self.sections, &tools_added, &tools_added_raw)
                    {
                        eprintln!("pi-rs: 写 system 消息失败：{error}");
                    }
                }
            }
        }
        let already = self.written.lock().map(|guard| *guard).unwrap_or_default();
        if let Some(writer) = guard.as_mut() {
            for message in transcript.iter().skip(already) {
                if let Err(error) = writer.append_message(message) {
                    eprintln!("pi-rs: 写会话失败：{error}");
                    break;
                }
            }
        }
        let _ = &mut guard;
        if let Ok(mut guard) = self.written.lock() {
            *guard = transcript.len();
        }
    }

    /// 发一条 `queue_update`（`agent-session.ts:837-843` 的 `_emitQueueUpdate`）。
    pub fn emit_queue_update(&self) {
        self.write_line(&queue_update_json(
            &self.steering.texts(),
            &self.follow_up.texts(),
        ));
    }

    /// 写一行到 stdout（加锁 + flush）。
    ///
    /// 写之前先过原子段闸门：agent 线程正处于"`tool_execution_start` → 工具首条进度"之间时，
    /// 本线程在这里等（最长安全阀时间），避免把 `queue_update` 插进那一对事件里
    /// （S10 的顺序竞态，P4-15 步骤 1）。
    pub fn write_line(&self, line: &str) {
        if !self.section.wait() {
            // 安全阀放行（P4-15 步骤 2.5）：有线程持有原子段超过时限（工具卡住、或首次上报迟迟不来）。
            // 只记 stderr，不污染 stdout 的事件流；计数在 `SectionGate::valve_releases` 里可观测。
            eprintln!(
                "pi-rs: 事件流原子段超过安全阀时限，已放行写入（累计 {} 次）",
                self.section.valve_releases()
            );
        }
        if let Ok(mut out) = self.out.lock() {
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
        }
    }

    /// 跑一次 prompt（在后台线程里调用；阻塞到本次运行结束）。
    fn run_prompt(self: Arc<Self>, message: String) {
        // `pi.setActiveTools` 的待处理请求在这里落地：扩展在宿主线程改了它，
        // 本次（以及后续）run 用新的工具集（ref `agent-session.ts:1279-1291`）。
        if let Some(names) = crate::ext_tools::take_pending_active_tools() {
            self.set_active_tools(&names);
        }
        self.set_busy(true);
        crate::ext_tools::set_ctx_idle(false);
        let current_model = self.current_model_state();
        let token = tokio_util::sync::CancellationToken::new();
        crate::ext_tools::set_extension_cancel_token(Some(token.clone()));
        if let Ok(mut guard) = self.cancel.lock() {
            *guard = token.clone();
        }
        let mut agent_loop = pi_core::agent::AgentLoop::new(
            self.provider(),
            self.tools_snapshot(),
            Arc::new(SharedSink(self.clone())),
            LoopConfig {
                // 队列取出模式（运行期可被 `set_steering_mode`/`set_follow_up_mode` 改）。
                steering_mode: if self
                    .steering_mode
                    .lock()
                    .map(|guard| guard.as_str() == "all")
                    .unwrap_or(false)
                {
                    pi_core::agent::DrainMode::All
                } else {
                    pi_core::agent::DrainMode::OneAtATime
                },
                follow_up_mode: if self
                    .follow_up_mode
                    .lock()
                    .map(|guard| guard.as_str() == "all")
                    .unwrap_or(false)
                {
                    pi_core::agent::DrainMode::All
                } else {
                    pi_core::agent::DrainMode::OneAtATime
                },
                model: current_model.model_id.clone(),
                supports_images: current_model.supports_images,
                // `images.blockImages`（ref `settings-manager.ts:1320-1322`，默认 false）。
                block_images: self.block_images,
                api: current_model.api.clone(),
                provider: current_model.provider.clone(),
                session_id: Some(std::sync::Arc::new(|| {
                    Some(crate::ext_tools::provider_session_id())
                })),
                session_file: Some(std::sync::Arc::new(crate::ext_tools::session_file_path)),
                system: self.system.clone(),
                system_sections: self.system_sections.clone(),
                instruction_role: current_model.instruction_role.clone(),
                // **实时等级**（`set_thinking_level` 可能已改过）。
                reasoning_effort: if current_model.reasoning {
                    self.level.lock().ok().map(|guard| guard.clone())
                } else {
                    None
                },
                reasoning_model: current_model.reasoning,
                thinking_budgets: self.settings.thinking_budgets_for_request(),
                max_completion_tokens: current_model.max_tokens,
                announce_system: self
                    .announce_system
                    .load(std::sync::atomic::Ordering::Relaxed),
                // `toolsRemoved` 的差分依据：会话里最后一份已声明的工具（含 compaction 的
                // `systemMessage`）。读不到会话时为空 = 没有上一份。
                // **按 `--continue` 的同一规则取"当前会话"**：会话目录里最新的 `.jsonl`。
                // 不能用 `self.session`（写入器可能还没建）、也不能用 `with_writer`（它会
                // **新建**会话，读不到 `--continue` 载入的种子）——S20c 实测：会话文件里已有
                // `toolsRemoved`，事件载荷却没有，就是这两处取错了 `previous`。
                system_tools_previous: self
                    .current_session_file()
                    .and_then(|path| pi_core::session_io::SessionFile::read(&path).ok())
                    .map(|file| pi_core::agent::last_declared_tools(&file.entries))
                    .unwrap_or_default(),
                ..LoopConfig::default()
            },
        );
        agent_loop.cwd = self.cwd.clone();
        // `before_agent_start`（ref `agent-session.ts:1703`、`runner.ts:1312-1365`）。
        //
        // 此前**只有 print 路径派发**它（`print_mode.rs` 里那处），rpc 与 TUI 都没有
        // ——扩展的 `before_agent_start` 在常驻模式下完全不工作。这里补上，
        // 语义与 print 一致：`systemPrompt` 覆盖生效，返回的 `message` 以
        // `role:"custom"` 排在用户消息之后（ref `agent-session.ts:1724-1745`）。
        //
        // 顺带解决 `pi.setActiveTools` 的时序：该钩子里调用后，待处理变更在本函数
        // 开头已被取走（见上面的 `take_pending_active_tools`），所以下一个 prompt
        // 就用新工具集。
        let system_for_hooks = self.system.clone().unwrap_or_default();
        let before_start = crate::ext_tools::emit_before_agent_start(&message, &system_for_hooks);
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
        // **提示词前的压缩检查**（ref `agent-session.ts:1693-1698`，`skipAbortedCheck=false`；
        // 回合后那次是 `:1522`。两次共用同一份判定与执行，不另写一套）。
        // （提示词前检查已上移到命令处理内、写 ack 之前——见 `RuntimeBridge::prompt`。）
        let mut messages = self
            .transcript
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        // **只 announce 本轮的消息**：`announce_from` 是既有上下文的长度。
        // print 路径早就有这一句；rpc 路径原来没设（transcript 为空时 `0` 恰好也对，
        // 但 `--continue`/`fork` 之后上下文非空，会把旧消息当新消息发 `message_start`
        // ——S28 的 B 层第 10 行就是这么暴露的）。
        agent_loop.set_announce_from(messages.len());
        messages.push(Message::User {
            content: pi_ai::UserContent::Text(message),
            timestamp: pi_core::timefmt::now_unix_millis(),
            extra: serde_json::Map::new(),
        });
        if crate::ext_tools::has_pending_send_messages() {
            messages.extend(
                crate::ext_tools::take_pending_send_requests()
                    .into_iter()
                    .filter_map(|(text, deliver_as)| {
                        match crate::ext_tools::run_input_hooks(
                            &text,
                            "extension",
                            deliver_as.as_deref(),
                        ) {
                            crate::ext_tools::InputOutcome::Handled => None,
                            crate::ext_tools::InputOutcome::Transform(transformed) => {
                                Some(Message::User {
                                    content: pi_ai::UserContent::Text(transformed),
                                    timestamp: pi_core::timefmt::now_unix_millis(),
                                    extra: serde_json::Map::new(),
                                })
                            }
                            crate::ext_tools::InputOutcome::Continue => Some(Message::User {
                                content: pi_ai::UserContent::Text(text),
                                timestamp: pi_core::timefmt::now_unix_millis(),
                                extra: serde_json::Map::new(),
                            }),
                        }
                    }),
            );
        }
        // `before_agent_start` 返回的 custom 消息在 user（及 pending nextTurn）之后。
        messages.extend(crate::ext_tools::before_agent_start_custom_messages(
            &before_start.messages,
        ));

        // 消费后也要发 `queue_update`（ref `agent-session.ts:905/911`：从队列里移除该条时）。
        // golden/S10 的第 2 条 `queue_update` 就在 `turn_start` 之后、被 steer 那条消息的
        // `message_start` 之前——即**消费时**。闭包在循环里被调用，`write_line` 与其它事件
        // 共用同一把 stdout 锁，因此顺序自然正确。
        let mut run_input = messages;
        let mut latest_transcript: Vec<Message>;
        let mut settle_rounds = 0_u32;
        // 会话级 auto-retry 的已尝试次数（ref `_retryAttempt`）。
        let mut retry_attempt: u32 = 0;
        let mut overflow_recovered = false;
        loop {
            let steering_for_run = self.steering.clone();
            let follow_up_for_run = self.follow_up.clone();
            let run_result = self.runtime.block_on(agent_loop.run(
                run_input,
                &move |mode| steering_for_run.drain(mode),
                &move |mode| follow_up_for_run.drain(mode),
                &token,
            ));
            match run_result {
                Ok(transcript) => {
                    self.write_new_messages(&transcript);
                    if let Ok(mut guard) = self.transcript.lock() {
                        *guard = transcript.clone();
                    }
                    latest_transcript = transcript;
                    // 会话级 auto-retry（ref `agent-session.ts:3380-3410` 的 `_prepareRetry`）：
                    // 本回合以"可重试错误"收尾且未到上限时，退避后**重跑整轮**。
                    // print/TUI 已有；rpc 此前完全没有 ⇒ 常驻模式下瞬时故障一次就结束。
                    let retryable = latest_transcript
                        .last()
                        .is_some_and(|message| match message {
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
                    if retryable
                        && self.retry.enabled
                        && self.auto_retry_enabled.load(Ordering::SeqCst)
                        && retry_attempt < self.retry.max_retries
                        && !token.is_cancelled()
                    {
                        retry_attempt += 1;
                        let delay_ms = self.retry.delay_ms(retry_attempt);
                        let error_message = latest_transcript
                            .last()
                            .and_then(|message| match message {
                                Message::Assistant(assistant) => assistant.error_message.clone(),
                                Message::User { .. }
                                | Message::System { .. }
                                | Message::ToolResult { .. }
                                | Message::Custom { .. }
                                | Message::BashExecution { .. }
                                | Message::BranchSummary { .. }
                                | Message::CompactionSummary { .. } => None,
                            })
                            .unwrap_or_else(|| String::from("Unknown error"));
                        self.write_line(
                            &serde_json::json!({
                                "type": "auto_retry_start",
                                "attempt": retry_attempt,
                                "maxAttempts": self.retry.max_retries,
                                "delayMs": delay_ms,
                                "errorMessage": error_message,
                            })
                            .to_string(),
                        );
                        // 失败的那一轮留在原始历史里、但从投影里省略（ref `_omitRecoveryAttempt`）。
                        {
                            let mut guard = self.session.lock().ok();
                            if let Some(writer) = guard.as_mut().and_then(|guard| guard.as_mut()) {
                                if let Some(target) = writer.last_entry_id().map(str::to_string) {
                                    if let Ok(entry) = writer.append_context_edit(&target) {
                                        self.write_line(
                                            &serde_json::json!({
                                                "type": "entry_appended",
                                                "entry": entry,
                                            })
                                            .to_string(),
                                        );
                                    }
                                }
                            }
                        }
                        // 退避可被 abort 打断（ref 用 AbortController 包住 sleep）。
                        let sleep_token = token.clone();
                        let retry_token = tokio_util::sync::CancellationToken::new();
                        if let Ok(mut guard) = self.retry_cancel.lock() {
                            *guard = Some(retry_token.clone());
                        }
                        self.runtime.block_on(async {
                            tokio::select! {
                                () = tokio::time::sleep(std::time::Duration::from_millis(delay_ms)) => {}
                                () = sleep_token.cancelled() => {}
                                () = retry_token.cancelled() => {}
                            }
                        });
                        if retry_token.is_cancelled() {
                            // `abort_retry`：放弃这次退避（不再重跑本回合）。
                            break;
                        }
                        let mut next_input = latest_transcript.clone();
                        next_input.pop();
                        run_input = next_input;
                        continue;
                    }
                    if retry_attempt > 0 && !retryable {
                        self.write_line(
                            &serde_json::json!({
                                "type": "auto_retry_end",
                                "success": true,
                                "attempt": retry_attempt,
                            })
                            .to_string(),
                        );
                        retry_attempt = 0;
                    } else if retry_attempt > 0 && retryable {
                        self.write_line(
                            &serde_json::json!({
                                "type": "auto_retry_end",
                                "success": false,
                                "attempt": retry_attempt,
                                "finalError": latest_transcript
                                    .last()
                                    .and_then(|message| match message {
                                        Message::Assistant(assistant) => assistant.error_message.clone(),
                                        Message::User { .. }
                                        | Message::System { .. }
                                        | Message::ToolResult { .. }
                                        | Message::Custom { .. }
                                        | Message::BashExecution { .. }
                                        | Message::BranchSummary { .. }
                                        | Message::CompactionSummary { .. } => None,
                                    }),
                            })
                            .to_string(),
                        );
                        retry_attempt = 0;
                    }
                }
                Err(error) => {
                    self.write_line(
                        &crate::rpc::response_error(None, "prompt", &error.to_string()).to_string(),
                    );
                    break;
                }
            }
            match self.maybe_auto_compact(&crate::auto_compaction::LineSink(std::sync::Arc::clone(
                &self,
            ))) {
                AutoCompactionOutcome::Retry(messages) => {
                    if !overflow_recovered && !token.is_cancelled() {
                        // ref `agent-session.ts:2693-2696`：溢出压缩成功后重跑该回合
                        // （不再发新的 user 消息，也不进入 agent_before_settle 收尾）。
                        overflow_recovered = true;
                        retry_attempt = 0;
                        agent_loop.set_announce_from(messages.len());
                        run_input = messages;
                        continue;
                    }
                }
                AutoCompactionOutcome::None => {}
            }
            if token.is_cancelled() {
                break;
            }
            let settle = crate::ext_tools::emit_agent_before_settle_with_messages(
                crate::ext_tools::boundary_outcome(&latest_transcript),
                &latest_transcript,
            );
            if token.is_cancelled() {
                break;
            }
            let settle_messages = if settle.entries.is_empty() {
                Vec::new()
            } else {
                match crate::ext_tools::boundary_entries_to_messages(&settle.entries) {
                    Some(messages) => messages,
                    None => {
                        self.write_line(
                            &serde_json::json!({
                                "type": "extension_error",
                                "extensionPath": "<boundary>",
                                "event": "agent_before_settle",
                                "error": "Invalid boundary entries",
                            })
                            .to_string(),
                        );
                        Vec::new()
                    }
                }
            };
            // 边界草稿无论是否续跑都要提交到会话（ref `_commitBoundaryDrafts`）。
            if !settle_messages.is_empty() {
                self.with_writer(|writer| {
                    for message in &settle_messages {
                        if let Err(error) = writer.append_message(message) {
                            eprintln!("pi-rs: 写 settle custom_message 失败：{error}");
                            break;
                        }
                    }
                });
                if let Ok(mut transcript) = self.transcript.lock() {
                    transcript.extend(settle_messages.clone());
                }
                latest_transcript.extend(settle_messages);
                if let Ok(mut written) = self.written.lock() {
                    *written = latest_transcript.len();
                }
            }
            if !settle.should_continue || settle_rounds >= 8 {
                break;
            }
            if matches!(latest_transcript.last(), None | Some(Message::Assistant(_))) {
                // ref `_runBeforeSettleBoundary`：continue=true 但最终上下文以 assistant
                // 结尾（没有可续跑模型上下文）时报告错误并 settle。
                self.write_line(
                    &serde_json::json!({
                        "type": "extension_error",
                        "extensionPath": "<boundary>",
                        "event": "agent_before_settle",
                        "error": "agent_before_settle requested continuation without runnable model context",
                    })
                    .to_string(),
                );
                break;
            }
            agent_loop.set_announce_from(latest_transcript.len());
            run_input = latest_transcript.clone();
            settle_rounds += 1;
        }
        // 一次 run 结束的收尾事件（`agent-session.ts:171` 的 `{ type: "agent_settled" }`）。
        // runner 的 rpc 完成判据就是"等到 N 条 agent_settled"，缺了它会一直等到超时。
        // 同时派发给扩展（ref `agent-session.ts:875-876`：**先** await `_emitExtensionEvent`，
        // **再**写协议行）。这里必须用"等 handler 完成"的通道，否则队列线程会把事件排到
        // 协议行之后，客户端看到 `agent_settled` 时扩展还没处理完。
        crate::ext_tools::emit_event_wait(
            "agent_settled",
            serde_json::json!({ "type": "agent_settled" }),
        );
        self.write_line("{\"type\":\"agent_settled\"}");
        self.set_busy(false);
        crate::ext_tools::set_ctx_idle(true);
        crate::ext_tools::set_extension_cancel_token(None);
    }
}

impl RpcShared {
    /// 当前生效会话文件：优先当前写入器，其次启动时载入的路径。
    #[must_use]
    pub fn current_session_file(&self) -> Option<PathBuf> {
        if let Ok(guard) = self.session.lock() {
            if let Some(writer) = guard.as_ref() {
                return Some(writer.path().to_path_buf());
            }
        }
        self.loaded_session_path.clone()
    }

    /// 提示词**之前**的压缩检查（ref `agent-session.ts:1693-1698`）。
    ///
    /// 与回合后那次（`:1522`）共用 `overflow_outcome`/`threshold_outcome` 与
    /// `perform_auto_compaction`；区别只有 `skip_aborted_check`（这里传 `false`：被中止的回合
    /// 不会走到回合后检查，所以要在提示词前接住它）。
    fn maybe_pre_prompt_compact(&self, sink: &dyn pi_core::agent::EventSink) {
        let Some(path) = self.current_session_file() else {
            return;
        };
        let Ok(file) = pi_core::session_io::SessionFile::read(&path) else {
            return;
        };
        let assistant = file.entries.iter().rev().find_map(|entry| {
            if let pi_core::session::SessionEntry::Message {
                message: Message::Assistant(assistant),
                ..
            } = entry
            {
                Some((**assistant).clone())
            } else {
                None
            }
        });
        let Some(assistant) = assistant else {
            return;
        };
        let current = self.current_model_state();
        let compaction = self.compaction_settings_current();
        let config = crate::auto_compaction::CompactionConfig {
            settings: pi_core::agent::compaction::CompactionSettings {
                enabled: compaction.enabled
                    && self
                        .auto_compaction_enabled
                        .load(std::sync::atomic::Ordering::SeqCst),
                ..compaction
            },
            context_window: current.context_window,
            model: current.model_id,
            model_provider: current.provider,
            model_max_tokens: current.max_tokens,
            model_reasoning: current.reasoning,
            thinking_level: self.level.lock().ok().map(|level| level.clone()),
        };
        let Some(plan) =
            crate::auto_compaction::auto_compaction_plan(&file.entries, &config, &assistant, false)
        else {
            return;
        };
        let _compacting = CompactingGuard::new(&self.compacting);
        self.write_line(
            &serde_json::json!({"type": "compaction_start", "reason": plan.reason}).to_string(),
        );
        let provider = self.provider();
        let runtime = std::sync::Arc::clone(&self.runtime);
        let outcome = {
            let Ok(mut guard) = self.session.lock() else {
                return;
            };
            let Some(writer) = guard.as_mut() else {
                return;
            };
            runtime.block_on(crate::auto_compaction::perform_auto_compaction(
                &file.entries,
                &config,
                None,
                Some(plan.reason),
                plan.will_retry,
                Some(sink),
                provider.as_ref(),
                writer,
            ))
        };
        match outcome {
            Ok(Some(run)) => {
                // **压缩后的上下文要交给本轮**（与 print 路径同规则）：否则提示词请求里仍是
                // 压缩前的消息（golden/S13g 的 C 层首差即此）。`written` 同步成新条数。
                if let Ok(mut guard) = self.transcript.lock() {
                    *guard = run.messages.clone();
                }
                // **注意语义差异**：rpc 路径的 `written` = `transcript.len()`（见本函数末尾），
                // **不是** print 路径的 `1 + initial_messages.len()`（那里 +1 是 system 条目）。
                // 我第一版按 print 的语义写了 `1 +`，于是跳过一条、A/B 都对不上。
                if let Ok(mut guard) = self.written.lock() {
                    *guard = run.messages.len();
                }
                self.write_line(
                    &serde_json::json!({
                        "type": "compaction_end", "reason": plan.reason,
                        "result": run.result_event, "aborted": false, "willRetry": plan.will_retry,
                    })
                    .to_string(),
                );
            }
            Ok(None) => {}
            Err(error) => self.write_line(
                &serde_json::json!({
                    "type": "compaction_end", "reason": plan.reason, "aborted": false,
                    "willRetry": false, "errorMessage": error,
                })
                .to_string(),
            ),
        }
    }

    /// 回合结束后的自动压缩（print 路径的同名逻辑见 `print_mode`；判定与摘要调用都复用
    /// `crate::auto_compaction`）。写 `compaction_start`/`compaction_end` 事件，不改 rpc 响应。
    fn maybe_auto_compact(&self, sink: &dyn pi_core::agent::EventSink) -> AutoCompactionOutcome {
        let Some(assistant) = self.transcript.lock().ok().and_then(|guard| {
            guard.iter().rev().find_map(|message| {
                if let Message::Assistant(assistant) = message {
                    Some(assistant.clone())
                } else {
                    None
                }
            })
        }) else {
            return AutoCompactionOutcome::None;
        };
        let current = self.current_model_state();
        let compaction = self.compaction_settings_current();
        let config = crate::auto_compaction::CompactionConfig {
            settings: pi_core::agent::compaction::CompactionSettings {
                enabled: compaction.enabled
                    && self
                        .auto_compaction_enabled
                        .load(std::sync::atomic::Ordering::SeqCst),
                ..compaction
            },
            context_window: current.context_window,
            model: current.model_id,
            model_provider: current.provider,
            model_max_tokens: current.max_tokens,
            model_reasoning: current.reasoning,
            thinking_level: self.level.lock().ok().map(|level| level.clone()),
        };
        if !config.settings.enabled {
            return AutoCompactionOutcome::None;
        }
        let Ok(mut guard) = self.session.lock() else {
            return AutoCompactionOutcome::None;
        };
        let Some(writer) = guard.as_mut() else {
            return AutoCompactionOutcome::None;
        };
        let Ok(file) = pi_core::session_io::SessionFile::read(writer.path()) else {
            return AutoCompactionOutcome::None;
        };
        let mut entries = file.entries.clone();
        let Some(plan) =
            crate::auto_compaction::auto_compaction_plan(&entries, &config, &assistant, true)
        else {
            return AutoCompactionOutcome::None;
        };
        if let Some(error_message) = plan.failure {
            // 溢出恢复已试过一次：ref 只发失败 `compaction_end`/`session_compact_failed`。
            crate::ext_tools::emit_session_compact_failed(
                plan.reason,
                Some(error_message),
                false,
                false,
                false,
            );
            self.write_line(
                &serde_json::json!({
                    "type": "compaction_end", "reason": plan.reason, "aborted": false,
                    "willRetry": false, "errorMessage": error_message,
                })
                .to_string(),
            );
            return AutoCompactionOutcome::None;
        }
        // `_omitRecoveryAttempt`（ref `agent-session.ts:1015-1031`）：对失败的助手消息
        // 写 `context_edit(replacement: null)`，让压缩有切点（golden/S13e）。
        let target = entries.iter().rev().find_map(|entry| {
            if let pi_core::session::SessionEntry::Message {
                id,
                message: Message::Assistant(assistant),
                ..
            } = entry
            {
                matches!(
                    assistant.stop_reason,
                    pi_ai::types::StopReason::Error | pi_ai::types::StopReason::Length
                )
                .then(|| id.clone())
            } else {
                None
            }
        });
        if let Some(target) = target {
            match writer.append_context_edit(&target) {
                Ok(entry) => {
                    if let Ok(parsed) =
                        serde_json::from_value::<pi_core::session::SessionEntry>(entry.clone())
                    {
                        entries.push(parsed);
                    }
                    self.write_line(
                        &serde_json::json!({
                            "type": "entry_appended",
                            "entry": entry,
                        })
                        .to_string(),
                    );
                }
                Err(error) => eprintln!("pi-rs: 写 context_edit 失败：{error}"),
            }
        }
        let has_cut_point =
            pi_core::agent::compaction::prepare_compaction(&entries, &config.settings)
                .ok()
                .flatten()
                .is_some();
        if !has_cut_point {
            return AutoCompactionOutcome::None;
        }
        let _compacting = CompactingGuard::new(&self.compacting);
        self.write_line(
            &serde_json::json!({"type": "compaction_start", "reason": plan.reason}).to_string(),
        );
        match self
            .runtime
            .block_on(crate::auto_compaction::perform_auto_compaction(
                &entries,
                &config,
                None,
                Some(plan.reason),
                plan.will_retry,
                Some(sink),
                self.provider().as_ref(),
                writer,
            )) {
            Ok(Some(run)) => {
                // 压缩后**换用重建出来的上下文**（ref 压缩后用投影重建 `agent.state.messages`；
                // 不换的话 `get_state.messageCount` 会停在压缩前，S20 的 B 层第 16 行即此）。
                if let Ok(mut guard) = self.transcript.lock() {
                    *guard = run.messages.clone();
                }
                if let Ok(mut written) = self.written.lock() {
                    *written = run.messages.len();
                }
                self.write_line(
                    &serde_json::json!({
                        "type": "compaction_end", "reason": plan.reason,
                        "result": run.result_event, "aborted": false, "willRetry": plan.will_retry,
                    })
                    .to_string(),
                );
                if plan.will_retry {
                    return AutoCompactionOutcome::Retry(run.messages);
                }
            }
            Ok(None) => {}
            Err(error) => {
                let message = if plan.reason == "overflow" {
                    format!("Context overflow recovery failed: {error}")
                } else {
                    format!("Auto-compaction failed: {error}")
                };
                self.write_line(
                    &serde_json::json!({
                        "type": "compaction_end", "reason": plan.reason, "aborted": false,
                        "willRetry": false, "errorMessage": message,
                    })
                    .to_string(),
                );
            }
        }
        AutoCompactionOutcome::None
    }
}

/// 把循环事件实时投影并写到共享 stdout。
struct SharedSink(Arc<RpcShared>);

impl SharedSink {
    /// 投影并写出**一条**事件（不含原子段的开关）。
    fn write_event(&self, event: AgentEvent) {
        if matches!(event, AgentEvent::QueueUpdate) {
            self.0.emit_queue_update();
            return;
        }
        // **直接写文本**：`to_json_event_line` 对 system 消息做了"原文拼接"（保键序），
        // 若再 `from_str` 成 `Value` 就会把顺序又排回去（这正是我第一版白改的原因）。
        self.0
            .write_line(&crate::print_mode::to_json_event_line(&event));
    }
}

impl EventSink for SharedSink {
    fn message_update_snapshot(&self) -> pi_core::agent::MessageUpdateSnapshot {
        if crate::ext_tools::has_event("message_update") {
            pi_core::agent::MessageUpdateSnapshot::Full
        } else {
            pi_core::agent::MessageUpdateSnapshot::ToolCallStartOnly
        }
    }

    /// `message_end` 的**替换**语义（ref `agent-session.ts:1093-1099`）：
    /// RPC 模式下同样要支持（扩展在 RPC 客户端里跑，宿主在本进程）。
    fn message_end(&self, message: &pi_ai::message::Message) -> Option<pi_ai::message::Message> {
        crate::ext_tools::emit_message_end_replace(message)
    }

    fn emit(&self, event: AgentEvent) {
        // 运行期事件统一由 `ext_tools::forward_extension_event` 派发（与 TUI/print 同源）。
        crate::ext_tools::forward_extension_event(&event);
        self.write_event(event);
        // 本线程的下一条事件写完 → 原子段结束（P4-15 步骤 1）；没开段时是空操作。
        self.0.section.end_if_owner();
    }

    fn emit_opening_section(&self, event: AgentEvent) {
        // 先开段、再写，写完后**不**关段：段持续到本线程的下一条事件（工具的首条进度上报）。
        self.0.section.begin();
        // 与 `emit` 一样派发给扩展：`tool_execution_start` 走的就是这条通道，
        // 漏掉它 rpc 模式下扩展只能看到 `tool_execution_end`（F339 实测）。
        crate::ext_tools::forward_extension_event(&event);
        self.write_event(event);
    }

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

    /// TUI / rpc 路径的 `before_provider_request`（ref `sdk.ts:351-356`）。
    ///
    /// 这个 sink 此前**没有实现**它 ⇒ 交互与 rpc 模式下该事件从未派发过，
    /// 只有 `--print`/`--json` 的 sink 有（用户已装扩展的"请求计数"在 TUI 下恒为 0）。
    fn before_provider_request(
        &self,
        payload: serde_json::Value,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Option<serde_json::Value> {
        crate::ext_tools::transform_before_provider_request(payload, cancel)
    }

    /// TUI / rpc 路径的 `before_provider_headers`（ref `extensions/types.ts:723-729`）。
    fn before_provider_headers(&self, headers: &mut Vec<(String, String)>) {
        *headers = crate::ext_tools::transform_provider_headers(headers.clone());
    }

    fn after_provider_response(&self, status: u16, headers: &[(String, String)]) {
        crate::ext_tools::emit_after_provider_response(status, headers);
    }

    fn end_section(&self) {
        self.0.section.end_if_owner();
    }
}

/// 把扩展 UI 帧转成官方 RPC `extension_ui_request`。
pub fn ui_frame_json(frame: &pi_ext_host::client::UiFrame) -> Option<String> {
    use pi_ext_host::client::UiFrame;
    let (method, mut value) = match frame {
        UiFrame::Notify { message, kind } => (
            "notify",
            serde_json::json!({"message": message, "notifyType": kind}),
        ),
        UiFrame::SetStatus { key, text } => (
            "setStatus",
            serde_json::json!({"statusKey": key, "statusText": text}),
        ),
        UiFrame::SetWidget {
            key,
            lines,
            placement,
            ..
        } => (
            "setWidget",
            serde_json::json!({
                "widgetKey": key,
                "widgetLines": lines,
                "widgetPlacement": placement,
            }),
        ),
        UiFrame::SetTitle { title } => ("setTitle", serde_json::json!({"title": title})),
        UiFrame::SetToolsExpanded { expanded } => (
            "setToolsExpanded",
            serde_json::json!({"expanded": expanded}),
        ),
        UiFrame::SetEditorText { text, .. } => {
            ("set_editor_text", serde_json::json!({"text": text}))
        }
        _other => return None,
    };
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "type".to_string(),
            serde_json::json!("extension_ui_request"),
        );
        object.insert(
            "id".to_string(),
            serde_json::json!(uuid::Uuid::new_v4().to_string()),
        );
        object.insert("method".to_string(), serde_json::json!(method));
    }
    serde_json::to_string(&value).ok()
}

/// 主线程侧的入口。
pub struct RpcSession {
    shared: Arc<RpcShared>,
}

impl RpcSession {
    pub fn new(shared: Arc<RpcShared>) -> Self {
        Self { shared }
    }

    /// 处理一行命令；响应由本方法写出（`prompt` 先回响应，运行在后台继续）。
    pub fn handle(&self, line: &str) {
        if self.route_extension_ui_response(line) {
            return;
        }
        let mut runtime = RuntimeBridge {
            shared: self.shared.clone(),
        };
        let response = handle_line(line, &mut runtime);
        // 键序是判据的响应（`data.__orderedRaw`）：**自己拼字符串**，因为 `Value` 的对象
        // 是 BTreeMap（按键名排序）。顶层的键序照 TS 的 `JSON.stringify` **插入序**
        // （`rpc-mode.ts:64-73` 的 `{ type, command, id?, success, data? }`），
        // 不是字母序——`golden/S28` 实测是 `type, command, success, data`。
        // `data` 是 `__orderedRaw` 时用它的原文；否则按 `Value` 的紧凑序列化
        // （`data` 内部键序此时不再是判据，只有顶层是）。
        let ordered = response.get("data").and_then(|data| {
            data.get(crate::rpc::ORDERED_RAW_KEY)
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
                .or_else(|| Some(data.to_string()))
        });
        if let Some(raw) = ordered {
            let command = response
                .get("command")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let mut out = String::from("{\"type\":\"response\",\"command\":");
            out.push_str(&serde_json::Value::String(command.to_string()).to_string());
            if let Some(id) = response.get("id") {
                out.push_str(",\"id\":");
                out.push_str(&id.to_string());
            }
            out.push_str(",\"success\":true,\"data\":");
            out.push_str(&raw);
            out.push('}');
            self.shared.write_line(&out);
            return;
        }
        self.shared.write_line(&response.to_string());
    }
}

impl RpcSession {
    /// 处理外部客户端对 `extension_ui_request` 的应答；不是该类型时返回 `false`。
    fn route_extension_ui_response(&self, line: &str) -> bool {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            return false;
        };
        if value.get("type").and_then(serde_json::Value::as_str) != Some("extension_ui_response") {
            return false;
        }
        let id = value
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        if let Some(id) = id {
            let sender = self
                .shared
                .pending_ui_requests
                .lock()
                .ok()
                .and_then(|mut map| map.remove(&id).map(|pending| pending.sender));
            if let Some(sender) = sender {
                let _ = sender.send(value);
            }
        }
        true
    }
}

/// 把扩展的阻塞式 UI 询问桥接到 RPC 协议（`extension_ui_request` / `extension_ui_response`）。
pub fn start_ui_ask_bridge(
    shared: Arc<RpcShared>,
    ui_asks: std::sync::mpsc::Receiver<pi_ext_host::UiAsk>,
) {
    std::thread::spawn(move || {
        while let Ok(ask) = ui_asks.recv() {
            if ask.kind == "cancel" {
                let senders: Vec<std::sync::mpsc::Sender<serde_json::Value>> = shared
                    .pending_ui_requests
                    .lock()
                    .ok()
                    .map(|mut map| {
                        let ids: Vec<String> = map
                            .iter()
                            .filter(|(_id, pending)| pending.title == ask.title)
                            .map(|(id, _pending)| id.clone())
                            .collect();
                        ids.into_iter()
                            .filter_map(|id| map.remove(&id).map(|pending| pending.sender))
                            .collect()
                    })
                    .unwrap_or_default();
                for sender in senders {
                    let _ = sender.send(serde_json::json!({
                        "type": "extension_ui_response",
                        "cancelled": true,
                    }));
                }
                let _ = ask.reply.send(serde_json::Value::Null);
                continue;
            }
            let worker_shared = Arc::clone(&shared);
            std::thread::spawn(move || {
                let id = uuid::Uuid::new_v4().to_string();
                let (tx, rx) = std::sync::mpsc::channel();
                if let Ok(mut map) = worker_shared.pending_ui_requests.lock() {
                    map.insert(
                        id.clone(),
                        PendingRpcUiRequest {
                            title: ask.title.clone(),
                            sender: tx,
                        },
                    );
                }
                let mut request = serde_json::json!({
                    "type": "extension_ui_request",
                    "id": id,
                    "method": ask.kind,
                    "title": ask.title,
                });
                match ask.kind.as_str() {
                    "select" => {
                        request["options"] = serde_json::json!(ask.options);
                    }
                    "confirm" => {
                        request["message"] =
                            serde_json::json!(ask.message.clone().unwrap_or_default());
                    }
                    "input" if !ask.placeholder.is_empty() => {
                        request["placeholder"] = serde_json::json!(ask.placeholder);
                    }
                    "editor" if !ask.prefill.is_empty() => {
                        request["prefill"] = serde_json::json!(ask.prefill);
                    }
                    _other => {}
                }
                worker_shared.write_line(&request.to_string());
                let answer = match rx.recv_timeout(std::time::Duration::from_secs(300)) {
                    Ok(response) => rpc_ui_response_answer(&ask.kind, &response),
                    Err(_) => {
                        if let Ok(mut map) = worker_shared.pending_ui_requests.lock() {
                            map.remove(&id);
                        }
                        if ask.kind == "confirm" {
                            serde_json::Value::Bool(false)
                        } else {
                            serde_json::Value::Null
                        }
                    }
                };
                let _ = ask.reply.send(answer);
            });
        }
    });
}

fn rpc_ui_response_answer(kind: &str, response: &serde_json::Value) -> serde_json::Value {
    let cancelled = response
        .get("cancelled")
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    if cancelled {
        return if kind == "confirm" {
            serde_json::Value::Bool(false)
        } else {
            serde_json::Value::Null
        };
    }
    if kind == "confirm" {
        return serde_json::Value::Bool(
            response
                .get("confirmed")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
        );
    }
    response
        .get("value")
        .cloned()
        .unwrap_or(serde_json::Value::Null)
}

/// 把 `RpcRuntime` 的调用接到共享状态上。
struct RuntimeBridge {
    shared: Arc<RpcShared>,
}

/// 读磁盘上的会话文件为原始条目列表；尚未建会话时返回 None。
///
/// `get_tree`/`get_fork_messages` 都要它，所以抽出来共用。
/// 读会话文件：返回**解析后的条目**与**对应的原始行文本**（同序、同长度）。
///
/// 为什么要原始文本：`serde_json::from_str::<Value>` 会按字母序重排键，
/// 而 rpc 的树响应里 `entry` 必须保持文件里的原始键序（`golden/S28`）。
fn session_entries_raw(shared: &RpcShared) -> Option<(Vec<serde_json::Value>, Vec<String>)> {
    let path = match shared.session.lock() {
        Ok(guard) => guard.as_ref().map(|writer| writer.path().to_path_buf()),
        Err(_) => None,
    }?;
    let text = std::fs::read_to_string(&path).ok()?;
    // 剥 UTF-8 BOM（Windows 编辑器会加）：否则首行 `\u{FEFF}{…}` 解析失败、
    // 整个函数返回 None，rpc 的 `get_tree`/`get_entries` 会当作"没有会话"。
    let text = pi_core::session_io::SessionFile::strip_bom(&text);
    let mut entries = Vec::new();
    let mut raw_lines = Vec::new();
    for line in text.split('\n') {
        if line.trim().is_empty() {
            continue;
        }
        entries.push(serde_json::from_str::<serde_json::Value>(line).ok()?);
        raw_lines.push(line.to_string());
    }
    Some((entries, raw_lines))
}

/// 会话投影里的消息（= TS 的 `agent.state.messages`：含 system、已应用投影规则）。
/// 读不出来时返回 `None`（调用方退回 transcript）。
fn state_messages(shared: &RpcShared) -> Option<Vec<Message>> {
    let path = shared
        .session
        .lock()
        .ok()?
        .as_ref()
        .map(|writer| writer.path().to_path_buf())?;
    let file = pi_core::session_io::SessionFile::read(&path).ok()?;
    let projection = pi_core::agent::projection::build_session_projection(
        &file.entries,
        pi_core::agent::projection::LeafSelector::Unspecified,
    )
    .ok()?;
    Some(projection.messages)
}

/// 会话文件里的条目**连同其原始行文本**（保序用）。
///
/// 与 [`session_entries_raw`] 的区别：那个只返回解析后的 `Value`（键序已丢），这个把
/// 原始行一并带出来，供 rpc 响应"按原文拼"（`get_entries`）。
fn session_entries_with_raw(shared: &RpcShared) -> Option<Vec<(serde_json::Value, String)>> {
    let path = shared
        .session
        .lock()
        .ok()?
        .as_ref()
        .map(|writer| writer.path().to_path_buf())?;
    let text = std::fs::read_to_string(&path).ok()?;
    let mut out = Vec::new();
    for line in text.split('\n') {
        if line.trim().is_empty() {
            continue;
        }
        let value = serde_json::from_str::<serde_json::Value>(line).ok()?;
        out.push((value, line.to_string()));
    }
    Some(out)
}

/// 用户消息文本：`contentText(content, "")`（字符串原样；内容块只取 `text`，用 `""` 拼）。
pub(crate) fn message_text(entry: &serde_json::Value) -> String {
    match entry
        .get("message")
        .and_then(|message| message.get("content"))
    {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Array(blocks)) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(serde_json::Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        Some(serde_json::Value::Null) | None => String::new(),
        Some(_not_text) => String::new(),
    }
}

/// root→leaf 的条目路径（沿 `parentId` 上溯后反转）。`leaf` 为 `None` 时返回空
/// （TS 的 `buildSessionPath` 在 `leafId === null` 时返回 `[]`）。
pub(crate) fn branch_path(
    entries: &[serde_json::Value],
    leaf: Option<&str>,
) -> Vec<serde_json::Value> {
    let Some(leaf) = leaf else {
        return Vec::new();
    };
    let mut by_id: std::collections::HashMap<String, serde_json::Value> =
        std::collections::HashMap::new();
    for entry in entries {
        if let Some(id) = entry.get("id").and_then(serde_json::Value::as_str) {
            by_id.insert(id.to_string(), entry.clone());
        }
    }
    let mut path = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut current = Some(leaf.to_string());
    while let Some(id) = current {
        if !seen.insert(id.clone()) {
            break;
        }
        let Some(entry) = by_id.get(&id) else {
            break;
        };
        path.push(entry.clone());
        current = entry
            .get("parentId")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
    }
    path.reverse();
    path
}

/// 路径条目里的消息（**解析失败就报错**，不静默丢）。
pub(crate) fn path_messages(
    path: &[serde_json::Value],
) -> Result<Vec<pi_ai::message::Message>, String> {
    let mut out = Vec::new();
    for entry in path {
        if entry.get("type").and_then(serde_json::Value::as_str) != Some("message") {
            continue;
        }
        let Some(message) = entry.get("message").cloned() else {
            continue;
        };
        let parsed = serde_json::from_value::<pi_ai::message::Message>(message)
            .map_err(|error| format!("Failed to read forked message: {error}"))?;
        out.push(parsed);
    }
    Ok(out)
}

/// 按官方顺序生成 RPC 命令清单：扩展 → prompt → skill。
fn commands_json(
    agent_dir: &str,
    extensions: &[CommandSpec],
    templates: &[PromptTemplate],
    skills: &[Skill],
) -> serde_json::Value {
    let source_info = |path: &str| {
        serde_json::json!({
            "path": path,
            "source": "auto",
            "scope": "user",
            "origin": "top-level",
            "baseDir": agent_dir
        })
    };
    let mut commands: Vec<serde_json::Value> = vec![serde_json::json!({
        "name": "llama",
        "description": "Manage llama.cpp router models",
        "source": "extension",
        "sourceInfo": {
            "path": "<inline:llama.cpp>",
            "source": "inline",
            "scope": "temporary",
            "origin": "top-level"
        }
    })];
    for command in extensions {
        let mut item = serde_json::json!({
            "name": command.name,
            "source": "extension",
            "sourceInfo": command.source_info,
        });
        if let Some(description) = &command.description {
            item["description"] = serde_json::json!(description);
        }
        commands.push(item);
    }
    for template in templates {
        commands.push(serde_json::json!({
            "name": template.name,
            "description": template.description,
            "source": "prompt",
            "sourceInfo": source_info(&template.file_path)
        }));
    }
    for skill in skills {
        commands.push(serde_json::json!({
            "name": format!("skill:{}", skill.name),
            "description": skill.description,
            "source": "skill",
            "sourceInfo": source_info(&skill.file_path)
        }));
    }
    serde_json::json!({ "commands": commands })
}

impl RpcRuntime for RuntimeBridge {
    fn set_steering_mode(&mut self, mode: &str) -> Result<(), String> {
        if let Ok(mut guard) = self.shared.steering_mode.lock() {
            *guard = mode.to_string();
        }
        Ok(())
    }

    fn set_follow_up_mode(&mut self, mode: &str) -> Result<(), String> {
        if let Ok(mut guard) = self.shared.follow_up_mode.lock() {
            *guard = mode.to_string();
        }
        Ok(())
    }

    fn export_html(&mut self, output_path: &str) -> Result<serde_json::Value, String> {
        let source = self
            .shared
            .current_session_file()
            .ok_or_else(|| "No session to export".to_string())?;
        // 导出前把还没落盘的条目写出去（会话文件是惰性创建的）。
        self.shared.with_writer(|writer| {
            let _ = writer.flush_pending();
        });
        let target = if output_path.is_empty() {
            std::path::PathBuf::new()
        } else {
            std::path::PathBuf::from(output_path)
        };
        let path = crate::tui::export_branch_to_html(&source, &target)?;
        Ok(serde_json::json!({ "path": path.to_string_lossy().to_string() }))
    }

    fn cycle_model(&mut self) -> Result<Option<serde_json::Value>, String> {
        let rows = self.shared.model_rows();
        if rows.len() <= 1 {
            return Ok(None);
        }
        let current_model = self.shared.current_model_state();
        let current = rows.iter().position(|row| {
            row.provider == current_model.provider && row.id == current_model.model_id
        });
        let next = match current {
            Some(index) => rows[(index + 1) % rows.len()].clone(),
            None => rows
                .first()
                .cloned()
                .ok_or_else(|| "No models available".to_string())?,
        };
        let model_json = self
            .shared
            .switch_model(&next.provider, &next.id, "cycle")?;
        self.shared.with_writer(|writer| {
            if let Err(error) = writer.append_model_change(&next.provider, &next.id) {
                eprintln!("pi-rs: 写 model_change 失败：{error}");
            }
        });
        let thinking_level = self
            .shared
            .level
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|_| "off".to_string());
        Ok(Some(serde_json::json!({
            "model": model_json,
            "thinkingLevel": thinking_level,
            "isScoped": false,
        })))
    }

    fn available_models(&self) -> Result<serde_json::Value, String> {
        let agent_dir = &self.shared.agent_dir;
        let models_json = std::fs::read_to_string(agent_dir.join("models.json")).ok();
        let catalog = crate::runtime::load_builtin_catalog(agent_dir);
        let authenticated =
            crate::list_models::authenticated_providers(agent_dir, models_json.as_deref());
        let rows = crate::list_models::collect_models(
            models_json.as_deref(),
            catalog.as_deref(),
            &authenticated,
        );
        let config = models_json
            .as_deref()
            .and_then(|text| serde_json::from_str::<pi_ai::config::ModelsConfig>(text).ok())
            .unwrap_or_default();
        let models: Vec<serde_json::Value> = rows
            .into_iter()
            .filter_map(|row| {
                config
                    .resolve_with_catalog(&row.provider, &row.id, catalog.as_deref())
                    .ok()
                    .map(|resolved| crate::ext_tools::model_json(&resolved))
            })
            .collect();
        Ok(serde_json::json!(models))
    }

    fn bash(
        &mut self,
        command: &str,
        exclude_from_context: bool,
    ) -> Result<serde_json::Value, String> {
        // 1) 先派发 `user_bash`（ref `rpc-mode.ts:563-572`）：扩展给了完整结果就直接采用。
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        match crate::ext_tools::emit_user_bash(command, exclude_from_context, &cwd) {
            crate::ext_tools::UserBash::Failed => {
                return Err("user_bash handler failed".to_string());
            }
            crate::ext_tools::UserBash::Result(value) => {
                self.shared
                    .append_bash_execution(command, &value, exclude_from_context);
                return Ok(value);
            }
            crate::ext_tools::UserBash::None | crate::ext_tools::UserBash::Operations(_) => {}
        }
        // 2) 本地执行：走与 TUI `!` 相同的 BashTool。
        use pi_core::tools::tool::Tool as _;
        let current = self.shared.current_model_state();
        let level = self
            .shared
            .level
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|_poisoned| "off".to_string());
        let context = pi_core::tools::tool::ToolContext {
            cwd,
            session_id: Some(crate::ext_tools::provider_session_id()),
            session_file: self.shared.current_session_file(),
            provider: Some(current.provider),
            model: Some(current.model_id),
            thinking_level: Some(level),
        };
        let cancel = tokio_util::sync::CancellationToken::new();
        if let Ok(mut slot) = self.shared.bash_cancel.lock() {
            *slot = Some(cancel.clone());
        }
        let tool = pi_core::tools::bash::BashTool;
        let result = self.shared.runtime.block_on(tool.invoke_with_progress(
            serde_json::json!({ "command": command }),
            &context,
            &cancel,
            &|_partial| {},
        ));
        if let Ok(mut slot) = self.shared.bash_cancel.lock() {
            *slot = None;
        }
        let output: String = result
            .content
            .iter()
            .filter_map(|block| match block {
                pi_core::tools::tool::ToolResultBlock::Text { text } => Some(text.clone()),
                pi_core::tools::tool::ToolResultBlock::Image { .. } => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        let cancelled = cancel.is_cancelled();
        let truncated = result
            .details
            .as_ref()
            .and_then(|details| details.get("truncated"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let full_output_path = result
            .details
            .as_ref()
            .and_then(|details| details.get("fullOutputPath"))
            .and_then(|value| value.as_str())
            .filter(|path| !path.is_empty())
            .map(str::to_string);
        let mut value = serde_json::json!({
            "output": output,
            "cancelled": cancelled,
            "truncated": truncated,
            "fullOutputPath": full_output_path,
        });
        if let Some(exit_code) = result.exit_code {
            value["exitCode"] = serde_json::json!(exit_code);
        }
        self.shared
            .append_bash_execution(command, &value, exclude_from_context);
        Ok(value)
    }

    fn abort_bash(&mut self) -> Result<(), String> {
        if let Ok(guard) = self.shared.bash_cancel.lock() {
            if let Some(token) = guard.as_ref() {
                token.cancel();
            }
        }
        Ok(())
    }

    fn available_thinking_levels(&self) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!(self.shared.thinking_levels()))
    }

    fn cycle_thinking_level(&mut self) -> Result<Option<serde_json::Value>, String> {
        let levels = self.shared.thinking_levels();
        if levels.is_empty() {
            return Ok(None);
        }
        let current = self
            .shared
            .level
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|_poisoned| "off".to_string());
        let index = levels.iter().position(|level| *level == current);
        let next = match index {
            Some(index) => levels[(index + 1) % levels.len()].clone(),
            None => levels[0].clone(),
        };
        self.set_thinking_level(&next)?;
        Ok(Some(serde_json::json!({ "level": next })))
    }

    fn session_stats(&self) -> Result<serde_json::Value, String> {
        let path = self.shared.current_session_file();
        let Some(path) = path else {
            return Ok(crate::rpc_session::session_stats_json(None, None, &[]));
        };
        let file = pi_core::session_io::SessionFile::read(&path)
            .map_err(|error| format!("读取会话失败：{error}"))?;
        let session_id = crate::ext_tools::session_id();
        Ok(crate::rpc_session::session_stats_json(
            Some(&path),
            session_id.as_deref(),
            &file.entries,
        ))
    }

    /// 改名：写一条 `session_info`（与 TUI 的 `/rename` 同源，ref `session-manager` 的
    /// `setSessionName` ⇒ `appendSessionInfo`）。没有会话文件时不报错（ref 亦然）。
    fn set_auto_compaction(&mut self, enabled: bool) -> Result<(), String> {
        self.shared
            .auto_compaction_enabled
            .store(enabled, Ordering::SeqCst);
        Ok(())
    }

    fn set_auto_retry(&mut self, enabled: bool) -> Result<(), String> {
        self.shared
            .auto_retry_enabled
            .store(enabled, Ordering::SeqCst);
        if !enabled {
            self.abort_retry()?;
        }
        Ok(())
    }

    fn abort_retry(&mut self) -> Result<(), String> {
        if let Ok(guard) = self.shared.retry_cancel.lock() {
            if let Some(token) = guard.as_ref() {
                token.cancel();
            }
        }
        Ok(())
    }

    fn set_session_name(&mut self, name: &str) -> Result<(), String> {
        let path = self.shared.current_session_file();
        match path {
            Some(path) => crate::session_writer::append_session_info_to(&path, name).map(|_id| ()),
            None => Ok(()),
        }
    }

    fn commands(&self) -> serde_json::Value {
        commands_json(
            &self.shared.agent_dir.to_string_lossy(),
            &crate::ext_tools::command_specs(),
            &self.shared.prompt_templates,
            &self.shared.skills,
        )
    }

    fn prompt(&mut self, message: &str) -> Result<(), String> {
        self.prompt_with_streaming(message, None)
    }

    fn prompt_with_streaming(
        &mut self,
        message: &str,
        streaming_behavior: Option<&str>,
    ) -> Result<(), String> {
        // ref `agent-session.ts:1649/1841`：print 与 rpc **共用**同一 `/skill:` 展开路径；
        // 未命中 ⇒ 原样；读失败 ⇒ 按 ref `:1812-1819` 报错后原样放行。
        let message = match pi_core::skills::expand_skill_command(message, &self.shared.skills) {
            Ok(Some(expanded)) => expanded,
            Ok(None) => message.to_string(),
            Err((path, error)) => {
                eprintln!("Error: {error} ({path})");
                message.to_string()
            }
        };
        // ref `agent-session.ts:1646-1651`：**先 `/skill:`、后模板**，两者同一开关分支。
        let message = pi_core::prompt_templates::expand_prompt_template(
            &message,
            &self.shared.prompt_templates,
        );
        if crate::llama::parse_command(&message).is_some() {
            eprintln!("Warning: {}", crate::llama::non_tui_notice());
            return Ok(());
        }
        // P9 E3：扩展命令优先（ref `agent-session.ts:1615-1625`）。
        if crate::ext_tools::try_run_command(&message) {
            // 扩展命令可能用 `pi.sendUserMessage()` 启动一轮（例如 `/goal`）。
            // 宿主请求经会话 sink 异步入队，这里短暂等待首条消息后启动 run。
            let _ =
                crate::ext_tools::wait_for_pending_send_messages(std::time::Duration::from_secs(2));
            if let Some((first, deliver_as)) = crate::ext_tools::take_first_pending_send_request() {
                let busy = self.shared.busy.load(Ordering::SeqCst);
                let behavior = if busy { deliver_as.as_deref() } else { None };
                let transformed =
                    match crate::ext_tools::run_input_hooks(&first, "extension", behavior) {
                        crate::ext_tools::InputOutcome::Handled => None,
                        crate::ext_tools::InputOutcome::Transform(transformed) => Some(transformed),
                        crate::ext_tools::InputOutcome::Continue => Some(first),
                    };
                if let Some(first) = transformed {
                    if !busy {
                        let shared = self.shared.clone();
                        std::thread::spawn(move || shared.run_prompt(first));
                    } else {
                        // 忙时保留消息，交由正在运行的循环在下一个边界消费。
                        crate::ext_tools::requeue_first_pending_user_message(first);
                    }
                }
            }
            return Ok(());
        }
        let busy = self.shared.busy.load(Ordering::SeqCst);
        // ref `agent-session.ts:1633-1639`：仅运行中才把 streamingBehavior 透传给 input 事件。
        let hook_behavior = if busy { streaming_behavior } else { None };
        // P9 E2：`input` 钩子（ref `agent-session.ts:1553-1572`，rpc 的 source 是 `"rpc"`）。
        let message = match crate::ext_tools::run_input_hooks(&message, "rpc", hook_behavior) {
            crate::ext_tools::InputOutcome::Handled => return Ok(()),
            crate::ext_tools::InputOutcome::Transform(text) => text,
            crate::ext_tools::InputOutcome::Continue => message,
        };
        let message = message.as_str();
        if busy {
            // ref `agent-session.ts:1653-1666`：streamingBehavior 提供时入队，否则报错。
            if let Some(behavior) = streaming_behavior {
                let message = pi_core::agent::user_message(message);
                if behavior == "followUp" {
                    self.shared.follow_up.push(message);
                } else {
                    self.shared.steering.push(message);
                }
                self.shared.emit_queue_update();
                return Ok(());
            }
            // **文案逐字照 TS**（`agent-session.ts:1655-1657`）：
            // "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message."
            // 我此前自造了 "a run is already in progress"，被 golden/S16 的第 12 条指出。
            return Err(
                "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message."
                    .to_string(),
            );
        }
        // **提示词前的压缩检查必须在写 ack 之前同步完成**（ref `agent-session.ts:1693-1698`：
        // 它在 `prompt()` 内、`agent.continue()` 之前；golden/S13g 的事件流第 1 行就是
        // `compaction_start`，而 `response(prompt)` 在其后）。此前我把这一步放在后台线程里
        // （`run_prompt` → `maybe_pre_prompt_compact`）⇒ 永远晚于 ack（S13g 的 B 层首差即此）。
        self.shared
            .maybe_pre_prompt_compact(&crate::auto_compaction::LineSink(std::sync::Arc::clone(
                &self.shared,
            )));
        // 后台线程跑；**响应先回**（`rpc-types.ts:116-121` 的异步语义），事件随后陆续到。
        let shared = self.shared.clone();
        let message = message.to_string();
        std::thread::spawn(move || shared.run_prompt(message));
        Ok(())
    }
    fn steer(&mut self, message: &str) -> Result<(), String> {
        let busy = self.shared.busy.load(Ordering::SeqCst);
        let message =
            match crate::ext_tools::run_input_hooks(message, "rpc", busy.then_some("steer")) {
                crate::ext_tools::InputOutcome::Handled => return Ok(()),
                crate::ext_tools::InputOutcome::Transform(text) => text,
                crate::ext_tools::InputOutcome::Continue => message.to_string(),
            };
        self.shared
            .steering
            .push(pi_core::agent::user_message(&message));
        // 入队后发 `queue_update`（ref `agent-session.ts:1881` 的 `_emitQueueUpdate()`）。
        // golden/S10 里它排在 `response{steer}` **之前**（第 13 条 vs 第 14 条）——
        // 因为 push 与发事件都在响应写出之前完成。
        self.shared.emit_queue_update();
        Ok(())
    }
    fn follow_up(&mut self, message: &str) -> Result<(), String> {
        let busy = self.shared.busy.load(Ordering::SeqCst);
        let message =
            match crate::ext_tools::run_input_hooks(message, "rpc", busy.then_some("followUp")) {
                crate::ext_tools::InputOutcome::Handled => return Ok(()),
                crate::ext_tools::InputOutcome::Transform(text) => text,
                crate::ext_tools::InputOutcome::Continue => message.to_string(),
            };
        self.shared
            .follow_up
            .push(pi_core::agent::user_message(&message));
        // 同上（`agent-session.ts:1898`）。
        self.shared.emit_queue_update();
        Ok(())
    }
    fn set_thinking_level(&mut self, level: &str) -> Result<(), String> {
        // ref `rpc-mode.ts:499-502`：`session.setThinkingLevel(command.level)`。
        // 会话条目由 `session-manager.ts:1217` 写（golden/S16 的第 4 条 `thinking_level_change: high`）。
        if let Ok(mut guard) = self.shared.level.lock() {
            *guard = level.to_string();
        }
        // `thinking_level_select` 的派发在 `append_thinking_level_change` 内部
        // （TUI 与 rpc 共用那一处），这里不重复。
        // **会话级事件**：切换思考等级要发 `{"type":"thinking_level_changed","level":…}`
        // （ref `agent-session.ts:2269` 的 `this._emit({ type: "thinking_level_changed", level })`）。
        // golden/S16 的事件流第 1 条就是它，**排在该命令的 response 之前**。
        self.shared.write_line(&thinking_level_changed_json(level));
        self.shared.with_writer(|writer| {
            if let Err(error) = writer.append_thinking_level_change(level) {
                eprintln!("pi-rs: 写 thinking_level_change 失败：{error}");
            }
        });
        Ok(())
    }

    fn set_model(
        &mut self,
        provider: &str,
        model_id: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        // ref `rpc-mode.ts:472-480`：先解析模型，找不到报 `Model not found: provider/id`，
        // 找到了就**真的换 provider**（此前只校验当前那一个）。
        let model_json = self.shared.switch_model(provider, model_id, "set")?;
        // **即使模型没变也要写一条 `model_change`**（golden/S16 的第 5 条）：
        // `setModel` 是无条件写条目的。
        self.shared.with_writer(|writer| {
            if let Err(error) = writer.append_model_change(provider, model_id) {
                eprintln!("pi-rs: 写 model_change 失败：{error}");
            }
        });
        // 响应 `data` 是**完整模型对象**（`rpc-mode.ts:479` 的 `success(id, "set_model", model)`）。
        Ok(Some(model_json))
    }

    fn abort(&mut self) -> Result<(), String> {
        if let Ok(guard) = self.shared.cancel.lock() {
            guard.cancel();
        }
        // **必须等这一轮真的结束**：ref `rpc-mode.ts:428-431` 是
        // `await session.abort(); return success(id, "abort")`——响应因此排在
        // 该轮所有事件**之后**（golden/S09a 的 `response{command:"abort"}` 是第 14 条，最后一条）。
        // 我此前立即返回，响应排到了 `message_end` 之前（第 10 条）。
        let _ = self
            .shared
            .wait_until_idle(std::time::Duration::from_secs(30));
        Ok(())
    }
    /// 会话树：形状 `{tree, leafId}`，节点 `{entry, children}`。
    ///
    /// 直接读**磁盘上的会话文件**（含本次运行刚写的条目），按 `parentId` 组树；
    /// 文件不存在（尚未建会话）时返回空树。〔session-manager.ts:1522；rpc-mode.ts:651〕
    fn tree(&self) -> Result<serde_json::Value, String> {
        let Some((entries, _raw_lines)) = session_entries_raw(&self.shared) else {
            return Ok(serde_json::json!({"tree": [], "leafId": null}));
        };
        // `build_tree` 已经返回**排好键序的 JSON 字符串**（节点 `{entry, children}`
        // 也要保序），这里直接拼进 `data`，不再经过 `Value` 的字母序。
        let (tree, leaf_id) = pi_core::session_io::build_tree_with_raw(&entries, Some(&_raw_lines));
        // 键序取自 golden/S28 实测：`data` 是 `{"tree":…,"leafId":…}`。
        let leaf = match leaf_id {
            Some(id) => serde_json::Value::String(id),
            None => serde_json::Value::Null,
        };
        let ordered = format!("{{\"tree\":{},\"leafId\":{leaf}}}", tree);
        Ok(serde_json::json!({crate::rpc::ORDERED_RAW_KEY: ordered}))
    }

    /// `fork`：默认 `position:"before"` —— 选中条目必须是**用户消息**（否则同样报
    /// `Invalid entry ID for forking`），分叉出的新会话只含 root→`parentId` 的路径，
    /// 并**切为当前会话**；返回值里的 `text` 是选中消息的文本。
    /// 〔`agent-session-runtime.ts:262-334`；路径逻辑同 `buildSessionPath`；rpc `:613-620`〕
    fn fork(&self, entry_id: &str, position: &str) -> Result<serde_json::Value, String> {
        // ref `agent-session-runtime.ts:260-265`：先派发 `session_before_fork`，取消时
        // 即使 entryId 无效也返回 `{cancelled:true}`。
        if crate::ext_tools::emit_session_before_fork(entry_id, position) {
            return Ok(serde_json::json!({ "cancelled": true }));
        }
        let (entries, raw_lines) = session_entries_raw(&self.shared).unwrap_or_default();
        let Some(entry) = entries
            .iter()
            .find(|entry| entry.get("id").and_then(serde_json::Value::as_str) == Some(entry_id))
        else {
            return Err("Invalid entry ID for forking".to_string());
        };
        // `position` 默认 "before"：那要求选中的是**用户消息**，分叉出它之前的历史；
        // `position: "at"`（`clone` 用）直接以该条目为界，不要求角色。
        let (target_leaf, selected_text) = if position == "at" {
            (Some(entry_id.to_string()), String::new())
        } else {
            let is_user_message = entry.get("type").and_then(serde_json::Value::as_str)
                == Some("message")
                && entry
                    .get("message")
                    .and_then(|message| message.get("role"))
                    .and_then(serde_json::Value::as_str)
                    == Some("user");
            if !is_user_message {
                return Err("Invalid entry ID for forking".to_string());
            }
            (
                entry
                    .get("parentId")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                message_text(entry),
            )
        };
        let path = branch_path(&entries, target_leaf.as_deref());
        let messages = path_messages(&path)?;
        // 新会话文件：`<毫秒时间戳>_<新 id>.jsonl`。**数字开头**，因此排在既有
        // `session.jsonl` 之前——与 golden 的 A 层拼接顺序（run.mjs 按文件名 sort）一致。
        let dir = self
            .shared
            .session_dir
            .clone()
            .ok_or_else(|| "Failed to create forked session: no session dir".to_string())?;
        let previous = self.shared.current_session_file();
        let previous_text = previous
            .as_ref()
            .map(|path| path.to_string_lossy().to_string());
        let new_id = uuid::Uuid::now_v7().to_string();
        let stamp = pi_core::timefmt::now_unix_millis();
        let file = dir.join(format!("{stamp}_{new_id}.jsonl"));
        let mut extra = serde_json::Map::new();
        if let Some(previous) = &previous_text {
            extra.insert(
                "parentSession".to_string(),
                serde_json::Value::String(previous.clone()),
            );
        }
        let header = pi_core::session::SessionHeader {
            kind: "session".to_string(),
            version: Some(pi_core::session::CURRENT_SESSION_VERSION),
            id: new_id,
            timestamp: pi_core::timefmt::unix_millis_to_iso8601(stamp),
            cwd: Some(self.shared.cwd.to_string_lossy().to_string()),
            extra,
        };
        let mut text = serde_json::to_string(&header)
            .map_err(|error| format!("Failed to serialize session header: {error}"))?;
        // 条目要按**字段原始顺序**写：`Value` 的 `to_string` 会把键排成字母序，
        // 而 fork 之后的 `get_tree` 会把这些条目原样回吐，键序是判据。
        // 原文从 `raw_lines` 里按 id 找回（与 `entries` 同序）。
        let raw_by_id: std::collections::HashMap<&str, &str> = entries
            .iter()
            .zip(raw_lines.iter())
            .filter_map(|(entry, raw)| {
                entry
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .map(|id| (id, raw.as_str()))
            })
            .collect();
        for item in &path {
            text.push('\n');
            let raw = item
                .get("id")
                .and_then(serde_json::Value::as_str)
                .and_then(|id| raw_by_id.get(id).copied())
                .map(pi_core::session_io::compact_keep_order)
                .unwrap_or_else(|| item.to_string());
            text.push_str(&raw);
        }
        std::fs::write(&file, text)
            .map_err(|error| format!("Failed to write forked session: {error}"))?;
        // 切为当前会话：写器、已写条数、上下文消息；新文件里没有 system，所以要重置标记。
        let mut writer = crate::session_writer::SessionWriter::open(&file)?;
        // ref `teardownCurrent("fork", target)`：替换当前会话前派发 `session_shutdown`。
        crate::ext_tools::emit_session_shutdown("fork", Some(&file));
        // F155：**先把共享叶子改成新会话的**（fork 出来的路径最后一条），再挂 chain。
        // `set_chain` 只在共享叶子还是 `None` 时才用 `writer.last_id` 初始化；而在
        // fork 之前它早已被旧会话设过，于是后续 `append_*` 会拿**旧会话的叶子**当
        // `parentId`——`S28` 的第二次 `get_tree` 里那条 `thinking_level_change`
        // 指向一个不属于新会话的 id，树结构因此与 golden 不同。
        crate::ext_tools::set_ctx_leaf_id(
            path.last()
                .and_then(|entry| entry.get("id").and_then(serde_json::Value::as_str)),
        );
        // F11：分叉出的会话也要登记路径。
        writer.set_chain(crate::ext_tools::session_chain());
        writer.sync_ctx_identity();
        crate::ext_tools::set_session_id(writer.session_id());
        // 分叉出的会话也要补启动条目（与 `--continue` 启动时同样的规则：ref `sdk.ts:196`）。
        // golden/S28 实测：分叉后新会话是 `…, thinking_level_change, system, user, assistant`，
        // 且第二条 `get_tree` 的 `leafId` 就是它。
        // **只在路径里没有它时才补**（与 `--continue` 同规则，ref `sdk.ts:196`）：`clone` 常以
        // `thinking_level_change` 为叶子，复制过来的路径已含它，再补一条会多出一层
        // ——S29 的差分第 3 行抓到的就是这个。
        let has_thinking_level = path.iter().any(|entry| {
            entry.get("type").and_then(serde_json::Value::as_str) == Some("thinking_level_change")
        });
        if !has_thinking_level {
            // 同上：实时档位，而不是硬编码 `medium`。
            let level = self
                .shared
                .level
                .lock()
                .map(|guard| guard.clone())
                .unwrap_or_else(|_poisoned| {
                    if self.shared.reasoning {
                        "medium".to_string()
                    } else {
                        "off".to_string()
                    }
                });
            if let Err(error) = writer.append_thinking_level_change(&level) {
                return Err(format!("Failed to write thinking_level_change: {error}"));
            }
        }
        if let Ok(mut guard) = self.shared.session.lock() {
            *guard = Some(writer);
        }
        if let Ok(mut guard) = self.shared.written.lock() {
            // **`written` 数的是 transcript（只含 message）**，不是路径条目数——
            // 路径里还有 `thinking_level_change` 这类非消息条目。设成 `path.len()` 会多算，
            // 于是运行结束时 `write_new_messages` 用 `skip(already)` 跳过新写的 assistant
            // （S29 的 A 层"少一条"就是这么来的）。
            *guard = messages.len();
        }
        if let Ok(mut guard) = self.shared.transcript.lock() {
            *guard = messages;
        }
        if let Ok(mut guard) = self.shared.system_written.lock() {
            *guard = false;
        }
        // 分叉出的会话是"已存在的会话"且里面没有 system → 本轮的 system 要 announce。
        self.shared
            .announce_system
            .store(true, std::sync::atomic::Ordering::Relaxed);
        crate::ext_tools::emit_event(
            "session_start",
            crate::ext_tools::session_start_payload("fork", previous.as_deref()),
        );
        // `data` 的键序也是判据（`golden/S28`：`{"text":…,"cancelled":false}`）。
        let text_value = serde_json::Value::String(selected_text);
        let cancelled = serde_json::Value::Bool(false);
        let ordered = pi_core::session_io::ordered_object(&[
            ("text", &text_value),
            ("cancelled", &cancelled),
        ]);
        Ok(serde_json::json!({crate::rpc::ORDERED_RAW_KEY: ordered}))
    }

    /// `compact`：手动压缩（ref `agent-session.ts:2406-2550`）。
    ///
    /// P5-4a 覆盖 golden/S20 的**失败**路径：前一轮自动压缩已把最后一条变成 `compaction`
    /// ⇒ `prepareCompaction` 给不出方案 ⇒ ref `:2432-2436` 抛 `Already compacted` ⇒
    /// 事件 `compaction_start{reason:"manual"}` + `compaction_end{… errorMessage:"Compaction failed: Already compacted"}`，
    /// rpc 响应 `{success:false, error:"Already compacted"}`。
    ///
    /// **成功路径（发摘要请求、写条目、重建上下文）属 P5-4b**，这里明确报错、不假装成功。
    fn compact(&mut self, custom_instructions: Option<&str>) -> Result<serde_json::Value, String> {
        let _compacting = CompactingGuard::new(&self.shared.compacting);
        self.shared
            .write_line("{\"type\":\"compaction_start\",\"reason\":\"manual\"}");
        let entries = {
            // 锁中毒时按"读不到会话"处理（不 panic；禁令也要求非测试代码不得 expect）。
            let Ok(guard) = self.shared.session.lock() else {
                return Err("compact: session writer lock is poisoned".to_string());
            };
            let Some(writer) = guard.as_ref() else {
                return Err("compact: no session file".to_string());
            };
            let file = pi_core::session_io::SessionFile::read(writer.path())
                .map_err(|error| format!("Failed to read session: {error}"))?;
            file.entries.clone()
        };
        let settings = self.shared.compaction_settings_current();
        // ref `agent-session.ts:2429-2437`：先看能不能压；不能压要区分两种原因。
        let preparation = match pi_core::agent::compaction::prepare_compaction(&entries, &settings)
        {
            Ok(preparation) => preparation,
            Err(error) => {
                let message = error.to_string();
                self.shared
                    .write_line(&manual_compaction_end_line(&message));
                return Err(message);
            }
        };
        let Some(_preparation) = preparation else {
            let last_is_compaction = matches!(
                entries.last(),
                Some(pi_core::session::SessionEntry::Compaction { .. })
            );
            let message = if last_is_compaction {
                "Already compacted".to_string()
            } else {
                "Nothing to compact (session too small)".to_string()
            };
            self.shared
                .write_line(&manual_compaction_end_line(&message));
            return Err(message);
        };
        // 成功路径（ref `agent-session.ts:2406-2550`）：摘要请求**带自定义指令**（`:2429` 的
        // `compact(..., customInstructions, ...)`）→ 写 `compaction` 条目 → 用投影重建上下文。
        // 事件与 rpc 响应的形状取自 `golden/S20b`（TS 3 次稳定录制的基线）。
        let current = self.shared.current_model_state();
        let config = crate::auto_compaction::CompactionConfig {
            settings,
            context_window: current.context_window,
            model: current.model_id,
            model_provider: current.provider,
            model_max_tokens: current.max_tokens,
            model_reasoning: current.reasoning,
            thinking_level: self.shared.level.lock().ok().map(|level| level.clone()),
        };
        let provider = self.shared.provider();
        let runtime = std::sync::Arc::clone(&self.shared.runtime);
        let outcome = {
            let Ok(mut guard) = self.shared.session.lock() else {
                return Err("compact: session writer lock is poisoned".to_string());
            };
            let Some(writer) = guard.as_mut() else {
                return Err("compact: no session file".to_string());
            };
            runtime.block_on(crate::auto_compaction::perform_auto_compaction(
                &entries,
                &config,
                custom_instructions,
                Some("manual"),
                // 手动 `/compact` 不重跑回合（ref `:2515`/`:2534` 的手动路径都写死 false）。
                false,
                Some(&crate::auto_compaction::LineSink(std::sync::Arc::clone(
                    &self.shared,
                ))),
                provider.as_ref(),
                writer,
            ))
        };
        match outcome {
            Ok(Some(run)) => {
                // 压缩后换用重建出来的上下文（否则 `get_state.messageCount` 停在压缩前）。
                if let Ok(mut guard) = self.shared.transcript.lock() {
                    *guard = run.messages.clone();
                }
                self.shared.write_line(
                    &serde_json::json!({
                        "type": "compaction_end",
                        "reason": "manual",
                        "result": run.result_event,
                        "aborted": false,
                        "willRetry": false,
                    })
                    .to_string(),
                );
                Ok(run.result_event)
            }
            Ok(None) => {
                let message = "Nothing to compact (session too small)".to_string();
                self.shared
                    .write_line(&manual_compaction_end_line(&message));
                Err(message)
            }
            Err(error) => {
                self.shared.write_line(&manual_compaction_end_line(&error));
                Err(error)
            }
        }
    }

    /// `clear_queue`：清空两个队列并把**被清掉**的文本回给调用方，随后发一条 `queue_update`。
    /// 〔`rpc-mode.ts:433-435`；`agent-session.ts:2043-2051`〕
    fn clear_queue(&self) -> Result<serde_json::Value, String> {
        let steering = self.shared.steering.texts();
        let follow_up = self.shared.follow_up.texts();
        self.shared.steering.drain_all();
        self.shared.follow_up.drain_all();
        self.shared.emit_queue_update();
        Ok(serde_json::json!({"steering": steering, "followUp": follow_up}))
    }

    /// `switch_session`：打开**指定**会话文件并切过去。
    ///〔`rpc-mode.ts:605-611`；`agent-session-runtime.ts:203-217`〕
    fn switch_session(&self, session_path: &str) -> Result<serde_json::Value, String> {
        if session_path.is_empty() {
            return Err("Failed to switch session: no session path".to_string());
        }
        let path = std::path::PathBuf::from(session_path);
        // ref `switchSession`：先派发 `session_before_switch{reason:"resume", targetSessionFile}`，
        // 被取消时不读取目标文件、不切换会话。
        if crate::ext_tools::emit_session_before_switch("resume", Some(&path)) {
            return Ok(serde_json::json!({ "cancelled": true }));
        }
        let previous = self.shared.current_session_file();
        let file = pi_core::session_io::SessionFile::read(&path)
            .map_err(|error| format!("Failed to open session: {error}"))?;
        let transcript = file
            .transcript()
            .map_err(|error| format!("Failed to read session: {error}"))?;
        let has_system = file.has_system_message();
        let has_thinking_level = file
            .entries
            .iter()
            .any(|entry| entry.kind() == "thinking_level_change");
        let mut writer = crate::session_writer::SessionWriter::open(&path)
            .map_err(|error| format!("Failed to open session file: {error}"))?;
        // ref `teardownCurrent("resume", target)`：替换当前会话前派发 `session_shutdown`。
        crate::ext_tools::emit_session_shutdown("resume", Some(&path));
        // F11：rpc 的 resume/switch 同样要登记路径。
        writer.set_chain(crate::ext_tools::session_chain());
        writer.sync_ctx_identity();
        crate::ext_tools::set_session_id(writer.session_id());
        // 与 `--continue` 同规则：缺 `thinking_level_change` 才补（`sdk.ts:196`）。
        if !has_thinking_level {
            // 同上：实时档位。
            let level = self
                .shared
                .level
                .lock()
                .map(|guard| guard.clone())
                .unwrap_or_else(|_poisoned| {
                    if self.shared.reasoning {
                        "medium".to_string()
                    } else {
                        "off".to_string()
                    }
                });
            if let Err(error) = writer.append_thinking_level_change(&level) {
                return Err(format!("Failed to write thinking_level_change: {error}"));
            }
        }
        if let Ok(mut guard) = self.shared.session.lock() {
            *guard = Some(writer);
        }
        if let Ok(mut guard) = self.shared.transcript.lock() {
            *guard = transcript.clone();
        }
        if let Ok(mut guard) = self.shared.written.lock() {
            // **数的是消息数**（transcript），不是文件条目数——S29 的教训。
            *guard = transcript.len();
        }
        if let Ok(mut guard) = self.shared.system_written.lock() {
            *guard = has_system;
        }
        self.shared
            .announce_system
            .store(!has_system, std::sync::atomic::Ordering::Relaxed);
        crate::ext_tools::emit_event(
            "session_start",
            crate::ext_tools::session_start_payload("resume", previous.as_deref()),
        );
        Ok(serde_json::json!({"cancelled": false}))
    }

    /// `new_session`：在会话目录里**新建**一份会话并切过去——
    /// 复用正常启动时的建会话路径（`SessionWriter::create` 会写 header 与 `model_change`），
    /// 然后清空上下文与计数器（新会话是全新的）。
    /// 〔`rpc-mode.ts:437-444`；`agent-session-runtime.ts:227-230`〕
    fn new_session(&self) -> Result<serde_json::Value, String> {
        if crate::ext_tools::emit_session_before_switch("new", None) {
            return Ok(serde_json::json!({ "cancelled": true }));
        }
        let previous = self.shared.current_session_file();
        // 新会话沿用当前模型/档位，但使用全新的会话文件路径（懒写盘：不立刻创建文件）。
        let new_writer = match self.shared.session_dir.as_deref() {
            Some(dir) => {
                let current = self.shared.current_model_state();
                let level = self
                    .shared
                    .level
                    .lock()
                    .map(|guard| guard.clone())
                    .unwrap_or_else(|_poisoned| {
                        if self.shared.reasoning {
                            "medium".to_string()
                        } else {
                            "off".to_string()
                        }
                    });
                let mut writer = crate::session_writer::SessionWriter::create(
                    dir,
                    &self.shared.cwd,
                    &current.provider,
                    &current.model_id,
                    &level,
                )
                .map_err(|error| format!("Failed to create session: {error}"))?;
                crate::ext_tools::emit_session_shutdown("new", Some(writer.path()));
                crate::ext_tools::set_ctx_leaf_id(None);
                writer.set_chain(crate::ext_tools::session_chain());
                writer.sync_ctx_identity();
                crate::ext_tools::set_session_id(writer.session_id());
                Some(writer)
            }
            None => {
                crate::ext_tools::emit_session_shutdown("new", None);
                None
            }
        };
        if let Ok(mut guard) = self.shared.session.lock() {
            *guard = new_writer;
        }
        if let Ok(mut guard) = self.shared.transcript.lock() {
            guard.clear();
        }
        if let Ok(mut guard) = self.shared.written.lock() {
            *guard = 0;
        }
        if let Ok(mut guard) = self.shared.system_written.lock() {
            *guard = false;
        }
        self.shared
            .announce_system
            .store(false, std::sync::atomic::Ordering::Relaxed);
        crate::ext_tools::emit_event(
            "session_start",
            crate::ext_tools::session_start_payload("new", previous.as_deref()),
        );
        Ok(serde_json::json!({"cancelled": false}))
    }

    /// `get_messages`：把已物化的 transcript 作为 `{messages}` 返回。
    /// 〔`rpc-mode.ts:674-676`〕
    fn messages(&self) -> Result<serde_json::Value, String> {
        // TS 的 `get_messages` 返回的是 `agent.state.messages`——**含 system 那条**，且是
        // **投影后的**上下文（`--continue` 载入或压缩之后都如此）。transcript 是循环输入
        // （不含 system），所以这里优先用会话投影，读不到时才退回 transcript。
        let transcript =
            state_messages(&self.shared).unwrap_or_else(|| match self.shared.transcript.lock() {
                Ok(guard) => guard.clone(),
                Err(_) => Vec::new(),
            });
        let items: Vec<serde_json::Value> = transcript
            .iter()
            .filter_map(|message| serde_json::to_value(message).ok())
            .collect();
        Ok(serde_json::json!({"messages": items}))
    }

    /// `get_last_assistant_text`：在**已物化**的消息里从后往前找第一条 assistant，
    /// 跳过 `stopReason == "aborted"` 且内容为空的；没有则 `text` 键消失。
    /// 〔`rpc-mode.ts:656-658`；`agent-session.ts:3972-3984`〕
    fn last_assistant_text(&self) -> Result<serde_json::Value, String> {
        let transcript = match self.shared.transcript.lock() {
            Ok(guard) => guard.clone(),
            Err(_) => Vec::new(),
        };
        let mut found: Option<String> = None;
        for message in transcript.iter().rev() {
            let value = match serde_json::to_value(message) {
                Ok(value) => value,
                Err(_) => continue,
            };
            if value.get("role").and_then(serde_json::Value::as_str) != Some("assistant") {
                continue;
            }
            let empty = value
                .get("content")
                .and_then(|content| content.as_array())
                .map(Vec::is_empty)
                .unwrap_or(false);
            if value.get("stopReason").and_then(serde_json::Value::as_str) == Some("aborted")
                && empty
            {
                continue;
            }
            found = Some(message_text(&serde_json::json!({"message": value})));
            break;
        }
        Ok(match found {
            Some(text) => serde_json::json!({"text": text}),
            None => serde_json::json!({}),
        })
    }

    /// `get_entries`：全部条目（不含文件头），可选 `since` 只取其后的部分。
    /// 〔`rpc-mode.ts:638-648`；`session-manager.ts:1513-1515`〕
    fn entries(&self, since: Option<&str>) -> Result<serde_json::Value, String> {
        // **条目用会话行的原文拼进响应**：`serde_json::Map` 是 `BTreeMap`，解析后重建会把
        // 键序排成字母序（`details, firstKeptEntryId, fromHook, id, …`），而归一化工具按
        // **原文出现顺序**给 8 位短 id 编号 ⇒ `id` 与 `firstKeptEntryId` 的相对顺序一变，
        // 占位符编号就整体错位（golden/S20b、S20c 的差异即此）。与 `get_tree` 的
        // `ORDERED_RAW_KEY` 是同一套机制。
        let pairs = session_entries_with_raw(&self.shared).unwrap_or_default();
        let mut items: Vec<(serde_json::Value, String)> = pairs
            .into_iter()
            .filter(|(entry, _raw)| {
                entry.get("type").and_then(serde_json::Value::as_str) != Some("session")
            })
            .collect();
        if let Some(since) = since {
            let position = items.iter().position(|(entry, _raw)| {
                entry.get("id").and_then(serde_json::Value::as_str) == Some(since)
            });
            let Some(position) = position else {
                return Err(format!("Entry not found: {since}"));
            };
            items = items.split_off(position + 1);
        }
        // `leafId` 是**当前会话的叶子**（最后一条条目），不是过滤结果。
        let (leaf_entries, _leaf_raw) = session_entries_raw(&self.shared).unwrap_or_default();
        let leaf = leaf_entries
            .iter()
            .rev()
            .find_map(|entry| entry.get("id").and_then(serde_json::Value::as_str))
            .map(|id| serde_json::Value::String(id.to_string()).to_string())
            .unwrap_or_else(|| "null".to_string());
        let mut data = String::from("{\"entries\":[");
        for (index, (_entry, raw)) in items.iter().enumerate() {
            if index > 0 {
                data.push(',');
            }
            data.push_str(raw);
        }
        data.push_str("],\"leafId\":");
        data.push_str(&leaf);
        data.push('}');
        Ok(serde_json::json!({crate::rpc::ORDERED_RAW_KEY: data}))
    }

    /// `clone`：以当前叶子为界 fork（`position:"at"`）。
    fn clone_session(&self) -> Result<serde_json::Value, String> {
        let (entries, _raw) = session_entries_raw(&self.shared).unwrap_or_default();
        let leaf = entries
            .iter()
            .rev()
            .find_map(|entry| entry.get("id").and_then(serde_json::Value::as_str));
        let Some(leaf) = leaf else {
            return Err("Cannot clone session: no current entry selected".to_string());
        };
        // **`clone` 的响应只有 `cancelled`**（`rpc-mode.ts:627` 的 `success(id, "clone", { cancelled })`），
        // 不像 `fork` 还带 `text`——S29 的差分在这里抓到过一条多余的 `"text":""`。
        let mut result = self.fork(leaf, "at")?;
        // `fork` 的 `data` 现在是**已排好键序的原文**（`__orderedRaw`），
        // 所以不能再对 `Value` 做 `remove("text")`——那样只是把有序外壳留着、
        // `text` 仍在字符串里（`S29` 的 A 层抓到的就是这个）。
        // `clone` 的 `data` 只有 `{"cancelled":false}`（`rpc-mode.ts:627`）。
        if result.get(crate::rpc::ORDERED_RAW_KEY).is_some() {
            let cancelled = serde_json::Value::Bool(false);
            let ordered = pi_core::session_io::ordered_object(&[("cancelled", &cancelled)]);
            result = serde_json::json!({
                crate::rpc::ORDERED_RAW_KEY: ordered,
                "command": "clone",
            });
        }
        Ok(result)
    }

    /// `get_fork_messages`：可 fork 的用户消息列表。
    fn fork_messages(&self) -> Result<serde_json::Value, String> {
        let (entries, _raw) = session_entries_raw(&self.shared).unwrap_or_default();
        // 与 `tree` 同一套机制：响应顶层要按 TS 的插入序输出
        // （`{type, command, success, data}`），这里把 `data` 也交成有序原文。
        let data = serde_json::json!({"messages": pi_core::session_io::fork_messages(&entries)});
        Ok(serde_json::json!({
            crate::rpc::ORDERED_RAW_KEY: serde_json::to_string(&data).unwrap_or_default(),
        }))
    }

    fn state(&self) -> RpcSessionState {
        // `sessionFile`/`sessionId` 取自**已创建的会话写入器**（命令期可能已建）。
        // 写器已建 → 用真实文件；尚未建 → 用**启动时预生成**的值（TS 在文件写出前也会报）；
        // `--no-session` 两者都没有 → `null` / `""`。
        let (session_file, session_id) = match self.shared.session.lock() {
            Ok(guard) => match guard.as_ref() {
                Some(writer) => (
                    Some(writer.path().to_string_lossy().to_string()),
                    writer.header_id().unwrap_or_default(),
                ),
                None => match &self.shared.precomputed_session {
                    Some((_iso, id, path)) => {
                        (Some(path.to_string_lossy().to_string()), id.clone())
                    }
                    None => (None, String::new()),
                },
            },
            Err(_) => (None, String::new()),
        };
        RpcSessionState {
            session_file,
            session_id,
            model: Some(self.shared.current_model_state().model_json),
            thinking_level: self
                .shared
                .level
                .lock()
                .map(|guard| guard.clone())
                .unwrap_or_else(|_| "off".to_string()),
            auto_compaction_enabled: self.shared.auto_compaction_enabled.load(Ordering::SeqCst),
            is_streaming: self.shared.busy.load(Ordering::SeqCst),
            is_compacting: self.shared.compacting.load(Ordering::SeqCst),
            session_name: self
                .shared
                .session
                .lock()
                .ok()
                .and_then(|guard| guard.as_ref().and_then(|writer| writer.session_name()))
                .or_else(|| {
                    self.shared
                        .current_session_file()
                        .as_deref()
                        .and_then(crate::session_writer::session_name_from_path)
                }),
            steering_mode: self
                .shared
                .steering_mode
                .lock()
                .map(|guard| guard.clone())
                .unwrap_or_else(|_poisoned| "one-at-a-time".to_string()),
            follow_up_mode: self
                .shared
                .follow_up_mode
                .lock()
                .map(|guard| guard.clone())
                .unwrap_or_else(|_poisoned| "one-at-a-time".to_string()),

            // TS 的 `agent.state.messages` **含 system 那条**（golden/S20b：一轮后 3、两轮后 5），
            // 而 transcript 是不含 system 的循环输入 ⇒ 计数从**会话投影**取（与 `get_messages`
            // 同源；投影失败时退回 transcript 长度，不猜）。
            message_count: rpc_message_count(&self.shared),
            pending_message_count: self.shared.steering.len() + self.shared.follow_up.len(),
        }
    }
}

/// `queue_update` 的线上文本（纯函数，便于单测：不碰 stdout、不碰锁）。
pub fn queue_update_json(steering: &[String], follow_up: &[String]) -> String {
    serde_json::json!({
        "type": "queue_update",
        "steering": steering,
        "followUp": follow_up,
    })
    .to_string()
}

/// `thinking_level_changed` 的线上文本（纯函数；ref `agent-session.ts:2269`）。
pub fn thinking_level_changed_json(level: &str) -> String {
    serde_json::json!({ "type": "thinking_level_changed", "level": level }).to_string()
}

/// `set_model` 的校验（纯函数，**含失败路径**）。
///
/// ref `rpc-mode.ts:472-480`：找不到模型时报 `Model not found: provider/id`。
/// 本项目只配置了当前这一个 provider/model，按同样口径校验。
pub fn validate_set_model(
    provider: &str,
    model_id: &str,
    current_provider: &str,
    current_model_id: &str,
    current_model: &str,
) -> Result<(), String> {
    if provider != current_provider || (model_id != current_model_id && model_id != current_model) {
        return Err(format!("Model not found: {provider}/{model_id}"));
    }
    Ok(())
}

/// 手动压缩失败时的 `compaction_end` 行（ref `agent-session.ts:2537-2549`：
/// `errorMessage = "Compaction failed: " + message`，`aborted` 为假、`willRetry` 为假、无 `result`）。
fn manual_compaction_end_line(message: &str) -> String {
    serde_json::json!({
        "type": "compaction_end",
        "reason": "manual",
        "aborted": false,
        "willRetry": false,
        "errorMessage": format!("Compaction failed: {message}"),
    })
    .to_string()
}

/// `get_state.messageCount`：会话投影里的消息条数（含 system），与 TS 的
/// `agent.state.messages.length` 对齐。投影读不出来时退回 transcript 长度。
fn rpc_message_count(shared: &RpcShared) -> usize {
    let path = match shared.session.lock() {
        Ok(guard) => guard.as_ref().map(|writer| writer.path().to_path_buf()),
        Err(_) => None,
    };
    if let Some(path) = path {
        let stamp = std::fs::metadata(&path).ok().map(|meta| {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |since| since.as_nanos());
            (meta.len(), mtime)
        });
        if let Ok(mut cache) = shared.message_count_cache.lock() {
            if let Some((cached_path, count, size, nanos)) = cache.as_mut() {
                if *cached_path == path {
                    if *size == 0 && *nanos == 0 {
                        if let Some((file_size, file_mtime)) = stamp {
                            *size = file_size;
                            *nanos = file_mtime;
                        }
                        return *count;
                    }
                    if Some((*size, *nanos)) == stamp {
                        return *count;
                    }
                }
            }
        }
        if let Ok(file) = pi_core::session_io::SessionFile::read(&path) {
            if let Ok(projection) = pi_core::agent::projection::build_session_projection(
                &file.entries,
                pi_core::agent::projection::LeafSelector::Unspecified,
            ) {
                let count = projection.messages.len();
                if let Ok(mut cache) = shared.message_count_cache.lock() {
                    let (file_size, file_mtime) = stamp.unwrap_or((0, 0));
                    *cache = Some((path, count, file_size, file_mtime));
                }
                return count;
            }
        }
    }
    shared
        .transcript
        .lock()
        .map(|guard| guard.len())
        .unwrap_or_default()
}
/// 会话统计（ref `agent-session.ts:3804-3856` 的 `getSessionStats`）。
///
/// 口径照 ref：
/// - `totalMessages` 只数 `message` 条目；`userMessages`/`assistantMessages`/`toolResults`
///   按角色分；`toolCalls` 数 assistant 内容里的 `toolCall` 块。
/// - usage 来自 `usage` 条目、`compaction`/`branch_summary` 条目的 `usage` 字段，
///   **以及**每条 assistant 消息的 usage（ref 里两处都加）。
#[must_use]
pub fn session_stats_json(
    path: Option<&std::path::Path>,
    session_id: Option<&str>,
    entries: &[pi_core::session::SessionEntry],
) -> serde_json::Value {
    use pi_core::session::SessionEntry;
    let mut user_messages = 0_u64;
    let mut assistant_messages = 0_u64;
    let mut tool_results = 0_u64;
    let mut total_messages = 0_u64;
    let mut tool_calls = 0_u64;
    let mut tokens = [0_u64; 4];
    let mut cost = 0.0_f64;
    let mut add_usage = |usage: &serde_json::Value| {
        for (index, key) in ["input", "output", "cacheRead", "cacheWrite"]
            .iter()
            .enumerate()
        {
            tokens[index] += usage
                .get(*key)
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
        }
        cost += usage
            .get("cost")
            .and_then(|value| value.get("total").or_else(|| value.get("input")))
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(0.0);
    };
    for entry in entries {
        match entry {
            SessionEntry::Message { message, .. } => {
                total_messages += 1;
                match message {
                    Message::User { .. } => user_messages += 1,
                    Message::ToolResult { .. } => tool_results += 1,
                    Message::Assistant(assistant) => {
                        assistant_messages += 1;
                        tool_calls += assistant
                            .content
                            .iter()
                            .filter(|block| matches!(block, pi_ai::Content::ToolCall { .. }))
                            .count() as u64;
                        if let Ok(value) = serde_json::to_value(assistant.usage) {
                            add_usage(&value);
                        }
                    }
                    Message::System { .. }
                    | Message::Custom { .. }
                    | Message::BashExecution { .. }
                    | Message::BranchSummary { .. }
                    | Message::CompactionSummary { .. } => {}
                }
            }
            SessionEntry::Compaction { extra, .. } | SessionEntry::BranchSummary { extra, .. } => {
                if let Some(usage) = extra.get("usage") {
                    add_usage(usage);
                }
            }
            SessionEntry::Unknown(value) => {
                if value.get("type").and_then(serde_json::Value::as_str) == Some("usage") {
                    if let Some(usage) = value.get("usage") {
                        add_usage(usage);
                    }
                }
            }
            SessionEntry::ThinkingLevelChange { .. }
            | SessionEntry::ModelChange { .. }
            | SessionEntry::ContextEdit { .. }
            | SessionEntry::CustomMessage { .. } => {}
        }
    }
    let total = tokens.iter().sum::<u64>();
    serde_json::json!({
        "sessionFile": path.map(|path| path.to_string_lossy().to_string()),
        "sessionId": session_id,
        "userMessages": user_messages,
        "assistantMessages": assistant_messages,
        "toolCalls": tool_calls,
        "toolResults": tool_results,
        "totalMessages": total_messages,
        "tokens": {
            "input": tokens[0],
            "output": tokens[1],
            "cacheRead": tokens[2],
            "cacheWrite": tokens[3],
            "total": total,
        },
        "cost": cost,
    })
}

#[cfg(test)]
mod rpc_commands_tests {
    use super::commands_json;
    use pi_core::prompt_templates::PromptTemplate;
    use pi_core::skills::Skill;
    use pi_ext_host::handshake::CommandSpec;

    #[test]
    fn extensions_precede_templates_and_skills_with_full_source_info() {
        let extensions = [CommandSpec {
            name: "demo".to_string(),
            description: Some("Demo command".to_string()),
            scope: "u".to_string(),
            source_info: serde_json::json!({
                "path": "/agent/extensions/demo.mjs",
                "source": "local",
                "scope": "temporary",
                "origin": "top-level",
                "baseDir": "/agent/extensions"
            }),
        }];
        let templates = [PromptTemplate {
            name: "review".to_string(),
            content: "body".to_string(),
            description: "Review".to_string(),
            file_path: "/agent/prompts/review.md".to_string(),
        }];
        let skills = [Skill {
            name: "pdf".to_string(),
            description: "PDF helpers".to_string(),
            file_path: "/agent/skills/pdf/SKILL.md".to_string(),
            base_dir: "/agent/skills/pdf".to_string(),
            disable_model_invocation: false,
        }];
        let value = commands_json("/agent", &extensions, &templates, &skills);
        let commands = value["commands"].as_array().expect("commands");
        assert_eq!(commands.len(), 4);
        assert_eq!(commands[0]["name"], "llama");
        assert_eq!(commands[0]["sourceInfo"]["path"], "<inline:llama.cpp>");
        assert_eq!(commands[1]["name"], "demo");
        assert_eq!(commands[1]["source"], "extension");
        assert_eq!(
            commands[1]["sourceInfo"]["path"],
            "/agent/extensions/demo.mjs"
        );
        assert_eq!(commands[2]["name"], "review");
        assert_eq!(commands[2]["source"], "prompt");
        assert_eq!(commands[3]["name"], "skill:pdf");
        assert_eq!(commands[3]["source"], "skill");
    }

    #[test]
    fn missing_extension_description_is_omitted_like_typescript_undefined() {
        let extensions = [CommandSpec {
            name: "quiet".to_string(),
            description: None,
            scope: "t".to_string(),
            source_info: serde_json::json!({
                "path": "/tmp/quiet.mjs",
                "source": "local",
                "scope": "temporary",
                "origin": "top-level",
                "baseDir": "/tmp"
            }),
        }];
        let value = commands_json("/agent", &extensions, &[], &[]);
        assert!(value["commands"][1].get("description").is_none());
    }
}
