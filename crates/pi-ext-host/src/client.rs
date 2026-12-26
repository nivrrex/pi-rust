//! 扩展宿主客户端：spawn Node 子进程、loopback 连接、握手、注册收集、工具调用。
//!
//! 传输决策见 `notes/decisions.md`（P9-1-B / S5）：**loopback TCP + 一次性令牌**，
//! stdin 只做"父进程已死"的信号（EOF ⇒ 垫片退出），stdout/stderr 留给扩展日志。

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};

use crate::handshake::{Handshake, HandshakeError, Step, ToolSpec};

/// 运行期告警的输出去向（由宿主进程安装）。
///
/// 为什么需要：`pi-ext-host` 跑在 **pi-rs 主进程内**，而 TUI 的 stderr 与画面
/// 共用同一个 PTY——在这里 `eprintln!` 会写在当前光标处，也就是**输入框那一行**。
/// 装一个 sink，让上层决定"进转录区提示"还是"写 stderr"。
static WARN_SINK: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();

/// 安装告警 sink（只在启动时调一次；重复安装保留第一次的）。
pub fn set_warning_sink(sink: fn(&str)) {
    let _ = WARN_SINK.set(sink);
}

/// 内部统一的告警出口：有 sink 走 sink，否则回落 stderr。
fn warn(message: &str) {
    match WARN_SINK.get() {
        Some(sink) => sink(message),
        None => eprintln!("{message}"),
    }
}

/// 扩展发给宿主的 UI 帧（宿主再转给前端）。
#[derive(Debug, Clone, PartialEq)]
pub enum UiFrame {
    /// `host.ui.notify`：`kind` 为 `None` / `"info"` / `"warning"` / `"error"`。
    Notify {
        /// 文本。
        message: String,
        /// 级别。
        kind: Option<String>,
    },
    /// `host.ui.setWidget`：`lines` 为 `None` 表示清除该 key（ref `types.ts:176`）。
    SetWidget {
        /// 组件键。
        key: String,
        /// 行文本；`None` = 清除。
        lines: Option<Vec<String>>,
        /// `aboveEditor` / `belowEditor`（缺省 `aboveEditor`）。
        placement: String,
        /// 是否来自**字符串数组**（ref 把每行包成 `new Text(line, 1, 0)` ⇒ 前导 1 列内边距）；
        /// 组件工厂的行由组件自己排版，**不加**内边距（`interactive-mode.ts:2318-2333`）。
        from_lines: bool,
    },
    /// `host.ui.setFooter`：`lines` 为 `None` 表示恢复内置页脚（ref `types.ts:189-193`）。
    SetFooter {
        /// 替代内置状态区的行；`None` = 恢复。
        lines: Option<Vec<String>>,
    },
    /// `host.ui.setHeader`：`lines` 为 `None` 表示恢复内置启动屏（ref `types.ts:196`）。
    SetHeader {
        /// 替代启动屏的行；`None` = 恢复。
        lines: Option<Vec<String>>,
    },
    /// `host.ui.custom.open`：扩展要求打开自定义面板（ref `types.ts:201-215`）。
    CustomOpen {
        /// 初始渲染行。
        lines: Vec<String>,
        /// 是否 overlay（合成在主屏之上，ref `interactive-mode.ts:2902-2917`）。
        overlay: bool,
        /// `overlayOptions` 原样透传（ref `tui.ts:215-253` 的尺寸/锚点/偏移/边距）；
        /// `None` = 扩展没给，宿主按默认（居中、宽 80）。
        options: Option<serde_json::Value>,
    },
    /// `host.ui.custom.close`：`ctx.ui.custom` 的 Promise 已结束（含异步 `done()` /
    /// 远端竞速胜出），宿主必须收起面板并恢复编辑器输入。
    CustomClose,
    /// `host.ui.setTitle`：设置终端标题（ref `types.ts:199`，OSC 2）。
    SetTitle {
        /// 新标题。
        title: String,
    },
    /// `host.ui.setToolsExpanded`：扩展要求设置工具输出展开态
    /// （ref `types.ts:2586`，`ctx.ui.setToolsExpanded(boolean)`）。
    ///
    /// 为什么要单独一帧：`pi-remote-control` 用它在远程端切换展开态
    /// （`adapter.ts:463`）。此前宿主只把这个值记进自己的状态并回执，
    /// TUI 完全不知道 ⇒ **远程切换没有任何效果**（真机可复现）。
    SetToolsExpanded {
        /// 是否展开。
        expanded: bool,
    },
    /// `host.ui.setStatus`：`text` 为 `None` 表示清除该 key。
    SetStatus {
        /// 状态键。
        key: String,
        /// 文本。
        text: Option<String>,
    },
    /// `host.ui.setHiddenThinkingLabel`：覆盖隐藏态思考块的标签
    /// （ref `types.ts:161` / `assistant-message.ts:143-145`）。
    SetHiddenThinkingLabel {
        /// 标签；`None` = 恢复默认 `"Thinking..."`。
        label: Option<String>,
    },
    /// `host.ui.setWorkingMessage`：运行中状态行的文案（ref `types.ts:153`）。
    SetWorkingMessage {
        /// 文案；`None` = 恢复默认 `Working`。
        message: Option<String>,
    },
    /// `host.ui.setWorkingVisible`：是否显示运行中状态行（ref `types.ts:156`）。
    SetWorkingVisible {
        /// 是否显示。
        visible: bool,
    },
    /// `host.ui.setWorkingIndicator`：自定义 spinner 帧（ref `types.ts:159-166`）。
    SetWorkingIndicator {
        /// 帧列表；`Some([])` = 隐藏整行。
        frames: Option<Vec<String>>,
        /// 帧间隔（当前只保留给状态，TUI 用内置节拍）。
        interval_ms: Option<u64>,
    },
    /// `host.ui.setTheme`：切换当前主题（ref `types.ts:286-288`）。
    SetTheme {
        /// 主题名。
        name: String,
    },
    /// `host.ui.setEditorText`：替换/追加编辑器文本（ref `types.ts:218-224`）。
    SetEditorText {
        /// 文本。
        text: String,
        /// `true` = 追加到光标处（`pasteToEditor`），`false` = 替换（`setEditorText`）。
        append: bool,
    },
}
/// 宿主代为执行的动作（`host.action.call`，目前只有 `bash`）。
#[derive(Debug)]
pub struct ActionCall {
    /// 动作名（`bash`）。
    pub action: String,
    /// 参数（`bash` 是 `{command}`）。
    pub args: Value,
    /// 回填工具结果 `{content, isError}`。
    pub reply: tokio::sync::oneshot::Sender<Value>,
}

/// 扩展要求宿主写入会话的条目（`pi.appendEntry`，ref `types.ts:1499`）。
#[derive(Debug, Clone)]
pub enum SessionCmd {
    /// 退出前排空：sink 线程收到后**立即退出循环**并 join（F26/S0）。
    ///
    /// 只 drop 我们自己那份发送端是不够的：宿主状态里还留着一份 clone，
    /// 通道永远不断开 ⇒ sink 卡在 `recv()`、join 等满上限并误报"会话写入超时"。
    Shutdown,
    /// 排入一条用户消息（`pi.sendUserMessage`）。
    SendUserMessage {
        /// 文本。
        text: String,
    },
    /// 设置思考档位（`pi.setThinkingLevel`，ref `extensions/types.ts:1546`）。
    SetThinkingLevel {
        /// 新档位（宿主侧按模型能力夹取）。
        level: String,
    },
    /// 给指定条目打标记（`pi.setLabel`，ref `session-manager.ts:1439-1460`）。
    SetLabel {
        /// 目标条目 id。
        entry_id: String,
        /// 标记文本；`None` 表示清除。
        label: Option<String>,
    },
    /// 替换活动工具集（`pi.setActiveTools`，ref `agent-session.ts:1279-1291`）。
    SetActiveTools {
        /// 期望的工具名（宿主按注册表筛，未知名字忽略）。
        names: Vec<String>,
    },
    /// 设置会话显示名（`pi.setSessionName`，ref `extensions/types.ts:1506`）。
    ///
    /// 与 `AppendEntry` 分开：它要写的是**特定类型**的条目（`session_info`），
    /// 且写完要通告前端（`session_info_changed`、`/resume` 列表刷新）。
    SetSessionName {
        /// 新名字（空串表示清空）。
        name: String,
    },
    /// 追加一条 `{type:"custom", customType, data}` 条目。
    AppendEntry {
        /// 自定义类型。
        custom_type: String,
        /// 载荷。
        data: Value,
    },
}

/// 扩展发起的阻塞式 UI 询问（`ctx.ui.select/input/confirm`）：
/// 宿主把问题转给前端，前端回答后回填 `reply`（ref `interactive-mode.ts:2530-2545`）。
#[derive(Debug)]
pub struct UiAsk {
    /// `select` / `input` / `confirm`。
    pub kind: String,
    /// 标题。
    pub title: String,
    /// `select` 的候选（其他类型为空）。
    pub options: Vec<String>,
    /// `input` 的占位文本（ref `types.ts:143` 的 `placeholder`）。
    pub placeholder: String,
    /// `editor` 的预填内容（ref `types.ts:228` 的 `prefill`；其他类型为空串）。
    pub prefill: String,
    /// `confirm` 的正文（ref `types.ts:142` 的 `message`）。
    pub message: Option<String>,
    /// 回填答案：`Value::String` = 选中项/输入内容，`Value::Bool` = confirm，`Null` = 取消。
    pub reply: tokio::sync::oneshot::Sender<Value>,
}

use crate::protocol::{
    decode_line, encode_request, encode_response, Frame, FrameError, Request, PROTOCOL_VERSION,
};

/// 等前端回答 UI 询问的最长时间（超过按取消处理）。
const UI_ASK_TIMEOUT: Duration = Duration::from_secs(300);

/// 启动参数。
#[derive(Debug, Clone)]
pub struct HostOptions {
    /// node 可执行文件（测试里可以传一个不存在的路径）。
    pub node: PathBuf,
    /// 垫片/runner 脚本（`tools/ext-host/runner.mjs`）。
    pub runner: PathBuf,
    /// 要加载的扩展入口（本批支持 `.mjs`/`.js`）。
    pub extensions: Vec<PathBuf>,
    /// 扩展进程的 cwd（`getAgentDir` 等按它推）。
    pub cwd: PathBuf,
    /// 额外的环境变量（例如 `PI_CODING_AGENT_DIR`）。
    pub env: Vec<(String, String)>,
    /// 本实例的内存日志缓冲（F44/S0）：宿主把每一行同时存入它，退出时只输出这里的内容。
    ///
    /// `None` = 非 TUI 模式（日志直接写宿主 stderr，不需要缓冲）。
    pub log_sink: Option<std::sync::Arc<crate::logbuf::LogBuffer>>,
    /// 子进程 stdout/stderr 的转发去向（F42/Q2）。
    ///
    /// `None` = 直接写宿主自己的 stderr（print/rpc 等非 TUI 模式）；
    /// `Some(path)` = 追加到该文件（TUI 模式，避免日志穿插进画面）。
    pub log_path: Option<PathBuf>,
}

/// 宿主错误。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    /// 找不到 node（调用方应降级为"不加载扩展"）。
    #[error("node executable not found: {0}")]
    NodeMissing(String),
    /// 子进程起不来。
    #[error("failed to spawn extension host: {0}")]
    Spawn(String),
    /// 连接/读写失败（含子进程提前退出）。
    #[error("extension host io error: {0}")]
    Io(String),
    /// 子进程退出（`None` = 被信号杀死）。
    #[error("extension host exited (code {0:?})")]
    Exited(Option<i32>),
    /// 握手失败。
    #[error("handshake failed: {0}")]
    Handshake(#[from] HandshakeError),
    /// 协议错误（非法帧 / 超大帧 / 超时）。
    #[error("protocol error: {0}")]
    Protocol(String),
    /// 扩展没有注册这个名字的工具。
    #[error("tool not registered: {0}")]
    UnknownTool(String),
}

impl From<FrameError> for HostError {
    fn from(error: FrameError) -> Self {
        HostError::Protocol(error.to_string())
    }
}

/// 宿主侧的可变状态（入站请求处理与 actor 都要访问）。
///
/// 从 `ExtHost` 里拆出来的原因：读循环要交给常驻 reader 任务，任务与 actor 都需要这些字段。
#[derive(Default)]
pub struct HostState {
    /// 发给扩展的只读 ctx 快照。
    pub ctx: Value,
    /// 最近一次 `host.ui.setStatus`。
    pub last_status: Option<(String, String)>,
    /// UI 帧上行通道。
    pub ui_sink: Option<std::sync::mpsc::Sender<UiFrame>>,
    /// 阻塞式 UI 询问通道。
    pub ui_ask: Option<std::sync::mpsc::Sender<UiAsk>>,
    /// 会话写入通道。
    pub session_sink: Option<std::sync::mpsc::Sender<SessionCmd>>,
    /// 当前叶子的读取器（`host.session.getLeafId` 用）。
    pub leaf_getter: Option<std::sync::Arc<dyn Fn() -> Option<String> + Send + Sync>>,
    /// 宿主动作通道。
    pub action_sink: Option<std::sync::mpsc::Sender<ActionCall>>,
    /// 工具输出是否展开（F28/S1：`ctx.ui.getToolsExpanded()` 的宿主侧状态）。
    pub tools_expanded: bool,
    /// 终端尺寸 `(列, 行)`：`host.ui.custom.open` 的应答里回给 runner，
    /// 供它在**渲染前**按 `overlayOptions` 算盒宽（ref `tui.ts:1299-1310`）。
    pub term_size: Option<(usize, usize)>,
}

impl std::fmt::Debug for HostState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `leaf_getter` 是闭包，没有 `Debug`；其余字段照常打印。
        f.debug_struct("HostState")
            .field("ctx", &self.ctx)
            .field("last_status", &self.last_status)
            .field("leaf_getter", &self.leaf_getter.is_some())
            .finish_non_exhaustive()
    }
}

/// 连接上可跨线程共享的部分（写端 + 应答路由表 + id 分配）。
///
/// 存在的原因：`Cmd::Invoke` 会在 actor 线程 `block_on` 等应答，UI 按键不能排进 actor 队列，
/// 需要另一条线程直接写帧、由正在读帧的 `call()` 把应答路由回来。
pub struct Wire {
    writer: std::sync::Arc<tokio::sync::Mutex<OwnedWriteHalf>>,
    pending: std::sync::Arc<
        tokio::sync::Mutex<std::collections::HashMap<u64, tokio::sync::oneshot::Sender<Value>>>,
    >,
    next_id: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// 正在执行的 `call()` 数量：>0 说明有读取循环在跑，其它线程可以直接写帧并等应答；
    /// =0 说明连接空闲（没人读帧），此时必须走 actor 的阻塞读取。
    pub in_flight: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// `in_flight` 的 RAII 计数器。
struct InFlightGuard(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl std::fmt::Debug for Wire {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Wire").finish()
    }
}

/// 按字节上限读一行；超限时只读到 `limit + 1`，避免先分配整条恶意帧。
async fn read_line_bounded<R>(reader: &mut R, limit: usize) -> std::io::Result<String>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    let mut line = String::new();
    (&mut *reader)
        .take(limit as u64 + 1)
        .read_line(&mut line)
        .await?;
    Ok(line)
}

/// 从连接读一帧（常驻 reader 任务与握手共用）。
async fn read_frame_from(
    reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    child: &mut Child,
) -> Result<Frame, HostError> {
    loop {
        let line = read_line_bounded(reader, crate::protocol::MAX_FRAME_BYTES)
            .await
            .map_err(|error| HostError::Io(error.to_string()))?;
        let read = line.len();
        if read == 0 {
            let code = child
                .try_wait()
                .ok()
                .flatten()
                .and_then(|status| status.code());
            return Err(HostError::Exited(code));
        }
        if line.len() > crate::protocol::MAX_FRAME_BYTES {
            return Err(HostError::Protocol(
                crate::protocol::FrameError::TooLarge(line.len()).to_string(),
            ));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        match decode_line(trimmed) {
            Ok(frame) => return Ok(frame),
            Err(FrameError::InvalidJson(_)) => continue,
            Err(error) => return Err(HostError::Protocol(error.to_string())),
        }
    }
}

impl Wire {
    /// 写一行到连接（`handle_inbound` 回复用）。
    async fn write_line(&self, line: &str) -> Result<(), HostError> {
        let mut guard = self.writer.lock().await;
        guard
            .write_all(line.as_bytes())
            .await
            .map_err(|error| HostError::Io(error.to_string()))?;
        guard
            .flush()
            .await
            .map_err(|error| HostError::Io(error.to_string()))
    }

    /// 发送不需要应答的通知帧。
    pub async fn notify(&self, method: &str, params: Value) -> Result<(), HostError> {
        let line = encode_request(&Request {
            jsonrpc: "2.0".to_string(),
            id: 0,
            method: method.to_string(),
            params,
        });
        self.write_line(&line).await
    }

    /// 尚未被应答的直连请求数（测试用：`call()` 返回后应为 0）。
    pub async fn pending_len(&self) -> usize {
        self.pending.lock().await.len()
    }

    /// 发一条请求并等响应（可由任意线程并发调用）。
    pub async fn call_direct(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, HostError> {
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            .saturating_add(1);
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        let line = encode_request(&Request {
            jsonrpc: "2.0".to_string(),
            id,
            method: method.to_string(),
            params,
        });
        let write_result = {
            let mut guard = self.writer.lock().await;
            match guard.write_all(line.as_bytes()).await {
                Ok(()) => guard.flush().await,
                Err(error) => Err(error),
            }
        };
        if let Err(error) = write_result {
            self.pending.lock().await.remove(&id);
            return Err(HostError::Io(error.to_string()));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(_)) => Err(HostError::Protocol(format!("no response for `{method}`"))),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(HostError::Protocol(format!(
                    "timeout waiting for `{method}`"
                )))
            }
        }
    }
}

/// 一条运行中的扩展宿主。
#[derive(Debug)]
pub struct ExtHost {
    child: Child,
    /// 持有 stdin 的写端以"保活"：drop 它 ⇒ 子进程读到 EOF ⇒ 主动退出。
    _stdin: Option<tokio::process::ChildStdin>,
    reader: BufReader<tokio::net::tcp::OwnedReadHalf>,
    /// 连接上可跨线程共享的部分（写端 / 应答路由 / id）。
    wire: std::sync::Arc<Wire>,
    handshake: Handshake,
    tools: Vec<ToolSpec>,
    commands: Vec<crate::handshake::CommandSpec>,
    events: Vec<String>,
    /// 全部订阅者都不需要 payload 的事件名（R-1）。
    payload_none_events: Vec<String>,
    /// 全部订阅者都声明 lazy 模式的事件名（R-2）。
    lazy_events: Vec<String>,
    /// 扩展注册的 flag（`registerFlag`）。
    flags: Vec<crate::handshake::FlagSpec>,
    /// 单个扩展的加载失败（F19）。
    load_errors: Vec<(String, String)>,
    /// 扩展注册的 Markdown 变换器个数（ref `types.ts:1473`；0 = 不必走 RPC）。
    markdown_transformer_count: usize,
    pid: Option<u32>,
    port: u16,
    /// 宿主可变状态（reader 任务与 actor 共享）。
    state: std::sync::Arc<std::sync::Mutex<HostState>>,
}

/// 把一段输出**追加**到日志文件（TUI 模式下扩展日志的去向）。
///
/// 用追加而不是覆盖：一个会话里宿主只启动一次，但 `/reload` 等路径可能再次启动；
/// 追加能保住历史。写失败时退回 stderr（宁可脏画面，也不静默丢日志）。
/// 追加**一整行**到日志文件（`O_APPEND` + 单次 `write_all`）。
///
/// F44/S0：多实例并发写同一文件时，按整行一次写可避免半行交错（`O_APPEND` 保证
/// 每次 write 落在文件末尾且不被拆分穿插；行长超过 PIPE_BUF 的极端情形仍可能与另一次
/// 写入交错，登记为已知限制）。
fn append_line(path: &std::path::Path, line: &str) {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let opened = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path);
    match opened {
        Ok(mut file) => {
            let _ = file.write_all(line.as_bytes());
        }
        // 写文件失败时别直接写 stderr：TUI 下会落在输入框那一行（F238）。
        Err(_) => warn(line.trim_end()),
    }
}

/// 宿主子进程 stdout/stderr 的两种管道（转发到宿主 stderr 用）。
enum StreamKind {
    /// `stderr`
    Err(tokio::process::ChildStderr),
    /// `stdout`
    Out(tokio::process::ChildStdout),
}

/// 宿主直接接收的 `sendUserMessage` 队列（不依赖 session sink 初始化时序）。
/// 元素为 `(text, deliverAs)`：`deliverAs` 透传给 `input` 钩子的 `streamingBehavior`。
type PendingSendRequest = (String, Option<String>);
static PENDING_SEND_MESSAGES: std::sync::OnceLock<std::sync::Mutex<Vec<PendingSendRequest>>> =
    std::sync::OnceLock::new();
static PENDING_SEND_READY: std::sync::OnceLock<std::sync::Condvar> = std::sync::OnceLock::new();

fn pending_send_messages() -> &'static std::sync::Mutex<Vec<PendingSendRequest>> {
    PENDING_SEND_MESSAGES.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

fn pending_send_ready() -> &'static std::sync::Condvar {
    PENDING_SEND_READY.get_or_init(std::sync::Condvar::new)
}

/// 等待待注入消息出现（或超时）；替代固定次数 sleep 轮询。
pub fn wait_for_pending_send_messages(timeout: std::time::Duration) -> bool {
    let guard = match pending_send_messages().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let (guard, _timeout) = pending_send_ready()
        .wait_timeout_while(guard, timeout, |queue| queue.is_empty())
        .unwrap_or_else(|error| error.into_inner());
    !guard.is_empty()
}

/// 是否有待注入消息。
pub fn has_pending_send_messages() -> bool {
    pending_send_messages()
        .lock()
        .map(|guard| !guard.is_empty())
        .unwrap_or(false)
}

/// 取出第一条待注入消息（仅文本，兼容旧调用方）。
pub fn take_first_pending_send_message() -> Option<String> {
    take_first_pending_send_request().map(|(text, _deliver_as)| text)
}

/// 取出第一条待注入消息及其 `deliverAs`。
pub fn take_first_pending_send_request() -> Option<PendingSendRequest> {
    pending_send_messages()
        .lock()
        .ok()
        .and_then(|mut guard| (!guard.is_empty()).then(|| guard.remove(0)))
}

/// 取出全部待注入消息（仅文本，兼容旧调用方）。
pub fn take_pending_send_messages() -> Vec<String> {
    take_pending_send_requests()
        .into_iter()
        .map(|(text, _deliver_as)| text)
        .collect()
}

/// 取出全部待注入消息及其 `deliverAs`。
pub fn take_pending_send_requests() -> Vec<PendingSendRequest> {
    pending_send_messages()
        .lock()
        .map(|mut guard| std::mem::take(&mut *guard))
        .unwrap_or_default()
}

impl ExtHost {
    /// 启动并完成握手 + 注册收集。
    pub async fn start(options: HostOptions) -> Result<Self, HostError> {
        // 1) 先监听：端口要在 spawn 之前确定。
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|error| HostError::Spawn(format!("bind loopback: {error}")))?;
        let port = listener
            .local_addr()
            .map_err(|error| HostError::Spawn(format!("local_addr: {error}")))?
            .port();
        // 2) 一次性令牌：只经环境变量传给子进程，不落盘、不进日志。
        let token = uuid::Uuid::new_v4().simple().to_string();
        if !options.node.exists() {
            return Err(HostError::NodeMissing(options.node.display().to_string()));
        }
        let mut command = Command::new(&options.node);
        command
            .arg(&options.runner)
            .current_dir(&options.cwd)
            .env("PI_EXT_ENDPOINT", format!("127.0.0.1:{port}"))
            .env("PI_EXT_TOKEN", &token)
            .env(
                "PI_EXT_EXTENSIONS",
                serde_json::to_string(
                    &options
                        .extensions
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect::<Vec<_>>(),
                )
                .unwrap_or_else(|_| "[]".to_string()),
            )
            // 允许外部覆盖（测试用：声明一个不匹配的版本以验证握手拒绝）。
            .env(
                "PI_EXT_PROTOCOL",
                std::env::var("PI_EXT_PROTOCOL").unwrap_or_else(|_| PROTOCOL_VERSION.to_string()),
            )
            // **宿主不得持有 tty**（F41/P2①）：真机 strace 显示，node 退出时会对继承来的
            // fd 1/2 各做一次 `TCSETS`，把 termios **写回启动时保存的 cooked 模式**；而此刻
            // shell 早已把 tty 设为 raw ⇒ 用户退出后的第一个按键被内核字面回显成 `^[[A`。
            // 因此：stdin 用管道（EOF 即父进程已死，runner 靠它兜底退出），stdout 用管道
            // 吞掉协议外的杂散输出，stderr 也走管道并由宿主**转发到自己的 stderr**
            // （扩展日志不丢，只是不再直接写 tty）。
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        for (key, value) in &options.env {
            command.env(key, value);
        }
        let mut child = command
            .spawn()
            .map_err(|error| HostError::Spawn(error.to_string()))?;
        let pid = child.id();
        let stdin = child.stdin.take();
        // stderr 走管道后必须**转发**（扩展日志/告警原来直接写 tty，改成管道会静默丢弃）。
        // stdout 只可能承载协议外的杂散输出，一并转发，避免污染宿主的正常输出。
        //
        // F42/Q2：**TUI 模式下不能写宿主 stderr** —— 那会把扩展日志（`[remote-control] …`）
        // 直接打进画面，穿插在 `[Extensions]` 段与分隔线之间。此时改写到 `log_path`
        // （`<agentDir>/extensions.log`），由调用方在退出时一次性输出。
        // F44/S0：两条转发任务把行送进**同一个 mpsc 通道**，由单一写任务串行处理：
        //   ①按整行 `O_APPEND` 追加写日志文件（多实例并发时不会半行交错）；
        //   ②同时把同一行存进本实例的内存缓冲，供退出时只输出自己的日志。
        // 串行化的必要性：此前两条任务各自 `append_log`，行与行之间可能交错；
        // 而且退出时按"文件偏移"取增量会把别的实例写进来的行一并带出。
        let log_target = options.log_path.clone();
        let (line_tx, line_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        if let Some(path) = log_target.clone() {
            let sink = options.log_sink.clone();
            tokio::spawn(async move {
                let mut rx = line_rx;
                let mut pending = String::new();
                while let Some(chunk) = rx.recv().await {
                    pending.push_str(&chunk);
                    // 按**整行**落盘：只有看到换行才写，避免把半行推给并发读者。
                    while let Some(index) = pending.find('\n') {
                        let line: String = pending.drain(..=index).collect();
                        append_line(&path, &line);
                        if let Some(sink) = sink.as_ref() {
                            sink.push(&line);
                        }
                    }
                }
                if !pending.is_empty() {
                    append_line(&path, &pending);
                    if let Some(sink) = sink.as_ref() {
                        sink.push(&pending);
                    }
                }
            });
        }
        for (label, stream) in [
            ("stderr", child.stderr.take().map(StreamKind::Err)),
            ("stdout", child.stdout.take().map(StreamKind::Out)),
        ] {
            let Some(stream) = stream else { continue };
            let target = log_target.clone();
            let line_tx = line_tx.clone();
            tokio::spawn(async move {
                use tokio::io::AsyncReadExt;
                let mut buffer = [0u8; 4096];
                macro_rules! pump {
                    ($pipe:expr) => {
                        loop {
                            match $pipe.read(&mut buffer).await {
                                Ok(0) | Err(_) => break,
                                Ok(count) => {
                                    let text =
                                        String::from_utf8_lossy(&buffer[..count]).to_string();
                                    match target.as_deref() {
                                        Some(_path) => {
                                            if line_tx.send(text).is_err() {
                                                break;
                                            }
                                        }
                                        None => eprint!("{text}"),
                                    }
                                }
                            }
                        }
                    };
                }
                match stream {
                    StreamKind::Err(mut pipe) => pump!(pipe),
                    StreamKind::Out(mut pipe) => pump!(pipe),
                }
                let _ = label;
            });
        }
        drop(line_tx);
        // 3) 等子进程连上（超时后杀掉，避免留下孤儿）。
        let accept = tokio::time::timeout(Duration::from_millis(10_000), listener.accept()).await;
        let stream: TcpStream = match accept {
            Ok(Ok((stream, _addr))) => stream,
            Ok(Err(error)) => {
                let _ = child.kill().await;
                return Err(HostError::Io(format!("accept: {error}")));
            }
            Err(_elapsed) => {
                let _ = child.kill().await;
                return Err(HostError::Protocol("connect timeout".to_string()));
            }
        };
        // **只接受一个连接**：拿到连接后立刻关掉监听，后续连接会被拒（端口不再 listen）。
        drop(listener);
        stream
            .set_nodelay(true)
            .map_err(|error| HostError::Io(error.to_string()))?;
        let (read_half, writer) = stream.into_split();
        let mut host = Self {
            child,
            _stdin: stdin,
            load_errors: Vec::new(),
            markdown_transformer_count: 0,
            reader: BufReader::new(read_half),
            wire: std::sync::Arc::new(Wire {
                writer: std::sync::Arc::new(tokio::sync::Mutex::new(writer)),
                pending: std::sync::Arc::new(tokio::sync::Mutex::new(
                    std::collections::HashMap::new(),
                )),
                next_id: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
                in_flight: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }),
            handshake: Handshake::new(token),
            tools: Vec::new(),
            commands: Vec::new(),
            events: Vec::new(),
            payload_none_events: Vec::new(),
            lazy_events: Vec::new(),
            flags: Vec::new(),
            pid,
            port,
            state: std::sync::Arc::new(std::sync::Mutex::new(HostState::default())),
        };

        // 4) 握手 + 注册收集（两步都走 `pump`，只是期望的 Step 不同）。
        host.pump_until_ready().await?;
        Ok(host)
    }

    /// 子进程 pid（测试用于 kill -9；生产只用于日志）。
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// 按需重渲染扩展 UI（F38/K4）：`kind` 为 `footer` / `widget`。
    ///
    /// 超时 200ms（ref 的每帧渲染是同步的，宿主侧必须有上限）；超时/报错由调用方回落原生渲染。
    pub async fn invoke_render_ui(
        &mut self,
        kind: &str,
        key: &str,
        width: usize,
        digest: &str,
        timeout: Duration,
    ) -> Result<Option<Vec<String>>, HostError> {
        let method = if kind == "footer" {
            "ext.render.footer"
        } else {
            "ext.render.widget"
        };
        let response = self
            .call(
                method,
                json!({ "key": key, "width": width, "digest": digest }),
                timeout,
            )
            .await?;
        Ok(response.get("lines").and_then(|lines| {
            lines.as_array().map(|items| {
                items
                    .iter()
                    .map(|item| item.as_str().unwrap_or_default().to_string())
                    .collect()
            })
        }))
    }

    /// 把**一批**工具行渲染委托给扩展的原型补丁（F48/X3 + F50/Z1）。
    ///
    /// ref 机制：`pi-ai-summary/src/adapters/tool-render.ts:246-252` 直接替换
    /// `ToolExecutionComponent.prototype.render`。宿主在 runner 里为每行构造同名对象、
    /// 调它的 `render(width)`，把行文本回传给 Rust。
    ///
    /// **批量**是本方法的要点：一条 RPC 处理全部行、只回一条响应，调用方据此只重绘一次。
    /// 逐条请求会让"视口上方的行"每变一次就触发一次整屏重绘
    /// （ref `tui-main-screen.ts:455-459` 的 `firstChanged < prevViewportTop ⇒ fullRender`）。
    ///
    /// 超时 1s（批量要跑上千行的 JS `render()`；单行时远小于此）。
    /// 返回 `(toolCallId, 行)`；`None` = 该行没有扩展接管 ⇒ 调用方走原生渲染。
    pub async fn invoke_render_tool_batch(
        &mut self,
        rows: Vec<Value>,
        width: usize,
    ) -> Result<Vec<(String, Option<Vec<String>>)>, HostError> {
        let response = self
            .call(
                "ext.render.tool",
                json!({ "rows": rows, "width": width }),
                Duration::from_secs(1),
            )
            .await?;
        let mut out = Vec::new();
        if let Some(items) = response.get("rows").and_then(|value| value.as_array()) {
            for item in items {
                let id = item
                    .get("id")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_string();
                let lines = item
                    .get("lines")
                    .and_then(|value| value.as_array())
                    .map(|values| {
                        values
                            .iter()
                            .map(|line| line.as_str().unwrap_or_default().to_string())
                            .collect::<Vec<String>>()
                    });
                out.push((id, lines));
            }
        }
        // 逐行的错误：回 `lines:null`（回落原生渲染）之外，把原因交给调用方记录，
        // 否则"扩展在某宽度下抛错"会表现成"折叠功能偶尔不生效"，无从定位（F51 实测）。
        if std::env::var_os("PI_TOOL_ROW_ERRORS").is_some() {
            if let Some(items) = response.get("rows").and_then(|value| value.as_array()) {
                for item in items {
                    if let Some(error) = item.get("error").and_then(|value| value.as_str()) {
                        warn(&format!(
                            "[tool-row] {} -> {error}",
                            item.get("id")
                                .and_then(|value| value.as_str())
                                .unwrap_or("-")
                        ));
                    }
                }
            }
        }
        if out.is_empty() {
            if let Some(error) = response.get("error").and_then(|value| value.as_str()) {
                return Err(HostError::Protocol(format!("ext.render.tool: {error}")));
            }
        }
        Ok(out)
    }

    /// 让扩展给出**思考块的折叠标签**（F51/Z1）。
    ///
    /// ref 机制：`pi-ai-summary/src/adapters/thinking-label.ts:489-526` 替换
    /// `AssistantMessageComponent.prototype.updateContent`，在里面写
    /// `row.hiddenThinkingLabel = buildThinkingLabel(...)`（`:346`）。
    /// 宿主建一个组件实例跑它，再把标签读回来；`None` = 没有扩展接管。
    /// 扩展注册的 Markdown 变换器个数（握手时上报；0 = 不必为渲染走 RPC）。
    #[must_use]
    pub fn markdown_transformer_count(&self) -> usize {
        self.markdown_transformer_count
    }

    /// 把一段 Markdown 交给扩展**渲染前**改写（ref `types.ts:1473`）。
    ///
    /// 真实使用方 `pi-secrets` 用它把密钥替换成掩码（`src/index.ts:326`），
    /// 保证密钥不进终端 scrollback。多扩展时按注册顺序**链式**应用（runner 侧做）。
    pub async fn transform_markdown(
        &mut self,
        markdown: &str,
        width: usize,
    ) -> Result<String, HostError> {
        let response = self
            .call(
                "ext.markdown.transform",
                json!({ "markdown": markdown, "width": width }),
                Duration::from_secs(5),
            )
            .await?;
        Ok(response
            .get("markdown")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(markdown)
            .to_string())
    }

    pub async fn invoke_render_thinking(
        &mut self,
        content: Value,
    ) -> Result<(Option<String>, bool), HostError> {
        let response = self
            .call(
                "ext.render.thinking",
                // `hidden` 明确带上**隐藏态**语义：ref 只有隐藏时才渲染这个标签
                // （`assistant-message.ts:143-145` 的 `hidden ? Text(label) : Markdown(全文)`）
                // ⇒ 扩展侧按隐藏态构造组件（`runner.mjs` 用它设 `hideThinkingBlock`）。
                json!({ "content": content, "hidden": true }),
                Duration::from_secs(2),
            )
            .await?;
        Ok((
            response
                .get("label")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            response
                .get("hidden")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
        ))
    }

    /// 批量取"折叠标签 + 折叠状态"。
    ///
    /// `hidden` 是**宿主当前**的折叠状态；返回的 bool 是扩展跑完
    /// `updateContent` 之后的实际值（`pi-ai-summary` 在"用户没有显式设置
    /// `hideThinkingBlock`"时会把 row 的该字段改成 true，ref 由组件字段决定渲染）。
    pub async fn invoke_render_thinking_batch(
        &mut self,
        contents: Vec<Value>,
        hidden: bool,
    ) -> Result<Vec<(Option<String>, bool)>, HostError> {
        let items: Vec<Value> = contents
            .into_iter()
            .map(|content| json!({ "content": content, "hidden": hidden }))
            .collect();
        let response = self
            .call(
                "ext.render.thinking.batch",
                json!({ "items": items }),
                Duration::from_secs(5),
            )
            .await?;
        let items = response
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(items
            .iter()
            .map(|item| {
                (
                    item.get("label")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    item.get("hidden")
                        .and_then(Value::as_bool)
                        .unwrap_or(hidden),
                )
            })
            .collect())
    }

    /// 该工具在宿主侧**是否有定义**（F51/Z0）。
    ///
    /// 走独立方法而不是复用 `ext.render`：`ext.render` 的"没有帧"既可能是
    /// "工具有定义但没有 renderCall"，也可能是"工具完全没有定义"，两者在 ref 里的
    /// 回退**不同**（`tool-execution.ts:316-320` 的 `createCallFallback` 只显示工具名；
    /// `:421-432` 的 `formatToolExecution` 显示名字 + 缩进 JSON）。
    pub async fn invoke_tool_known(&mut self, tool_name: &str) -> Result<Option<bool>, HostError> {
        let response = self
            .call(
                "ext.tool.known",
                json!({ "toolName": tool_name }),
                Duration::from_secs(2),
            )
            .await?;
        Ok(response.get("known").and_then(serde_json::Value::as_bool))
    }

    /// 调用扩展注册的命令（ref `agent-session.ts:1766-1789`）。
    pub async fn invoke_command(
        &mut self,
        name: &str,
        args: &str,
        timeout: Duration,
    ) -> Result<Value, HostError> {
        self.call(
            "ext.command.invoke",
            json!({ "commandName": name, "args": args }),
            timeout,
        )
        .await
    }

    /// 设置 UI 上行通道（TUI 在启动时调用；`None` = 保持 stderr/记账行为）。
    pub fn set_ui_sink(&mut self, sink: Option<std::sync::mpsc::Sender<UiFrame>>) {
        if let Ok(mut state) = self.state.lock() {
            state.ui_sink = sink;
        }
    }

    /// 把一次按键转发给扩展的自定义组件（`ext.custom.input`）。
    pub async fn custom_input(&mut self, key: &str, width: usize) -> Result<Value, HostError> {
        self.call(
            "ext.custom.input",
            json!({ "key": key, "width": width }),
            Duration::from_secs(5),
        )
        .await
    }

    /// 跑扩展的渲染钩子（ref `tool-execution.ts:26-33`），返回降级帧；无渲染器时 `None`。
    pub async fn invoke_render(
        &mut self,
        tool_name: &str,
        phase: &str,
        payload: Value,
        width: usize,
    ) -> Result<Option<Value>, HostError> {
        let response = self
            .call(
                "ext.render",
                json!({
                    "toolName": tool_name,
                    "phase": phase,
                    "args": payload.get("args").cloned().unwrap_or(Value::Null),
                    "result": payload.get("result").cloned().unwrap_or(Value::Null),
                    "options": payload.get("options").cloned().unwrap_or(Value::Null),
                    "width": width,
                }),
                Duration::from_secs(2),
            )
            .await?;
        Ok(response
            .get("frames")
            .cloned()
            .filter(|value| !value.is_null()))
    }

    /// 设置宿主动作通道（`createBashToolDefinition` 等需要宿主执行的工具）。
    pub fn set_action_sink(&mut self, sink: Option<std::sync::mpsc::Sender<ActionCall>>) {
        if let Ok(mut state) = self.state.lock() {
            state.action_sink = sink;
        }
    }

    /// 设置会话写入的上行通道（`pi.appendEntry`）。
    pub fn set_session_sink(&mut self, sink: Option<std::sync::mpsc::Sender<SessionCmd>>) {
        if let Ok(mut state) = self.state.lock() {
            state.session_sink = sink;
        }
    }

    /// 设置阻塞式 UI 询问的上行通道。
    pub fn set_ui_ask(&mut self, ask: Option<std::sync::mpsc::Sender<UiAsk>>) {
        if let Ok(mut state) = self.state.lock() {
            state.ui_ask = ask;
        }
    }

    /// 设置发给扩展的 ctx 快照（`cwd`/`model`/`thinkingLevel`/`mode`/`hasUI` 等）。
    /// 记录终端尺寸（`host.ui.custom.open` 的应答用它算 overlay 宽度）。
    pub fn set_term_size(&mut self, cols: usize, rows: usize) {
        if let Ok(mut state) = self.state.lock() {
            state.term_size = Some((cols, rows));
        }
    }

    pub fn set_ctx(&mut self, ctx: Value) {
        if let Ok(mut state) = self.state.lock() {
            state.ctx = ctx;
        }
    }

    /// 最近一次 `host.ui.setStatus` 的 `(key, text)`（本批只记录）。
    #[must_use]
    pub fn last_status(&self) -> Option<(String, String)> {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.last_status.clone())
    }

    /// 握手用的 loopback 端口（测试用于验证"第二个连接被拒"）。
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 已注册的工具。
    #[must_use]
    pub fn tools(&self) -> &[ToolSpec] {
        &self.tools
    }

    /// 已注册的命令名（本批只用于观测/计数，未接分发）。
    #[must_use]
    pub fn commands(&self) -> &[crate::handshake::CommandSpec] {
        &self.commands
    }

    /// 走 actor 阻塞读取的按键转发（连接空闲时用）。
    pub async fn custom_render_actor(&mut self, width: usize) -> Result<Value, HostError> {
        self.call(
            "ext.custom.render",
            serde_json::json!({ "width": width }),
            Duration::from_secs(5),
        )
        .await
    }

    pub async fn custom_input_actor(
        &mut self,
        key: &str,
        width: usize,
    ) -> Result<Value, HostError> {
        self.call(
            "ext.custom.input",
            serde_json::json!({ "key": key, "width": width }),
            Duration::from_secs(5),
        )
        .await
    }

    /// 跨线程共享的写端与应答路由（UI 按键用）。
    #[must_use]
    pub fn wire(&self) -> std::sync::Arc<Wire> {
        std::sync::Arc::clone(&self.wire)
    }

    /// 当前 ctx 快照的克隆。
    fn ctx_clone(&self) -> Value {
        self.state
            .lock()
            .map(|state| state.ctx.clone())
            .unwrap_or(Value::Null)
    }

    /// 扩展注册的 flag。
    /// 单个扩展的加载失败（F19；`ext.ready.loadErrors`）。
    #[must_use]
    pub fn load_errors(&self) -> &[(String, String)] {
        &self.load_errors
    }

    pub fn flags(&self) -> &[crate::handshake::FlagSpec] {
        &self.flags
    }

    /// 下发命令行解析好的 flag 值（`pi.getFlag` 读它）。
    pub async fn set_flag_values(
        &mut self,
        values: Value,
        timeout: Duration,
    ) -> Result<Value, HostError> {
        self.call("ext.flags.values", json!({ "values": values }), timeout)
            .await
    }

    /// 扩展订阅的事件名（本批只用于观测/计数）。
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

    /// 关掉子进程：关 stdin（EOF）→ 等 2 s → 强杀。
    ///
    /// 取 `&mut self`（不是消费 self）：actor 线程需要在同一实例上关闭后退出循环。
    pub async fn shutdown(&mut self) {
        self._stdin.take();
        let _ = tokio::time::timeout(Duration::from_millis(2_000), self.child.wait()).await;
        let _ = self.child.start_kill();
    }

    /// 调用扩展工具。
    pub async fn invoke_tool(
        &mut self,
        name: &str,
        arguments: Value,
        timeout: Duration,
    ) -> Result<Value, HostError> {
        if !self.tools.iter().any(|tool| tool.name == name) {
            return Err(HostError::UnknownTool(name.to_string()));
        }
        self.call(
            "ext.tool.invoke",
            json!({"toolName": name, "args": arguments, "ctx": self.ctx_clone()}),
            timeout,
        )
        .await
    }

    /// 分发一个事件（`ext.event`，协议 §3.1）。返回扩展回的 `{handled, errors}`。
    ///
    /// 语义（本批）：**通知**——扩展的返回值被忽略；处理器抛错只记录，不影响主流程。
    /// 超时由调用方给（`protocol.md` §4 对无返回值事件没有硬性上限，默认 2 s）。
    pub async fn emit_event(
        &mut self,
        name: &str,
        payload: Value,
        timeout: Duration,
    ) -> Result<Value, HostError> {
        self.call(
            "ext.event",
            json!({"name": name, "payload": payload, "ctx": self.ctx_clone()}),
            timeout,
        )
        .await
    }

    /// 分发一个**有返回值**的事件（`tool_call` / `tool_result`），返回扩展给出的结果。
    ///
    /// 超时按"无处理器"处理（返回 `Ok(None)` 并已由调用方记录），与 ref 中
    /// "处理器不存在/抛错 ⇒ 不拦截、不替换"的降级一致（`runner.ts:1136-1153`、`:1080-1135`）。
    pub async fn emit_event_value(
        &mut self,
        name: &str,
        payload: Value,
        timeout: Duration,
    ) -> Result<Option<Value>, HostError> {
        self.emit_event_value_with_timeout(name, payload, Some(timeout))
            .await
    }

    /// 派发有返回值事件，不设置宿主侧硬超时。
    ///
    /// `agent_before_settle` 使用此路径：ref 的边界处理器可以有意等待退避，
    /// 宿主必须等它返回，不能把普通事件的 10 秒限制套进来。
    pub async fn emit_event_value_unbounded(
        &mut self,
        name: &str,
        payload: Value,
    ) -> Result<Option<Value>, HostError> {
        self.emit_event_value_with_timeout(name, payload, None)
            .await
    }

    async fn emit_event_value_with_timeout(
        &mut self,
        name: &str,
        payload: Value,
        timeout: Option<Duration>,
    ) -> Result<Option<Value>, HostError> {
        let request = self
            .call_with_timeout(
                "ext.event",
                json!({"name": name, "payload": payload, "ctx": self.ctx_clone()}),
                timeout,
            )
            .await;
        match request {
            Ok(value) => {
                if std::env::var_os("PI_EXT_DEBUG_HOOKS").is_some() {
                    warn(&format!("[hook] raw {name} -> {value}"));
                }
                let errors = value.get("errors").and_then(Value::as_array);
                if let Some(errors) = errors {
                    for error in errors {
                        if let Some(text) = error.as_str() {
                            warn(&format!("pi-rs: 扩展事件 {name} 处理器失败：{text}"));
                        }
                    }
                }
                Ok(value.get("result").cloned().filter(|item| !item.is_null()))
            }
            Err(error @ HostError::Protocol(_)) => {
                // 超时：提示一次并降级为"无处理器"。
                warn(&format!(
                    "pi-rs: 扩展事件 {name} 超时/失败（{error}），已按无处理器处理"
                ));
                Ok(None)
            }
            Err(other) => Err(other),
        }
    }

    /// 发一条请求并等响应；期间扩展发起的请求（例如 `host.log`）会被就地应答。
    pub async fn call(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, HostError> {
        self.call_with_timeout(method, params, Some(timeout)).await
    }

    async fn call_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, HostError> {
        // 每个请求都带上当前 ctx 快照（`types.ts:313-353`）：扩展侧的 `ctx` 是**活的**
        // 只读对象，`ext.render.footer` / `ext.render` / `ext.render.tool` 这类"只读渲染"
        // 请求也必须看到最新的 `cwd` / `thinkingLevel` / `availableProviderCount`。
        // 此前只有工具调用与事件带 ctx ⇒ 页脚工厂闭包里永远是启动那一刻的快照
        // （真机 G2：恢复会话后页脚恒为 `thinking off`）。
        let params = match params {
            Value::Object(mut map) => {
                if !map.contains_key("ctx") {
                    map.insert("ctx".to_string(), self.ctx_clone());
                }
                Value::Object(map)
            }
            other => other,
        };
        self.wire
            .in_flight
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _guard = InFlightGuard(std::sync::Arc::clone(&self.wire.in_flight));
        let id = self
            .wire
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            .saturating_add(1);
        let line = encode_request(&Request {
            jsonrpc: "2.0".to_string(),
            id,
            method: method.to_string(),
            params,
        });
        self.write_line(&line).await?;
        let deadline = timeout.map(|duration| tokio::time::Instant::now() + duration);
        loop {
            let frame = if let Some(deadline) = deadline {
                tokio::time::timeout_at(deadline, self.read_frame())
                    .await
                    .map_err(|_| HostError::Protocol(format!("timeout waiting for `{method}`")))??
            } else {
                self.read_frame().await?
            };
            match frame {
                Frame::Response(response) if response.id == id => {
                    if let Some(error) = response.error {
                        return Err(HostError::Protocol(format!(
                            "{} (code {})",
                            error.message, error.code
                        )));
                    }
                    // 关闭 `in_flight` 之前把**已经登记**的直连请求排干：
                    // 否则"读到 in_flight>0 → 本循环退出 → 直连请求无人读应答"的窗口会让
                    // `custom_input` 白等 5s（见 LIMITATIONS 的 E4g 条目）。
                    self.drain_pending().await;
                    return Ok(response.result.unwrap_or(Value::Null));
                }
                // 别的请求的应答（并发场景，例如 invoke 期间 UI 按键的 `ext.custom.input`）：
                // 路由给登记它的线程；没人认领才丢弃。
                Frame::Response(response) => {
                    let sender = {
                        let mut pending = self.wire.pending.lock().await;
                        pending.remove(&response.id)
                    };
                    if let Some(sender) = sender {
                        let value = match response.error {
                            Some(error) => {
                                Value::String(format!("{} (code {})", error.message, error.code))
                            }
                            None => response.result.unwrap_or(Value::Null),
                        };
                        let _ = sender.send(value);
                    }
                    continue;
                }
                Frame::Request(incoming) => {
                    Self::handle_inbound(&self.wire, &self.state, incoming).await?;
                    continue;
                }
            }
        }
    }

    /// **空闲时服务一条入站帧**：只处理 runner 发来的 `host.*` 请求（或迟到的应答），
    /// 等不到帧就返回。
    ///
    /// 为什么需要它：宿主原本**只在"自己正在等某个请求的应答"时读帧**
    /// （[`Self::call_with_timeout`] 的循环），而 `session_start` / `agent_end` 这类**通知**
    /// 派发完就没人读了 ⇒ runner 在通知处理器里发出的 `host.*` 请求（最典型的是
    /// `ctx.ui.custom` 打开 overlay 的 `host.term.size` / `host.ui.custom.open`）
    /// **永久挂住**，overlay 一帧都不画（F351/F352 实测）。
    ///
    /// 由 actor 线程在自己的空闲窗口调用（见 `actor::actor_main`），因此与
    /// [`Self::call_with_timeout`] 串行、不会两个读者抢同一个 socket。
    pub async fn service_inbound_once(
        &mut self,
        wait: std::time::Duration,
    ) -> Result<(), HostError> {
        let frame = match tokio::time::timeout(wait, self.read_frame()).await {
            Ok(Ok(frame)) => frame,
            Ok(Err(error)) => return Err(error),
            // 空闲窗口内没有帧：正常返回。
            Err(_elapsed) => return Ok(()),
        };
        match frame {
            Frame::Response(response) => {
                let sender = {
                    let mut pending = self.wire.pending.lock().await;
                    pending.remove(&response.id)
                };
                if let Some(sender) = sender {
                    let value = match response.error {
                        Some(error) => {
                            Value::String(format!("{} (code {})", error.message, error.code))
                        }
                        None => response.result.unwrap_or(Value::Null),
                    };
                    let _ = sender.send(value);
                }
                Ok(())
            }
            Frame::Request(incoming) => {
                Self::handle_inbound(&self.wire, &self.state, incoming).await
            }
        }
    }

    /// 读一帧；子进程关闭连接 ⇒ `Exited`。
    async fn read_frame(&mut self) -> Result<Frame, HostError> {
        read_frame_from(&mut self.reader, &mut self.child).await
    }

    /// 排干已登记的直连请求（每次读最多等 50ms，最多 20 次）。
    ///
    /// 由**即将退出**的读取循环调用：保证在 `in_flight` 归零前服务完已登记的请求。
    pub(crate) async fn drain_pending(&mut self) {
        for _ in 0..20 {
            let has_pending = {
                let pending = self.wire.pending.lock().await;
                !pending.is_empty()
            };
            if !has_pending {
                return;
            }
            let frame = tokio::time::timeout(Duration::from_millis(50), self.read_frame()).await;
            let Ok(Ok(frame)) = frame else {
                return;
            };
            self.route_frame(frame).await;
        }
    }

    /// 把一帧响应路由给登记它的线程；非响应帧忽略。
    async fn route_frame(&mut self, frame: Frame) {
        let Frame::Response(response) = frame else {
            return;
        };
        let sender = {
            let mut pending = self.wire.pending.lock().await;
            pending.remove(&response.id)
        };
        if let Some(sender) = sender {
            let value = match response.error {
                Some(error) => Value::String(format!("{} (code {})", error.message, error.code)),
                None => response.result.unwrap_or(Value::Null),
            };
            let _ = sender.send(value);
        }
    }

    /// 处理一条**入站请求**（扩展→宿主）并写回应答。
    ///
    /// 抽成独立方法是为常驻 reader 任务铺路（E4h）：任务与 actor 走同一条处理路径。
    async fn handle_inbound(
        wire: &std::sync::Arc<Wire>,
        state: &std::sync::Arc<std::sync::Mutex<HostState>>,
        incoming: crate::protocol::Incoming,
    ) -> Result<(), HostError> {
        // 本批认三类：`host.log`（调试）、`host.ui.notify`（原样打到 stderr，
        // ref 在 print/rpc 也是输出到流）、`host.ui.setStatus`（记录待 TUI 接线）。
        let response = match incoming.method.as_str() {
            "host.log" => {
                if let Some(text) = incoming.params.get("message").and_then(Value::as_str) {
                    warn(&format!("[ext] {text}"));
                }
                encode_response(incoming.id, Ok(Value::Null))
            }
            "host.ui.notify" => {
                let text = incoming
                    .params
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let kind = incoming
                    .params
                    .get("type")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let forwarded = state
                    .lock()
                    .ok()
                    .and_then(|s| s.ui_sink.clone())
                    .as_ref()
                    .is_some_and(|sink| {
                        sink.send(UiFrame::Notify {
                            message: text.clone(),
                            kind: kind.clone(),
                        })
                        .is_ok()
                    });
                if !forwarded {
                    warn(&format!("[ext] {text}"));
                }
                encode_response(incoming.id, Ok(Value::Null))
            }
            // F28/S1：`ctx.ui.setToolsExpanded(boolean)`（ref `types.ts:2586`）。
            // TUI 的实际展开目前由 `/expand` 类命令控制，这里只记录状态并回执，避免扩展抛错。
            "host.ui.setToolsExpanded" => {
                let expanded = incoming
                    .params
                    .get("expanded")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                // 通知 TUI：只记状态不驱动渲染时，扩展的 `setToolsExpanded` 是空操作
                // （LIMITATIONS F28 的这条限制由此解除）。
                let _ = state.lock().ok().map(|mut guard| {
                    guard.tools_expanded = expanded;
                    if let Some(sink) = guard.ui_sink.clone() {
                        let _ = sink.send(UiFrame::SetToolsExpanded { expanded });
                    }
                });
                encode_response(incoming.id, Ok(Value::Null))
            }
            "host.ui.setStatus" => {
                let key = incoming
                    .params
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let text = incoming
                    .params
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let _ = state
                    .lock()
                    .ok()
                    .and_then(|s| s.ui_sink.clone())
                    .as_ref()
                    .map(|sink| {
                        sink.send(UiFrame::SetStatus {
                            key: key.clone(),
                            text: Some(text.clone()),
                        })
                    });
                if let Ok(mut state) = state.lock() {
                    state.last_status = Some((key, text));
                }
                encode_response(incoming.id, Ok(Value::Null))
            }
            "host.action.call" => {
                let action = incoming
                    .params
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let args = incoming.params.get("args").cloned().unwrap_or(Value::Null);
                let Some(sink) = state.lock().ok().and_then(|s| s.action_sink.clone()) else {
                    let response = encode_response(
                        incoming.id,
                        Err(crate::protocol::RpcError {
                            code: -32603,
                            message: "host action unavailable".to_string(),
                        }),
                    );
                    wire.write_line(&response).await?;
                    return Ok(());
                };
                let (tx, rx) = tokio::sync::oneshot::channel();
                if sink
                    .send(ActionCall {
                        action,
                        args,
                        reply: tx,
                    })
                    .is_err()
                {
                    let response = encode_response(
                        incoming.id,
                        Err(crate::protocol::RpcError {
                            code: -32603,
                            message: "host action unavailable".to_string(),
                        }),
                    );
                    wire.write_line(&response).await?;
                    return Ok(());
                }
                match tokio::time::timeout(UI_ASK_TIMEOUT, rx).await {
                    Ok(Ok(value)) => encode_response(incoming.id, Ok(value)),
                    _other => encode_response(
                        incoming.id,
                        Ok(
                            json!({"content": [{"type": "text", "text": "host action timed out"}], "isError": true}),
                        ),
                    ),
                }
            }
            "host.session.sendUserMessage" => {
                let text = incoming
                    .params
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let deliver_as = incoming
                    .params
                    .get("deliverAs")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let slot = PENDING_SEND_MESSAGES.get_or_init(|| std::sync::Mutex::new(Vec::new()));
                if let Ok(mut guard) = slot.lock() {
                    guard.push((text, deliver_as));
                }
                pending_send_ready().notify_all();
                encode_response(incoming.id, Ok(Value::Null))
            }
            "host.session.setLabel" => {
                let entry_id = incoming
                    .params
                    .get("entryId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let label = incoming
                    .params
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let sink = state.lock().ok().and_then(|s| s.session_sink.clone());
                if let Some(sink) = sink {
                    let _ = sink.send(SessionCmd::SetLabel { entry_id, label });
                    encode_response(incoming.id, Ok(Value::Null))
                } else {
                    encode_response(
                        incoming.id,
                        Err(crate::protocol::RpcError {
                            code: -32000,
                            message: "没有会话，无法设置标记".to_string(),
                        }),
                    )
                }
            }
            "host.tools.setActive" => {
                let names = incoming
                    .params
                    .get("names")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let sink = state.lock().ok().and_then(|s| s.session_sink.clone());
                if let Some(sink) = sink {
                    let _ = sink.send(SessionCmd::SetActiveTools { names });
                    encode_response(incoming.id, Ok(Value::Null))
                } else {
                    encode_response(
                        incoming.id,
                        Err(crate::protocol::RpcError {
                            code: -32000,
                            message: "没有会话，无法设置活动工具".to_string(),
                        }),
                    )
                }
            }
            "host.thinking.setLevel" => {
                let level = incoming
                    .params
                    .get("level")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let sink = state.lock().ok().and_then(|s| s.session_sink.clone());
                if let Some(sink) = sink {
                    let _ = sink.send(SessionCmd::SetThinkingLevel { level });
                    encode_response(incoming.id, Ok(Value::Null))
                } else {
                    encode_response(
                        incoming.id,
                        Err(crate::protocol::RpcError {
                            code: -32000,
                            message: "没有会话文件，无法设置思考档位".to_string(),
                        }),
                    )
                }
            }
            "host.session.setName" => {
                let name = incoming
                    .params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let sink = state.lock().ok().and_then(|s| s.session_sink.clone());
                if let Some(sink) = sink {
                    let _ = sink.send(SessionCmd::SetSessionName { name });
                    encode_response(incoming.id, Ok(Value::Null))
                } else {
                    encode_response(
                        incoming.id,
                        Err(crate::protocol::RpcError {
                            code: -32000,
                            message: "没有会话文件，无法设置会话名".to_string(),
                        }),
                    )
                }
            }
            "host.session.getLeafId" => {
                // 当前会话叶子（ref `session-manager.ts:1469` 的 `this.leafId`）。
                // 与"文件最后一条"不同：分叉后导航到中间节点时两者不相等。
                let leaf = state
                    .lock()
                    .ok()
                    .and_then(|s| s.leaf_getter.as_ref().and_then(|getter| getter()))
                    .map_or(Value::Null, Value::String);
                encode_response(incoming.id, Ok(leaf))
            }
            "host.session.getName" => {
                // 会话名由产品层维护在 ctx 快照里（`sessionName` 键），
                // 这里直接读回给扩展——ref 的 `getSessionName()` 是同步取值
                // （`agent-session.ts:3565-3567` 读 `sessionManager.getSessionName()`）。
                let name = state
                    .lock()
                    .ok()
                    .and_then(|s| s.ctx.get("sessionName").cloned())
                    .unwrap_or(Value::Null);
                encode_response(incoming.id, Ok(name))
            }
            "host.session.appendEntry" => {
                let custom_type = incoming
                    .params
                    .get("customType")
                    .and_then(Value::as_str)
                    .unwrap_or("custom")
                    .to_string();
                let data = incoming.params.get("data").cloned().unwrap_or(Value::Null);
                let forwarded = state
                    .lock()
                    .ok()
                    .and_then(|s| s.session_sink.clone())
                    .as_ref()
                    .is_some_and(|sink| {
                        sink.send(SessionCmd::AppendEntry {
                            custom_type: custom_type.clone(),
                            data: data.clone(),
                        })
                        .is_ok()
                    });
                if forwarded {
                    encode_response(incoming.id, Ok(Value::Null))
                } else {
                    encode_response(
                        incoming.id,
                        Err(crate::protocol::RpcError {
                            code: -32603,
                            message: "session writer unavailable".to_string(),
                        }),
                    )
                }
            }
            "host.ui.setWidget" => {
                let key = incoming
                    .params
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let lines = incoming
                    .params
                    .get("lines")
                    .and_then(Value::as_array)
                    .map(|list| {
                        list.iter()
                            .map(|line| line.as_str().unwrap_or_default().to_string())
                            .collect::<Vec<_>>()
                    });
                let placement = incoming
                    .params
                    .get("placement")
                    .and_then(Value::as_str)
                    .unwrap_or("aboveEditor")
                    .to_string();
                // ref `interactive-mode.ts:2318-2333`：字符串数组与组件工厂的排版不同，
                // 由 runner 声明来源（`fromLines`），宿主据此决定是否补 1 列内边距。
                let from_lines = incoming
                    .params
                    .get("fromLines")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let _ = state
                    .lock()
                    .ok()
                    .and_then(|s| s.ui_sink.clone())
                    .as_ref()
                    .map(|sink| {
                        sink.send(UiFrame::SetWidget {
                            key,
                            lines,
                            placement,
                            from_lines,
                        })
                    });
                encode_response(incoming.id, Ok(Value::Null))
            }
            "host.term.size" => {
                let size = state
                    .lock()
                    .ok()
                    .and_then(|state| state.term_size)
                    .unwrap_or((80, 24));
                encode_response(
                    incoming.id,
                    Ok(json!({ "width": size.0, "height": size.1 })),
                )
            }
            "host.ui.custom.open" => {
                let lines = incoming
                    .params
                    .get("lines")
                    .and_then(Value::as_array)
                    .map(|list| {
                        list.iter()
                            .map(|line| line.as_str().unwrap_or_default().to_string())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let _ = state
                    .lock()
                    .ok()
                    .and_then(|s| s.ui_sink.clone())
                    .as_ref()
                    .map(|sink| {
                        let overlay = incoming
                            .params
                            .get("overlay")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let options = incoming.params.get("overlayOptions").cloned();
                        sink.send(UiFrame::CustomOpen {
                            lines,
                            overlay,
                            options,
                        })
                    });
                // 真实终端尺寸：runner 用它按 `overlayOptions` 解析盒宽（ref
                // `tui.ts:1299-1310`：先算宽度、再以该宽度渲染组件）。
                let size = state
                    .lock()
                    .ok()
                    .and_then(|state| state.term_size)
                    .unwrap_or((80, 24));
                encode_response(
                    incoming.id,
                    Ok(json!({ "width": size.0, "height": size.1 })),
                )
            }
            "host.ui.custom.close" => {
                let _ = state
                    .lock()
                    .ok()
                    .and_then(|s| s.ui_sink.clone())
                    .map(|sink| sink.send(UiFrame::CustomClose));
                encode_response(incoming.id, Ok(Value::Null))
            }
            "host.ui.setTheme" => {
                let name = incoming
                    .params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let _ = state
                    .lock()
                    .ok()
                    .and_then(|s| s.ui_sink.clone())
                    .map(|sink| sink.send(UiFrame::SetTheme { name }));
                encode_response(incoming.id, Ok(Value::Null))
            }
            "host.ui.setEditorText" => {
                let text = incoming
                    .params
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let append = incoming
                    .params
                    .get("append")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let _ = state
                    .lock()
                    .ok()
                    .and_then(|s| s.ui_sink.clone())
                    .map(|sink| sink.send(UiFrame::SetEditorText { text, append }));
                encode_response(incoming.id, Ok(Value::Null))
            }
            "host.ui.setWorkingMessage" => {
                let message = incoming
                    .params
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let _ = state
                    .lock()
                    .ok()
                    .and_then(|s| s.ui_sink.clone())
                    .map(|sink| sink.send(UiFrame::SetWorkingMessage { message }));
                encode_response(incoming.id, Ok(Value::Null))
            }
            "host.ui.setWorkingVisible" => {
                let visible = incoming
                    .params
                    .get("visible")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let _ = state
                    .lock()
                    .ok()
                    .and_then(|s| s.ui_sink.clone())
                    .map(|sink| sink.send(UiFrame::SetWorkingVisible { visible }));
                encode_response(incoming.id, Ok(Value::Null))
            }
            "host.ui.setWorkingIndicator" => {
                let frames = incoming
                    .params
                    .get("frames")
                    .and_then(Value::as_array)
                    .map(|list| {
                        list.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect::<Vec<_>>()
                    });
                let interval_ms = incoming.params.get("intervalMs").and_then(Value::as_u64);
                let _ = state
                    .lock()
                    .ok()
                    .and_then(|s| s.ui_sink.clone())
                    .map(|sink| {
                        sink.send(UiFrame::SetWorkingIndicator {
                            frames,
                            interval_ms,
                        })
                    });
                encode_response(incoming.id, Ok(Value::Null))
            }
            "host.ui.setHiddenThinkingLabel" => {
                let label = incoming
                    .params
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let _ = state
                    .lock()
                    .ok()
                    .and_then(|s| s.ui_sink.clone())
                    .map(|sink| sink.send(UiFrame::SetHiddenThinkingLabel { label }));
                encode_response(incoming.id, Ok(Value::Null))
            }
            "host.ui.setTitle" => {
                let title = incoming
                    .params
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let _ = state
                    .lock()
                    .ok()
                    .and_then(|s| s.ui_sink.clone())
                    .map(|sink| sink.send(UiFrame::SetTitle { title }));
                encode_response(incoming.id, Ok(Value::Null))
            }
            "host.ui.setHeader" => {
                let lines = incoming
                    .params
                    .get("lines")
                    .and_then(Value::as_array)
                    .map(|list| {
                        list.iter()
                            .map(|line| line.as_str().unwrap_or_default().to_string())
                            .collect::<Vec<_>>()
                    });
                let _ = state
                    .lock()
                    .ok()
                    .and_then(|s| s.ui_sink.clone())
                    .as_ref()
                    .map(|sink| sink.send(UiFrame::SetHeader { lines }));
                encode_response(incoming.id, Ok(Value::Null))
            }
            "host.ui.setFooter" => {
                let lines = incoming
                    .params
                    .get("lines")
                    .and_then(Value::as_array)
                    .map(|list| {
                        list.iter()
                            .map(|line| line.as_str().unwrap_or_default().to_string())
                            .collect::<Vec<_>>()
                    });
                let _ = state
                    .lock()
                    .ok()
                    .and_then(|s| s.ui_sink.clone())
                    .as_ref()
                    .map(|sink| sink.send(UiFrame::SetFooter { lines }));
                encode_response(incoming.id, Ok(Value::Null))
            }
            // 扩展侧的 `signal` 中止：让前端关掉**已经打开**的对话框（回 null）。
            "host.ui.cancelAsk" => {
                let Some(ask_tx) = state.lock().ok().and_then(|s| s.ui_ask.clone()) else {
                    return Ok(());
                };
                let (tx, rx) = tokio::sync::oneshot::channel();
                let ask = UiAsk {
                    kind: "cancel".to_string(),
                    title: incoming
                        .params
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    options: Vec::new(),
                    placeholder: String::new(),
                    prefill: String::new(),
                    message: None,
                    reply: tx,
                };
                if ask_tx.send(ask).is_ok() {
                    let _ = tokio::time::timeout(UI_ASK_TIMEOUT, rx).await;
                }
                encode_response(incoming.id, Ok(Value::Null))
            }
            "host.ui.select" | "host.ui.input" | "host.ui.confirm" | "host.ui.editor" => {
                // 无 UI：ref 的 `noOpUIContext`（`runner.ts:320-325`）——
                // select/input → null，confirm → false。
                let cancel_value = if incoming.method == "host.ui.confirm" {
                    Value::Bool(false)
                } else {
                    Value::Null
                };
                let Some(ask_tx) = state.lock().ok().and_then(|s| s.ui_ask.clone()) else {
                    let response = encode_response(incoming.id, Ok(cancel_value));
                    wire.write_line(&response).await?;
                    return Ok(());
                };
                let options = incoming
                    .params
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|list| {
                        list.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let (tx, rx) = tokio::sync::oneshot::channel();
                let kind = incoming.method.trim_start_matches("host.ui.").to_string();
                let ask = UiAsk {
                    kind,
                    title: incoming
                        .params
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    options,
                    placeholder: incoming
                        .params
                        .get("placeholder")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    prefill: incoming
                        .params
                        .get("prefill")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    message: incoming
                        .params
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    reply: tx,
                };
                if ask_tx.send(ask).is_err() {
                    encode_response(incoming.id, Ok(cancel_value))
                } else {
                    // **异步等待应答**：对话框可能挂很久，不能堵住读循环——
                    // 否则 `host.ui.cancelAsk`（扩展侧 `signal` 中止）排在后面，
                    // 要等这个框超时才能处理（F309 实测 5s 才响应 abort）。
                    let wire = std::sync::Arc::clone(wire);
                    let id = incoming.id;
                    let cancel_value = cancel_value.clone();
                    tokio::spawn(async move {
                        let value = match tokio::time::timeout(UI_ASK_TIMEOUT, rx).await {
                            Ok(Ok(value)) => value,
                            // 前端没应答/超时：按"取消"处理，不挂住扩展。
                            _other => cancel_value,
                        };
                        let response = encode_response(id, Ok(value));
                        let _ = wire.write_line(&response).await;
                    });
                    return Ok(());
                }
            }
            _other => encode_response(
                incoming.id,
                Err(crate::protocol::RpcError {
                    code: -32601,
                    message: format!("method not implemented: {}", incoming.method),
                }),
            ),
        };
        wire.write_line(&response).await?;
        Ok(())
    }

    async fn write_line(&mut self, line: &str) -> Result<(), HostError> {
        let _ = &self.wire.in_flight;
        let mut guard = self.wire.writer.lock().await;
        guard
            .write_all(line.as_bytes())
            .await
            .map_err(|error| HostError::Io(error.to_string()))?;
        guard
            .flush()
            .await
            .map_err(|error| HostError::Io(error.to_string()))
    }

    /// 推进握手直到 `ext.ready`。
    async fn pump_until_ready(&mut self) -> Result<(), HostError> {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(30_000);
        loop {
            let frame = tokio::time::timeout_at(deadline, self.read_frame())
                .await
                .map_err(|_| HostError::Protocol("timeout waiting for ext.ready".to_string()))??;
            let Frame::Request(incoming) = frame else {
                // 握手期收到响应：协议错误。
                return Err(HostError::Protocol(
                    "unexpected response during handshake".to_string(),
                ));
            };
            match self
                .handshake
                .on_request(&incoming.method, &incoming.params)?
            {
                Step::ReplyHello { fields } => {
                    let response = encode_response(
                        incoming.id,
                        Ok(json!({
                            "protocolVersion": PROTOCOL_VERSION,
                            "fields": fields,
                            "limits": {"maxFrameBytes": crate::protocol::MAX_FRAME_BYTES,
                                       "handshakeTimeoutMs": crate::protocol::HANDSHAKE_TIMEOUT_MS}
                        })),
                    );
                    self.write_line(&response).await?;
                }
                Step::Ready {
                    tools,
                    commands,
                    events,
                    payload_none_events,
                    lazy_events,
                    flags,
                    load_errors,
                    markdown_transformer_count,
                } => {
                    self.tools = tools;
                    self.commands = commands;
                    self.events = events;
                    self.payload_none_events = payload_none_events;
                    self.lazy_events = lazy_events;
                    self.flags = flags;
                    self.load_errors = load_errors;
                    self.markdown_transformer_count = markdown_transformer_count;
                    let response = encode_response(incoming.id, Ok(json!({"ok": true})));
                    self.write_line(&response).await?;
                    return Ok(());
                }
                Step::None => {
                    let response = encode_response(incoming.id, Ok(Value::Null));
                    self.write_line(&response).await?;
                }
            }
        }
    }
}

impl Drop for ExtHost {
    fn drop(&mut self) {
        // 兜底：不 await（Drop 里不能异步），只发 kill 信号；正常路径走 `shutdown()`。
        let _ = self.child.start_kill();
    }
}

/// 从扩展目录里找出本批支持的入口（`.mjs` / `.js`）。
///
/// 从一个目录里发现扩展入口（ref `core/extensions/loader.ts:705-744` 的
/// `discoverExtensionsInDir`）：
/// 1. **直接文件**：`*.ts` / `*.js`（ref `:657-659` 的 `isExtensionFile`；我们还额外接受
///    `*.mjs`——`pi-rs` 自己的夹具用它，属于超集）；
/// 2. **子目录**：`index.ts` → `index.js` → `index.mjs`（ref `:689-695` 只认前两个，
///    `.mjs` 同样是超集）；
/// 3. 不递归（更深的包需要 `package.json` 清单，本批未实现，见 `LIMITATIONS.md`）。
///
/// 与 ref 的差异：ref 不排序（用 `readdirSync` 的顺序），这里按路径排序以保证确定性。
#[must_use]
pub fn discover_extensions(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let file_name = entry.file_name().to_string_lossy().to_string();
        if path.is_file() {
            if ["ts", "js", "mjs"]
                .iter()
                .any(|ext| file_name.ends_with(&format!(".{ext}")))
            {
                out.push(path);
            }
            continue;
        }
        if !path.is_dir() {
            continue;
        }
        // ref `loader.ts:667-698`：`package.json` 的 `pi.extensions` 清单优先
        // （`pi-manifest.ts:24-40` 只认 `pkg.pi.extensions` 里的字符串数组）。
        if let Some(entries) = manifest_entries(&path) {
            if !entries.is_empty() {
                out.extend(entries);
                continue;
            }
        }
        for candidate in ["index.ts", "index.js", "index.mjs"] {
            let entry_file = path.join(candidate);
            if entry_file.is_file() {
                out.push(entry_file);
                break;
            }
        }
    }
    out.sort();
    out
}

/// 读 `<dir>/package.json` 的 `pi.extensions`（相对目录解析，只保留存在的项）。
fn manifest_entries(dir: &Path) -> Option<Vec<PathBuf>> {
    let text = std::fs::read_to_string(dir.join("package.json")).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let list = value.get("pi")?.get("extensions")?.as_array()?;
    let mut out = Vec::new();
    for item in list {
        let rel = item.as_str()?;
        let resolved = dir.join(rel);
        if resolved.exists() {
            out.push(resolved);
        }
    }
    Some(out)
}

/// 把用户给的 `-e <path>` 展开成入口文件列表（ref `loader.ts:780-795`：
/// 目录 → 清单/`index.ts` → 再退化成"目录内发现"；文件 → 原样）。
#[must_use]
pub fn expand_extension_path(path: &Path) -> Vec<PathBuf> {
    if !path.is_dir() {
        return vec![path.to_path_buf()];
    }
    if let Some(entries) = manifest_entries(path) {
        if !entries.is_empty() {
            return entries;
        }
    }
    for candidate in ["index.ts", "index.js", "index.mjs"] {
        let entry = path.join(candidate);
        if entry.is_file() {
            return vec![entry];
        }
    }
    discover_extensions(path)
}

/// 按 ref 的顺序发现扩展：**项目级** `<cwd>/.pi/extensions` 在前，全局 `<agentDir>/extensions`
/// 在后，同一个解析后路径只保留第一次出现（ref `loader.ts:749-800` 的 `addPaths` + `seen`）。
#[must_use]
pub fn discover_extensions_in_order(cwd: &Path, agent_dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut seen: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for root in [cwd.join(".pi/extensions"), agent_dir.join("extensions")] {
        for path in discover_extensions(&root) {
            let key = path.canonicalize().unwrap_or_else(|_| path.clone());
            if seen.insert(key) {
                out.push(path);
            }
        }
    }
    out
}

#[cfg(test)]
mod bounded_frame_tests {
    use super::read_line_bounded;
    use tokio::io::{duplex, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn reads_a_normal_line_through_the_limit() {
        let (mut writer, reader) = duplex(64);
        tokio::spawn(async move {
            writer.write_all(b"hello\n").await.expect("write");
        });
        let mut reader = BufReader::new(reader);
        assert_eq!(
            read_line_bounded(&mut reader, 16).await.expect("read"),
            "hello\n"
        );
    }

    #[tokio::test]
    async fn stops_at_limit_plus_one_without_buffering_the_rest() {
        let (mut writer, reader) = duplex(64);
        tokio::spawn(async move {
            writer.write_all(b"123456789\n").await.expect("write");
        });
        let mut reader = BufReader::new(reader);
        assert_eq!(
            read_line_bounded(&mut reader, 5).await.expect("read"),
            "123456"
        );
        assert_eq!(
            read_line_bounded(&mut reader, 16).await.expect("read"),
            "789\n"
        );
    }

    #[tokio::test]
    async fn eof_returns_an_empty_line() {
        let (writer, reader) = duplex(8);
        drop(writer);
        let mut reader = BufReader::new(reader);
        assert!(read_line_bounded(&mut reader, 8)
            .await
            .expect("read")
            .is_empty());
    }
}

#[cfg(test)]
mod wire_error_tests {
    use super::{HostError, Wire};
    use serde_json::json;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::net::{TcpListener, TcpStream};

    #[tokio::test]
    #[expect(
        deprecated,
        reason = "测试需要 SO_LINGER=0 让对端立刻 RST，从而稳定触发写失败路径"
    )]
    async fn call_direct_removes_pending_entry_when_write_fails() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let stream = TcpStream::connect(address).await.expect("connect");
        let (peer, _) = listener.accept().await.expect("accept");
        peer.set_linger(Some(Duration::ZERO)).expect("linger");
        drop(peer);
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (_read, write) = stream.into_split();
        let wire = Wire {
            writer: Arc::new(tokio::sync::Mutex::new(write)),
            pending: Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new())),
            next_id: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            in_flight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };
        let result = wire
            .call_direct("ext.event", json!({}), Duration::from_millis(100))
            .await;
        assert!(matches!(result, Err(HostError::Io(_))), "{result:?}");
        assert_eq!(wire.pending_len().await, 0, "写失败必须清掉 pending 登记");
    }
}

#[cfg(test)]
mod windows_path_tests {
    //! F34/W2a：Windows 路径参数的单测（Linux 上即可跑，不需要真机）。
    //!
    //! 关注两件事：①`canonicalize` 在 Windows 会返回 `\\?\C:\...` 前缀，传给 Node 的
    //! `import()` 会失败，必须先剥离；②Node 侧加载绝对路径必须转成 `file://` URL。

    use std::path::PathBuf;

    /// 剥掉 Windows 的 verbatim 前缀（`\\?\` / `\\?\UNC\`）。
    fn strip_verbatim(path: &str) -> String {
        if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{rest}");
        }
        if let Some(rest) = path.strip_prefix(r"\\?\") {
            return rest.to_string();
        }
        path.to_string()
    }

    #[test]
    fn verbatim_prefix_is_stripped() {
        assert_eq!(strip_verbatim(r"\\?\C:\work\proj"), r"C:\work\proj");
        assert_eq!(
            strip_verbatim(r"\\?\UNC\server\share\proj"),
            r"\\server\share\proj"
        );
        assert_eq!(strip_verbatim(r"C:\work\proj"), r"C:\work\proj");
    }

    /// 传给扩展宿主的路径参数不应对含空格/反斜杠/盘符的目录做破坏性改写。
    #[test]
    fn extension_paths_keep_native_form() {
        let paths = [
            PathBuf::from(r"C:\work\AppData\Local\proj"),
            PathBuf::from(r"C:\Program Files\proj ext"),
            PathBuf::from(r"\\server\share\proj"),
        ];
        let json = serde_json::to_string(
            &paths
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>(),
        )
        .expect("序列化");
        assert!(json.contains(r"C:\\work\\AppData\\Local\\proj"), "{json}");
        assert!(json.contains(r"C:\\Program Files\\proj ext"), "{json}");
        assert!(json.contains(r"\\\\server\\share\\proj"), "{json}");
    }
}
