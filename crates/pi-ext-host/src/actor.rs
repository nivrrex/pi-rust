//! 宿主 actor：单线程持有 `ExtHost`，所有调用经 channel 串行化。
//!
//! 设计见 `notes/decisions.md` 的 "扩展宿主 actor 化"：宿主的 TCP/子进程句柄绑在创建它的
//! runtime 上，因此**必须**由一个长期存活的线程独占；调用方只持句柄，不 `block_on` 任何
//! 别人的 runtime。

use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::client::{ExtHost, HostError, HostOptions};

/// 一次调用的种类。
/// 批量工具行渲染结果：`(toolCallId, 行)`；`None` = 该行没有扩展接管。
///
/// 单独起名是给 `Cmd::RenderTool` 用的（clippy `type_complexity`）。
pub type ToolRowBatchResult = Result<Vec<(String, Option<Vec<String>>)>, HostError>;

/// 批量思考块折叠标签 + 折叠状态（`(label, hidden)`）。
///
/// `hidden` 是扩展跑完 `updateContent` 之后的实际值（`pi-ai-summary` 会在用户没有
/// 显式设置时把该行改成折叠）。单独起名是给 `Cmd::ThinkingLabels` 用的。
pub type ThinkingLabelRows = Vec<(Option<String>, bool)>;

enum Cmd {
    /// 排干"直连请求"的应答（F29/S5）：`custom_input` 走直连后，若此刻 actor 恰好空闲
    /// （没有 invoke 在读帧），应答就没人读 ⇒ 5s 超时。这条指令让 actor 主动读一轮。
    Drain,
    Emit {
        name: String,
        payload: Value,
        timeout: Duration,
        reply: Sender<Result<Value, HostError>>,
    },
    EmitValue {
        name: String,
        payload: Value,
        timeout: Duration,
        reply: Sender<Result<Option<Value>, HostError>>,
    },
    EmitValueUnbounded {
        name: String,
        payload: Value,
        reply: Sender<Result<Option<Value>, HostError>>,
    },
    Invoke {
        name: String,
        args: Value,
        timeout: Duration,
        reply: Sender<Result<Value, HostError>>,
    },
    SetCtx {
        ctx: Value,
        reply: Sender<()>,
    },
    /// 转发按键（连接空闲时走 actor 的阻塞读取）。
    CustomInput {
        key: String,
        width: usize,
        reply: Sender<Result<Value, HostError>>,
    },
    /// 跑扩展的渲染钩子。
    Render {
        tool_name: String,
        phase: String,
        payload: Value,
        width: usize,
        reply: Sender<Result<Option<Value>, HostError>>,
    },
    /// 重渲染扩展 UI（页脚/widget）：`kind` 为 `footer` 或 `widget`。
    RenderUi {
        kind: String,
        key: String,
        width: usize,
        digest: String,
        timeout_ms: u64,
        reply: Sender<Result<Option<Vec<String>>, HostError>>,
    },
    /// 把**一批**工具行渲染委托给扩展的原型补丁（F48/X3 + F50/Z1）。
    RenderTool {
        rows: Vec<Value>,
        width: usize,
        reply: Sender<ToolRowBatchResult>,
    },
    /// 取扩展给出的思考块折叠标签（F51/Z1）。
    ThinkingLabel {
        content: Value,
        reply: Sender<Result<(Option<String>, bool), HostError>>,
    },
    /// 批量取扩展给出的思考块折叠标签。
    ThinkingLabels {
        contents: Vec<Value>,
        hidden: bool,
        reply: Sender<Result<ThinkingLabelRows, HostError>>,
    },
    /// 渲染前把 Markdown 交给扩展改写（ref `types.ts:1473`）。
    MarkdownTransform {
        markdown: String,
        width: usize,
        reply: Sender<Result<String, HostError>>,
    },
    /// 查询某工具在宿主侧是否有定义（F51/Z0）。
    ToolKnown {
        tool_name: String,
        reply: Sender<Result<Option<bool>, HostError>>,
    },
    /// 设置宿主动作通道（`host.action.call`）。
    SetActionSink {
        sink: Option<std::sync::mpsc::Sender<crate::client::ActionCall>>,
    },
    /// 设置会话写入通道（`pi.appendEntry`）。
    SetSessionSink {
        sink: Option<std::sync::mpsc::Sender<crate::client::SessionCmd>>,
    },
    /// 下发命令行解析好的 flag 值。
    SetFlagValues {
        values: Value,
        timeout: Duration,
        reply: Sender<Result<Value, HostError>>,
    },
    /// 调用扩展命令。
    InvokeCommand {
        name: String,
        args: String,
        timeout: Duration,
        reply: Sender<Result<Value, HostError>>,
    },
    /// 设置终端尺寸（overlay 渲染宽度用）。
    SetTermSize {
        cols: usize,
        rows: usize,
    },
    /// 纯重渲染活动自定义组件（尺寸变化时用；不触发 `handleInput`）。
    CustomRender {
        width: usize,
        reply: Sender<Result<Value, HostError>>,
    },
    /// 设置 UI 上行通道。
    SetUiSink {
        sink: Option<std::sync::mpsc::Sender<crate::client::UiFrame>>,
    },
    /// 设置阻塞式 UI 询问通道（带应答，保证后续事件能看到它）。
    SetUiAsk {
        ask: Option<std::sync::mpsc::Sender<crate::client::UiAsk>>,
        reply: Sender<()>,
    },
    Shutdown {
        reply: Sender<()>,
    },
}

/// actor 句柄（可克隆，`Send + Sync`）。
#[derive(Clone)]
/// `active_invokes` 的 RAII 计数（F29/S5）。
struct ActiveInvokeGuard(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl ActiveInvokeGuard {
    fn new(counter: std::sync::Arc<std::sync::atomic::AtomicUsize>) -> Self {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for ActiveInvokeGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// `emit_value_unbounded_cancellable` 的取消轮询间隔。
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(50);
/// actor 空闲窗口：服务 Node 宿主异步帧的轮询间隔。
const IDLE_PUMP_INTERVAL: Duration = Duration::from_millis(20);

#[derive(Clone)]
pub struct HostHandle {
    tx: Sender<Cmd>,
    /// 排队/执行中的 `invoke*` 数量（F29/S5）。
    ///
    /// `custom_input` 用它判断"actor 是否会被长任务占住"：actor 是单线程 + FIFO，
    /// 一旦某个 `Cmd::Invoke` 先入队，后续入队的 `Cmd::CustomInput` 要等它完成才会被处理，
    /// 而 invoke 又在等扩展应答、扩展在等这次按键 ⇒ 5s 超时（全量并行时偶发）。
    active_invokes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// **仅测试用**：`custom_input` 在检查 `busy` 之前的人为延迟（毫秒）。
    ///
    /// 用于确定性复现"排干检查后才登记"的竞态。此前用**进程级环境变量**
    /// `PI_TEST_CUSTOM_INPUT_DELAY_MS` 表达，而 `cargo test` 的多个用例在**同一进程**里
    /// 并行跑 ⇒ 一个用例设了延迟，别的用例的 `custom_input` 也跟着变慢，
    /// 导致 `no_pending_requests_left_after_invoke_returns` 偶发超时失败。
    /// 改成**每个宿主实例各一份**，消除跨用例的共享状态。
    test_custom_input_delay_ms: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// 宿主暴露的 loopback 端口（测试用）。
    port: u16,
    /// node 子进程 pid（测试用）。
    pid: Option<u32>,
    /// 已注册工具（不可变快照，避免"调用中锁住 ⇒ 列不出工具"）。
    tools: Vec<crate::handshake::ToolSpec>,
    commands: Vec<crate::handshake::CommandSpec>,
    events: Vec<String>,
    payload_none_events: Vec<String>,
    lazy_events: Vec<String>,
    /// 扩展注册的 flag（`registerFlag`）。
    flags: Vec<crate::handshake::FlagSpec>,
    /// 单个扩展的加载失败（F19：`ext.ready` 的可选 `loadErrors`）。
    load_errors: Vec<(String, String)>,
    /// 扩展注册的 Markdown 变换器个数（0 = 不必走 RPC）。
    markdown_transformer_count: usize,
    /// 跨线程写端与应答路由（UI 按键不经过 actor）。
    wire: std::sync::Arc<crate::client::Wire>,
    runtime: tokio::runtime::Handle,
}

impl std::fmt::Debug for HostHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HostHandle")
            .field("port", &self.port)
            .field("pid", &self.pid)
            .field("tools", &self.tools.len())
            .finish()
    }
}

/// actor 启动失败。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ActorError {
    /// 宿主本身起不来（无 node / 握手失败…）。
    #[error("{0}")]
    Host(#[from] HostError),
    /// actor 线程没起来。
    #[error("host actor failed to start")]
    SpawnFailed,
    /// actor 已停止（宿主崩溃 / 显式 shutdown）。
    #[error("host actor stopped")]
    Stopped,
}

/// actor 启动后回传给调用方的元数据。
struct HostMeta {
    wire: std::sync::Arc<crate::client::Wire>,
    runtime: tokio::runtime::Handle,
    port: u16,
    pid: Option<u32>,
    tools: Vec<crate::handshake::ToolSpec>,
    commands: Vec<crate::handshake::CommandSpec>,
    events: Vec<String>,
    payload_none_events: Vec<String>,
    lazy_events: Vec<String>,
    flags: Vec<crate::handshake::FlagSpec>,
    load_errors: Vec<(String, String)>,
    markdown_transformer_count: usize,
}

/// 运行期事件的"不设上限"等待时长（见 [`HostHandle::emit_wait`]）。
const UNBOUNDED_WAIT: Duration = Duration::from_secs(86_400 * 365);

impl HostHandle {
    /// 启动 actor（阻塞直到握手完成或失败）。
    pub fn start(options: HostOptions) -> Result<Self, ActorError> {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("pi-ext-host".to_string())
            .spawn(move || actor_main(options, rx, ready_tx))
            .map_err(|_| ActorError::SpawnFailed)?;
        match ready_rx.recv() {
            Ok(Ok(meta)) => Ok(Self {
                tx,
                active_invokes: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                test_custom_input_delay_ms: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(
                    0,
                )),
                port: meta.port,
                pid: meta.pid,
                tools: meta.tools,
                commands: meta.commands,
                events: meta.events,
                payload_none_events: meta.payload_none_events,
                lazy_events: meta.lazy_events,
                flags: meta.flags,
                load_errors: meta.load_errors,
                markdown_transformer_count: meta.markdown_transformer_count,
                wire: meta.wire,
                runtime: meta.runtime,
            }),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(ActorError::SpawnFailed),
        }
    }

    /// 已注册工具（不可变快照）。
    #[must_use]
    pub fn tools(&self) -> &[crate::handshake::ToolSpec] {
        &self.tools
    }

    /// 已注册命令名（仅观测）。
    #[must_use]
    pub fn commands(&self) -> &[crate::handshake::CommandSpec] {
        &self.commands
    }

    /// 已订阅事件名（仅观测）。
    #[must_use]
    pub fn events(&self) -> &[String] {
        &self.events
    }

    /// 全部订阅者都不需要 payload 的事件名（R-1）。
    #[must_use]
    pub fn payload_none_events(&self) -> &[String] {
        &self.payload_none_events
    }

    /// 全部订阅者都声明 lazy 模式的事件名（R-2）。
    #[must_use]
    pub fn lazy_events(&self) -> &[String] {
        &self.lazy_events
    }

    /// 宿主 loopback 端口。
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// node 子进程 pid。
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    fn call<R>(
        &self,
        build: impl FnOnce(Sender<Result<R, HostError>>) -> Cmd,
    ) -> Result<R, HostError> {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        self.tx
            .send(build(reply_tx))
            .map_err(|_| HostError::Protocol("host actor stopped".to_string()))?;
        reply_rx
            .recv()
            .map_err(|_| HostError::Protocol("host actor stopped".to_string()))?
    }

    fn call_with_timeout<R>(
        &self,
        build: impl FnOnce(Sender<Result<R, HostError>>) -> Cmd,
        timeout: Duration,
    ) -> Result<R, HostError> {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        self.tx
            .send(build(reply_tx))
            .map_err(|_| HostError::Protocol("host actor stopped".to_string()))?;
        reply_rx.recv_timeout(timeout).map_err(|_| {
            HostError::Protocol(format!("timeout waiting for host actor ({timeout:?})"))
        })?
    }

    /// 分发事件（通知语义）。
    ///
    /// actor 正在执行长工具（`ask_user` 等）时，FIFO 队列会让本事件等满超时并误报
    /// `timeout waiting for host actor`。此时改走 `Wire::call_direct`——与
    /// `custom_input` 同一条并发通道，actor 的读循环会路由应答。
    /// 等 handler **真正处理完**的运行期事件（不设上限）。
    ///
    /// 为什么不能有超时：上游 `runner.ts:988-1002` 是顺序 `await handler(...)`，
    /// 没有超时。扩展可以合法地在 handler 里等待很久（例如 `pi-agent-resilience`
    /// 在 `before_provider_request` 里按退避策略 `await sleep(30min)`）。此时若我们
    /// 给它 30 秒上限，就会**丢弃**事件（`message_start`/`message_end`/`turn_start`），
    /// 依赖这些事件记账的扩展状态随之错位。
    ///
    /// 用"一年"而不是 `Duration::MAX`：`recv_timeout`/`tokio::time::timeout` 内部会把
    /// 超时加到 `Instant` 上，`Duration::MAX` 有溢出风险；一年在语义上等于"不超时"。
    pub fn emit_wait(&self, name: &str, payload: Value) -> Result<Value, HostError> {
        self.emit(name, payload, UNBOUNDED_WAIT)
    }

    /// [`Self::emit_wait`] 的 `Option<Value>` 版本（等 handler 结果，不设上限）。
    pub fn emit_value_wait(&self, name: &str, payload: Value) -> Result<Option<Value>, HostError> {
        self.emit_value(name, payload, UNBOUNDED_WAIT)
    }

    pub fn emit(&self, name: &str, payload: Value, timeout: Duration) -> Result<Value, HostError> {
        if self
            .active_invokes
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
        {
            // 不能 `runtime.block_on`：调用方可能正跑在这个 runtime 上
            // （TUI 主循环），嵌套 block_on 会直接 panic。
            let wire = std::sync::Arc::clone(&self.wire);
            let event_name = name.to_string();
            let (tx, rx) = std::sync::mpsc::channel();
            self.runtime.spawn(async move {
                let result = wire
                    .call_direct(
                        "ext.event",
                        serde_json::json!({ "name": event_name, "payload": payload }),
                        timeout,
                    )
                    .await;
                let _ = tx.send(result);
            });
            return rx
                .recv_timeout(timeout)
                .map_err(|_| HostError::Protocol("timeout waiting for `ext.event`".to_string()))?;
        }
        self.call_with_timeout(
            |reply| Cmd::Emit {
                name: name.to_string(),
                payload,
                timeout,
                reply,
            },
            timeout,
        )
    }

    /// 分发有返回值的事件（`tool_call` / `tool_result`）。
    pub fn emit_value(
        &self,
        name: &str,
        payload: Value,
        timeout: Duration,
    ) -> Result<Option<Value>, HostError> {
        if self
            .active_invokes
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
        {
            let wire = std::sync::Arc::clone(&self.wire);
            let event_name = name.to_string();
            let (tx, rx) = std::sync::mpsc::channel();
            self.runtime.spawn(async move {
                let result = wire
                    .call_direct(
                        "ext.event",
                        serde_json::json!({ "name": event_name, "payload": payload }),
                        timeout,
                    )
                    .await;
                let _ = tx.send(result);
            });
            let value = rx.recv_timeout(timeout).map_err(|_| {
                HostError::Protocol("timeout waiting for `ext.event`".to_string())
            })??;
            return Ok(value.get("result").cloned().filter(|item| !item.is_null()));
        }
        self.call_with_timeout(
            |reply| Cmd::EmitValue {
                name: name.to_string(),
                payload,
                timeout,
                reply,
            },
            timeout,
        )
    }

    /// 分发有返回值事件，不设置宿主侧硬超时。
    ///
    /// 供 `agent_before_settle` 使用；ref 的边界处理器可以有意等待退避。
    pub fn emit_value_unbounded(
        &self,
        name: &str,
        payload: Value,
    ) -> Result<Option<Value>, HostError> {
        self.call(|reply| Cmd::EmitValueUnbounded {
            name: name.to_string(),
            payload,
            reply,
        })
    }

    /// 分发无硬超时事件，但允许调用方取消；取消时通知扩展 abort 当前 `ctx.signal`。
    pub fn emit_value_unbounded_cancellable(
        &self,
        name: &str,
        payload: Value,
        cancel: &CancellationToken,
    ) -> Result<Option<Value>, HostError> {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        self.tx
            .send(Cmd::EmitValueUnbounded {
                name: name.to_string(),
                payload,
                reply: reply_tx,
            })
            .map_err(|_| HostError::Protocol("host actor stopped".to_string()))?;
        loop {
            if cancel.is_cancelled() {
                self.cancel_operation();
                return Err(HostError::Protocol("aborted".to_string()));
            }
            match reply_rx.recv_timeout(CANCEL_POLL_INTERVAL) {
                Ok(value) => return value,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(HostError::Protocol("host actor stopped".to_string()));
                }
            }
        }
    }

    /// 通知扩展宿主 abort 当前操作的 `ctx.signal`。
    pub fn cancel_operation(&self) {
        let wire = std::sync::Arc::clone(&self.wire);
        let runtime = self.runtime.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        runtime.spawn(async move {
            let _ = wire.notify("ext.cancel", serde_json::json!({})).await;
            let _ = done_tx.send(());
        });
        let _ = done_rx.recv_timeout(Duration::from_secs(1));
    }

    /// 把原始终端输入转发给扩展的 `ctx.ui.onTerminalInput`。
    pub fn terminal_input(&self, data: String) {
        let wire = std::sync::Arc::clone(&self.wire);
        let runtime = self.runtime.clone();
        runtime.spawn(async move {
            let _ = wire
                .notify("ext.terminal.input", serde_json::json!({"data": data}))
                .await;
        });
    }

    /// 调用扩展注册的命令（`registerCommand`）。
    pub fn invoke_command(
        &self,
        name: &str,
        args: &str,
        timeout: Duration,
    ) -> Result<Value, HostError> {
        let _guard = ActiveInvokeGuard::new(std::sync::Arc::clone(&self.active_invokes));
        self.call(|reply| Cmd::InvokeCommand {
            name: name.to_string(),
            args: args.to_string(),
            timeout,
            reply,
        })
    }

    /// 调用扩展工具。
    pub fn invoke(&self, name: &str, args: Value, timeout: Duration) -> Result<Value, HostError> {
        let _guard = ActiveInvokeGuard::new(std::sync::Arc::clone(&self.active_invokes));
        self.call(|reply| Cmd::Invoke {
            name: name.to_string(),
            args,
            timeout,
            reply,
        })
    }

    /// 设置终端尺寸（`host.ui.custom.open` 的应答回给 runner）。
    pub fn set_term_size(&self, cols: usize, rows: usize) {
        let _ = self.tx.send(Cmd::SetTermSize { cols, rows });
    }

    /// 设置 UI 上行通道（TUI 用；传 `None` 恢复 stderr）。
    pub fn set_ui_sink(&self, sink: Option<std::sync::mpsc::Sender<crate::client::UiFrame>>) {
        let _ = self.tx.send(Cmd::SetUiSink { sink });
    }

    /// 扩展注册的 flag（握手时收集，`set_flag_values` 之前就可用）。
    #[must_use]
    /// 单个扩展的加载失败（`(path, message)`）。
    pub fn load_errors(&self) -> &[(String, String)] {
        &self.load_errors
    }

    pub fn flags(&self) -> &[crate::handshake::FlagSpec] {
        &self.flags
    }

    /// 下发命令行解析好的 flag 值（`pi.getFlag` 读它）。
    pub fn set_flag_values(&self, values: Value, timeout: Duration) -> Result<Value, HostError> {
        self.call(|reply| Cmd::SetFlagValues {
            values: values.clone(),
            timeout,
            reply,
        })
    }

    /// 尚未被应答的直连请求数（测试与诊断用）。
    pub async fn pending_len(&self) -> usize {
        self.wire.pending_len().await
    }

    /// 转发一次按键给扩展的自定义组件。
    ///
    /// **不经过 actor**：工具调用期间 actor 会在 `block_on` 里等应答，按键必须能并发发出
    /// （见 `notes/decisions.md` 的 E4f 设计）。
    /// **仅测试用**：给 `custom_input` 设一个人为延迟（毫秒，0 = 关闭）。
    ///
    /// 只影响本宿主实例，不改变其它用例的行为（此前用进程级环境变量，跨用例互相污染）。
    pub fn set_test_custom_input_delay_ms(&self, ms: u64) {
        self.test_custom_input_delay_ms
            .store(ms, std::sync::atomic::Ordering::SeqCst);
    }

    /// 让活动自定义组件按新宽度重渲染（不触发按键处理）。
    ///
    /// 与 [`Self::custom_input`] 同样的**双路径**：`ctx.ui.custom` 是阻塞调用，扩展在
    /// 组件关闭前一直占着 actor ⇒ 尺寸变化时的重渲染必须走 `Wire` 直连，
    /// 否则会排在 actor 队列里直到超时（F305 实测 5s 超时）。
    pub fn custom_render(&self, width: usize) -> Result<Value, HostError> {
        let busy = self
            .active_invokes
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
            || self
                .wire
                .in_flight
                .load(std::sync::atomic::Ordering::SeqCst)
                > 0;
        if !busy {
            return self.call(|reply| Cmd::CustomRender { width, reply });
        }
        let wire = std::sync::Arc::clone(&self.wire);
        let (tx, rx) = std::sync::mpsc::channel();
        // 让 actor 读一轮：直连应答的读取依赖"有人在读帧"，actor 空闲时没人读。
        let _ = self.tx.send(Cmd::Drain);
        self.runtime.spawn(async move {
            let result = wire
                .call_direct(
                    "ext.custom.render",
                    serde_json::json!({ "width": width }),
                    Duration::from_secs(5),
                )
                .await;
            let _ = tx.send(result);
        });
        match rx.recv_timeout(Duration::from_secs(6)) {
            Ok(result) => result,
            Err(_) => Err(HostError::Protocol(
                "timeout waiting for `ext.custom.render`".to_string(),
            )),
        }
    }

    pub fn custom_input(&self, key: &str, width: usize) -> Result<Value, HostError> {
        // **仅测试用**：把"检查 busy"推迟到调用方起 invoke 之后，使"排干检查后才登记"
        // 的那条竞态必然发生。延迟是**本实例私有**的（见字段注释），不再读进程级环境变量。
        let delay_ms = self
            .test_custom_input_delay_ms
            .load(std::sync::atomic::Ordering::SeqCst);
        if delay_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        }
        // 有 invoke 在排队或执行 ⇒ actor 会被占住，走直连（读取由 invoke 的读帧循环服务）；
        // 否则 actor 空闲，按键交给它阻塞读取（此时直连会没人读应答）。
        let busy = self
            .active_invokes
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
            || self
                .wire
                .in_flight
                .load(std::sync::atomic::Ordering::SeqCst)
                > 0;
        if !busy {
            return self.call(|reply| Cmd::CustomInput {
                key: key.to_string(),
                width,
                reply,
            });
        }
        let wire = std::sync::Arc::clone(&self.wire);
        let key = key.to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        // 让 actor 读一轮：直连应答的读取依赖"有人在读帧"，actor 空闲时没人读。
        let _ = self.tx.send(Cmd::Drain);
        self.runtime.spawn(async move {
            let result = wire
                .call_direct(
                    "ext.custom.input",
                    serde_json::json!({ "key": key, "width": width }),
                    Duration::from_secs(5),
                )
                .await;
            let _ = tx.send(result);
        });
        match rx.recv_timeout(Duration::from_secs(6)) {
            Ok(result) => result,
            Err(_) => Err(HostError::Protocol(
                "timeout waiting for `ext.custom.input`".to_string(),
            )),
        }
    }

    /// 跑扩展的渲染钩子（返回降级帧）。
    pub fn render(
        &self,
        tool_name: &str,
        phase: &str,
        payload: Value,
        width: usize,
    ) -> Result<Option<Value>, HostError> {
        self.call(|reply| Cmd::Render {
            tool_name: tool_name.to_string(),
            phase: phase.to_string(),
            payload: payload.clone(),
            width,
            reply,
        })
    }

    /// 按需重渲染扩展 UI（F38/K4）。
    ///
    /// `digest` 是宿主算的状态摘要（用量/模型/主题/展开态/错误态）；相同 `(width, digest)`
    /// 在 runner 侧命中缓存，不会重复跑组件 render。
    /// 把**一批**工具行渲染委托给扩展的原型补丁；空 `None` = 无扩展接管（原生渲染）。
    /// 取扩展给出的思考块折叠标签；`None` = 没有扩展接管。
    pub fn thinking_label(&self, content: Value) -> Result<(Option<String>, bool), HostError> {
        self.call(|reply| Cmd::ThinkingLabel { content, reply })
    }

    /// 批量取扩展给出的思考块折叠标签。
    pub fn thinking_labels(
        &self,
        contents: Vec<Value>,
        hidden: bool,
    ) -> Result<ThinkingLabelRows, HostError> {
        self.call(|reply| Cmd::ThinkingLabels {
            contents,
            hidden,
            reply,
        })
    }

    /// 把 Markdown 交给扩展**渲染前**改写（`pi-secrets` 用它脱敏）。
    pub fn transform_markdown(&self, markdown: &str, width: usize) -> Result<String, HostError> {
        self.call(|reply| Cmd::MarkdownTransform {
            markdown: markdown.to_string(),
            width,
            reply,
        })
    }

    /// 扩展注册的 Markdown 变换器个数（0 = 不必走 RPC）。
    #[must_use]
    pub fn markdown_transformer_count(&self) -> usize {
        self.markdown_transformer_count
    }

    /// 查询某工具在宿主侧是否有定义；`None` = 宿主没给结论。
    pub fn tool_known(&self, tool_name: &str) -> Result<Option<bool>, HostError> {
        self.call(|reply| Cmd::ToolKnown {
            tool_name: tool_name.to_string(),
            reply,
        })
    }

    pub fn render_tool_rows(&self, rows: Vec<Value>, width: usize) -> ToolRowBatchResult {
        self.call(|reply| Cmd::RenderTool { rows, width, reply })
    }

    pub fn render_ui(
        &self,
        kind: &str,
        key: &str,
        width: usize,
        digest: &str,
        timeout_ms: u64,
    ) -> Result<Option<Vec<String>>, HostError> {
        self.call(|reply| Cmd::RenderUi {
            kind: kind.to_string(),
            key: key.to_string(),
            width,
            digest: digest.to_string(),
            timeout_ms,
            reply,
        })
    }

    /// 设置宿主动作通道（`createBashToolDefinition` 的执行）。
    pub fn set_action_sink(
        &self,
        sink: Option<std::sync::mpsc::Sender<crate::client::ActionCall>>,
    ) {
        let _ = self.tx.send(Cmd::SetActionSink { sink });
    }

    /// 设置会话写入通道（`pi.appendEntry`）。
    pub fn set_session_sink(
        &self,
        sink: Option<std::sync::mpsc::Sender<crate::client::SessionCmd>>,
    ) {
        let _ = self.tx.send(Cmd::SetSessionSink { sink });
    }

    /// 设置阻塞式 UI 询问通道（`ctx.ui.select/input/confirm`）。
    pub fn set_ui_ask(&self, ask: Option<std::sync::mpsc::Sender<crate::client::UiAsk>>) {
        let (reply, rx) = std::sync::mpsc::channel();
        if self.tx.send(Cmd::SetUiAsk { ask, reply }).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
    }

    /// 更新 ctx 快照。
    pub fn set_ctx(&self, ctx: Value) {
        let (reply, _rx) = std::sync::mpsc::channel();
        let _ = self.tx.send(Cmd::SetCtx { ctx, reply });
    }

    /// 异步包装（供 async 调用方使用；内部转到阻塞池，不阻塞 async worker）。
    pub async fn emit_async(
        self,
        name: String,
        payload: Value,
        timeout: Duration,
    ) -> Result<Value, HostError> {
        tokio::task::spawn_blocking(move || self.emit(&name, payload, timeout))
            .await
            .map_err(|error| HostError::Protocol(format!("blocking task failed: {error}")))?
    }

    /// 异步包装（有返回值事件）。
    pub async fn emit_value_async(
        self,
        name: String,
        payload: Value,
        timeout: Duration,
    ) -> Result<Option<Value>, HostError> {
        tokio::task::spawn_blocking(move || self.emit_value(&name, payload, timeout))
            .await
            .map_err(|error| HostError::Protocol(format!("blocking task failed: {error}")))?
    }

    /// 异步包装（工具调用）。
    pub async fn invoke_async(
        self,
        name: String,
        args: Value,
        timeout: Duration,
    ) -> Result<Value, HostError> {
        tokio::task::spawn_blocking(move || self.invoke(&name, args, timeout))
            .await
            .map_err(|error| HostError::Protocol(format!("blocking task failed: {error}")))?
    }

    /// 关闭宿主（等 actor 线程退出）。
    pub fn shutdown(&self) {
        self.shutdown_with_timeout(Duration::from_secs(5));
    }

    /// 关闭宿主，最多等待 `timeout`；超时后由调用方按 PID 强制清理。
    pub fn shutdown_with_timeout(&self, timeout: Duration) {
        let (reply, rx) = std::sync::mpsc::channel();
        if self.tx.send(Cmd::Shutdown { reply }).is_ok() {
            let _ = rx.recv_timeout(timeout);
        }
    }
}

fn actor_main(
    options: HostOptions,
    rx: Receiver<Cmd>,
    ready: Sender<Result<HostMeta, ActorError>>,
) {
    // **必须是多线程运行时（哪怕只有 1 个 worker）**：`custom_input` 在"actor 忙"时
    // 会把直连请求 `runtime.spawn` 出去，再在调用线程上同步等结果。current-thread
    // 运行时只有在有人 `block_on` 时才推进任务；一旦 actor 恰好回到 `rx.recv()` 空转，
    // 那个 spawn 出去的任务**永远不会被轮询** ⇒ `ext.custom.input` 6s 超时。
    // 这就是 `no_pending_requests_left_after_invoke_returns` 偶发失败（~3/30）的根因：
    // `busy` 检查看到 `active_invokes > 0`，但真正 spawn 时 invoke 已经结束、actor 已空转。
    // 换成 1 个 worker 的多线程运行时后，任务由 worker 独立推进，不再依赖 actor 是否有在跑。
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => {
            let _ = ready.send(Err(ActorError::SpawnFailed));
            return;
        }
    };
    let mut host = match runtime.block_on(ExtHost::start(options)) {
        Ok(host) => host,
        Err(error) => {
            let _ = ready.send(Err(ActorError::Host(error)));
            return;
        }
    };
    let meta = HostMeta {
        wire: host.wire(),
        runtime: runtime.handle().clone(),
        port: host.port(),
        pid: host.pid(),
        tools: host.tools().to_vec(),
        commands: host.commands().to_vec(),
        events: host.events().to_vec(),
        payload_none_events: host.payload_none_events().to_vec(),
        lazy_events: host.lazy_events().to_vec(),
        flags: host.flags().to_vec(),
        load_errors: host.load_errors().to_vec(),
        markdown_transformer_count: host.markdown_transformer_count(),
    };
    if ready.send(Ok(meta)).is_err() {
        runtime.block_on(host.shutdown());
        return;
    }
    // 空闲窗口长度：20 ms —— 足够覆盖"扩展在通知处理器里等宿主 UI"的等待，
    // 又不会让 actor 空转吃满 CPU。
    loop {
        let command = match rx.recv_timeout(IDLE_PUMP_INTERVAL) {
            Ok(command) => command,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // **空闲时也要读帧**：runner 在 `session_start`/`agent_end` 这类**通知**的
                // 处理器里发出的 `host.*` 请求（最典型是 `ctx.ui.custom` 的
                // `host.ui.custom.open`）原本永远不会被应答 ⇒ 扩展调用永久挂住，
                // overlay 一帧都不画（F351/F352）。这里非阻塞地服务一条帧，没有就立刻返回。
                if runtime
                    .block_on(host.service_inbound_once(std::time::Duration::ZERO))
                    .is_err()
                {
                    // 宿主已退出：按 `Cmd::Shutdown` 同样收尾（`rx` 侧随后会断开）。
                    break;
                }
                continue;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match command {
            Cmd::Emit {
                name,
                payload,
                timeout,
                reply,
            } => {
                let result = runtime.block_on(host.emit_event(&name, payload, timeout));
                let _ = reply.send(result);
            }
            Cmd::EmitValue {
                name,
                payload,
                timeout,
                reply,
            } => {
                let result = runtime.block_on(host.emit_event_value(&name, payload, timeout));
                let _ = reply.send(result);
            }
            Cmd::EmitValueUnbounded {
                name,
                payload,
                reply,
            } => {
                let result = runtime.block_on(host.emit_event_value_unbounded(&name, payload));
                let _ = reply.send(result);
            }
            Cmd::Drain => {
                runtime.block_on(host.drain_pending());
            }
            Cmd::Invoke {
                name,
                args,
                timeout,
                reply,
            } => {
                let result = runtime.block_on(host.invoke_tool(&name, args, timeout));
                let _ = reply.send(result);
            }
            Cmd::InvokeCommand {
                name,
                args,
                timeout,
                reply,
            } => {
                let result = runtime.block_on(host.invoke_command(&name, &args, timeout));
                let _ = reply.send(result);
            }
            Cmd::SetFlagValues {
                values,
                timeout,
                reply,
            } => {
                let result = runtime.block_on(host.set_flag_values(values, timeout));
                let _ = reply.send(result);
            }
            Cmd::SetCtx { ctx, reply } => {
                host.set_ctx(ctx);
                let _ = reply.send(());
            }
            Cmd::SetTermSize { cols, rows } => {
                host.set_term_size(cols, rows);
            }
            Cmd::SetUiSink { sink } => {
                host.set_ui_sink(sink);
            }
            Cmd::CustomRender { width, reply } => {
                let result = runtime.block_on(host.custom_render_actor(width));
                let _ = reply.send(result);
            }
            Cmd::CustomInput { key, width, reply } => {
                let result = runtime.block_on(host.custom_input_actor(&key, width));
                let _ = reply.send(result);
            }
            Cmd::Render {
                tool_name,
                phase,
                payload,
                width,
                reply,
            } => {
                let result =
                    runtime.block_on(host.invoke_render(&tool_name, &phase, payload, width));
                let _ = reply.send(result);
            }
            Cmd::RenderUi {
                kind,
                key,
                width,
                digest,
                timeout_ms,
                reply,
            } => {
                let result = runtime.block_on(host.invoke_render_ui(
                    &kind,
                    &key,
                    width,
                    &digest,
                    std::time::Duration::from_millis(timeout_ms),
                ));
                let _ = reply.send(result);
            }
            Cmd::RenderTool { rows, width, reply } => {
                let result = runtime.block_on(host.invoke_render_tool_batch(rows, width));
                let _ = reply.send(result);
            }
            Cmd::ThinkingLabel { content, reply } => {
                let result = runtime.block_on(host.invoke_render_thinking(content));
                let _ = reply.send(result);
            }
            Cmd::ThinkingLabels {
                contents,
                hidden,
                reply,
            } => {
                let result = runtime.block_on(host.invoke_render_thinking_batch(contents, hidden));
                let _ = reply.send(result);
            }
            Cmd::MarkdownTransform {
                markdown,
                width,
                reply,
            } => {
                let result = runtime.block_on(host.transform_markdown(&markdown, width));
                let _ = reply.send(result);
            }
            Cmd::ToolKnown { tool_name, reply } => {
                let result = runtime.block_on(host.invoke_tool_known(&tool_name));
                let _ = reply.send(result);
            }
            Cmd::SetActionSink { sink } => {
                host.set_action_sink(sink);
            }
            Cmd::SetSessionSink { sink } => {
                host.set_session_sink(sink);
            }
            Cmd::SetUiAsk { ask, reply } => {
                host.set_ui_ask(ask);
                let _ = reply.send(());
            }
            Cmd::Shutdown { reply } => {
                runtime.block_on(host.shutdown());
                let _ = reply.send(());
                break;
            }
        }
    }
    // 调用方把句柄全部丢弃（含 panic 展开）时也要真正收尾：只 `start_kill` 不 `wait`
    // 会留下僵尸进程，`/proc/<pid>` 一直存在。这里走与 `Shutdown` 相同的收尾路径。
    runtime.block_on(host.shutdown());
}
