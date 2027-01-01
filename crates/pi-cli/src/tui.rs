//! TUI 的终端 I/O 层（P7-3/W2）。
//!
//! 纯逻辑在 `pi_tui`（状态 + 事件 → 行文本）；本模块只做终端侧的事：
//! raw mode 的 RAII、按键读取、把 `pi_tui::render` 的行写到终端、以及**终端恢复**。
//!
//! 终端恢复覆盖四条路径（P7-3/W2 要求）：
//! 1. **正常退出**：`TerminalGuard::drop`；
//! 2. **panic**：`install_panic_hook()` 在 hook 里先恢复再交给原 hook；
//! 3. **SIGINT/SIGTERM**：`watch_signals()` 用 `tokio::signal::unix` 置位标志，主循环据此恢复并退出；
//! 4. 兜底：任何提前 return 都由 `TerminalGuard` 的 `Drop` 覆盖。
//!
//! 恢复动作（进/出成对，序列照 P7-3/W1 的实测：`\x1b[?2004h`/`\x1b[?25l` 进、`\x1b[?25h`/`\x1b[?2004l` 出）：
//! - 进入：`enable_raw_mode()`、隐藏光标、开启 bracketed paste；
//! - 退出：关闭 bracketed paste、显示光标、`disable_raw_mode()`。

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{self};
use crossterm::{cursor, execute, terminal};
use pi_tui::TranscriptItem;
use pi_tui::{apply, IndicatorKind, TuiAction, TuiEvent, TuiState};

/// raw mode 的 RAII 守卫：`new()` 进入、`Drop` 恢复（幂等）。
pub struct TerminalGuard {
    restored: bool,
    /// 仅用于启动期确认框：不发送终端查询/kitty 协商，恢复时也只显示光标。
    startup_prompt: bool,
}

/// kitty 键盘协议是否被激活过（`\x1b[?<flags>u` 应答为正）。
///
/// 只有 kitty 协议才会给**抬起**事件（`\x1b[100;5:3u`）；退出时若它在飞，落地时进程已死，
/// 就会被 shell 读走并回显成 `0;5:3u`（F3 复现：抬起事件晚 ≥60 ms 时必现）。
static KITTY_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 是否开过 modifyOtherKeys（`\x1b[>4;2m`）。
///
/// F36/H1：此前退出恒写 `r3_exit_bytes(true, false)` ⇒ **开了不关**。终端在退出后仍把
/// 修饰键转成 `CSI > 4 ; m` 形态，方向键会变成 `^[[A` 之类回显（真机反馈）。
static MODIFY_OTHER_KEYS_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn modify_other_keys_was_active() -> bool {
    MODIFY_OTHER_KEYS_ACTIVE.load(std::sync::atomic::Ordering::SeqCst)
}

fn kitty_was_active() -> bool {
    KITTY_ACTIVE.load(std::sync::atomic::Ordering::SeqCst)
}

/// 退出前把输入读空并丢弃（ref `terminal.ts:384-421` `drainInput(maxMs, idleMs)`）。
///
/// 仅在 kitty 协议激活过时调用：非 kitty 终端没有抬起事件，不会出现"退出后残留"，
/// 不必为此多等一个 idle 窗口。
fn drain_pending_input(max_ms: u64, idle_ms: u64) {
    use crossterm::event;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(max_ms);
    while std::time::Instant::now() < deadline {
        if !event::poll(std::time::Duration::from_millis(idle_ms)).unwrap_or(false) {
            break;
        }
        let _ = event::read();
    }
}

impl TerminalGuard {
    /// 进入 raw mode（含隐藏光标与 bracketed paste）。
    ///
    /// P7-6n：`r3` 走**主屏**（不进入备用屏幕，`tui-main-screen.ts` 的主屏模型），
    /// 因此按渲染器区分启动序列；R1/R2 的行为与之前逐字节一致。
    pub fn new() -> std::io::Result<Self> {
        // 经典 conhost（`cmd.exe` 窗口）默认**不开** VT 输出处理，而 crossterm 的
        // `enable_raw_mode()` 只改输入句柄（crossterm-0.28.1/src/terminal/sys/windows.rs:31-41）。
        // 真机实测（2026-10-29，`CreateProcess(CREATE_NEW_CONSOLE)` + pywinpty 对照）：
        // `GetConsoleMode(CONOUT$)=0x3` ⇒ 屏幕上是字面量 `[38;2;…m`，TUI 完全不可读。
        // `supports_ansi()` 会顺带给输出句柄置 `ENABLE_VIRTUAL_TERMINAL_PROCESSING`
        // （失败忽略：Windows Terminal / ConPTY 不需要，也不应因失败而不启动）。
        #[cfg(windows)]
        {
            let _ = crossterm::ansi_support::supports_ansi();
        }
        terminal::enable_raw_mode()?;
        let mut out = std::io::stdout();
        let _ = out.write_all(startup_bytes());
        let _ = out.flush();
        Ok(Self {
            restored: false,
            startup_prompt: false,
        })
    }

    /// 启动期 Continue/Cancel 确认框使用的轻量守卫：只进 raw mode + 隐藏光标。
    ///
    /// 不发送 `startup_bytes` 里的 kitty/DA1/OSC11 查询，避免这些查询的终端应答
    /// 在确认框阶段被当成按键；恢复仍统一由 `restore()`/`Drop` 完成。
    pub(crate) fn new_startup_prompt() -> std::io::Result<Self> {
        #[cfg(windows)]
        {
            let _ = crossterm::ansi_support::supports_ansi();
        }
        terminal::enable_raw_mode()?;
        let mut out = std::io::stdout();
        let _ = out.write_all(b"\x1b[?25l");
        let _ = out.flush();
        Ok(Self {
            restored: false,
            startup_prompt: true,
        })
    }

    /// 恢复终端（正常退出、panic hook、信号处理都走它）。
    pub fn restore(&mut self) {
        // 幂等闸门（P7-6n/W2）：正常退出 / Ctrl+C / 信号 / panic hook 共用，重复调用只写一次。
        if !take_exit_once(&mut self.restored) {
            return;
        }
        let mut out = std::io::stdout();
        // 顺序：先关 bracketed paste、再显示光标、最后离开备用屏幕并关 raw mode。
        // `r3` 没进过备用屏幕 ⇒ 不写 `LeaveAlternateScreen`（否则会把主屏内容清掉/切屏）。
        // r3 走 ref 的 stop 顺序（含 kitty pop）；R1/R2 保持原字节不变。
        let bytes = if self.startup_prompt {
            "\x1b[?25h".to_string()
        } else {
            r3_exit_bytes(true, modify_other_keys_was_active())
        };
        let _ = out.write_all(bytes.as_bytes());
        let _ = out.flush();
        // 退出前给输入线程一个**短宽限期**（30 ms），让它把终端对我们查询的应答
        // （kitty `\x1b[?...u`、DA1 `\x1b[...c`）读走。否则这些字节留在 tty 输入队列里，
        // 退出后会被 shell 读走 ⇒ 真机上出现 `bash: 1:3ua7: 未找到命令` 这类报错。
        //
        // F2 复核：无条件 drain 因**当时无法复现**而撤销（`notes/decisions.md`「F2/S3」）。
        // F3 复现后改为**按需 drain**：仅 kitty 协议激活过时排空（抬起事件只在 kitty 下存在）。
        // 复现：按下 `\x1b[100;5u` 后把抬起 `\x1b[100;5:3u` 推迟 ≥60 ms ⇒ 退出后 shell 必回显
        // `0;5;3u`；用户现场的 `0;5:3u` 即此。
        //
        // 兜底（F4 定案）：不再靠窗口"赌延迟"——方案 B 已从源头去掉抬起事件
        // （`startup_bytes` 里 push flags=5，位2 关闭），这里保留 F3 的 drain 作为**兜底**：
        // 若终端仍上报事件（非合规终端，或不理 flags 的终端），150 ms 后仍会照原路径退出。
        // 取舍与偏离登记见 `notes/decisions.md`「F4/S4 改：选方案 B」。
        // F39/M2：idle 窗口此前是 **150 ms**（F3 当时的"兜底"取值），比 ref 的 50 ms 宽 3 倍 ⇒
        // 进程从"最后一次写 tty"到真正返回要 160 ms（TS 40 ms，实测时间线）。
        // 这段时间里 tty 仍是 raw：用户退出后立刻按下的键会**排队等待**，返回后才被 shell 读走。
        // 按 ref `terminal.ts:384` 的 `drainInput(maxMs = 1000, idleMs = 50)` 改回 50 ms。
        if !self.startup_prompt {
            if kitty_was_active() {
                drain_pending_input(1000, 50);
            } else {
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
        }
        let _ = terminal::disable_raw_mode();
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

/// 把一条崩溃现场追加到 `path`（供 panic hook 调用；**不做任何可能再次 panic 的事**）。
///
/// 单独抽出来是为了能单测：`p78a_crash_log_tests` 断言文件被追加、历史内容不丢。
fn append_crash_entry(path: &std::path::Path, location: &str, message: &str) {
    let entry = format!("[panic] {location} :: {message}\n");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use std::io::Write as _;
        let _ = file.write_all(entry.as_bytes());
    }
}

/// 助手消息尾部的状态提示（照 ref `assistant-message.ts:182-199`）：
/// `error` → `Error: <errorMessage>`；`length` → 截断提示；`aborted` → 中止文案。
///
/// 实时渲染（`MessageEnd`）与 `-c`/`/resume` 重放共用同一份口径。
/// 失败回合的**纯文案**（不带 `Error: ` 前缀、不带前导换行）：
/// ref `interactive-mode.ts:3898-3908` 把它直接塞进待定工具的结果正文。
fn assistant_failure_text(
    stop_reason: &pi_ai::StopReason,
    error_message: Option<&str>,
) -> Option<String> {
    match stop_reason {
        pi_ai::StopReason::Error => Some(error_message.unwrap_or("Unknown error").to_string()),
        pi_ai::StopReason::Aborted => Some(
            error_message
                .filter(|message| *message != "Request was aborted")
                .unwrap_or("Operation aborted")
                .to_string(),
        ),
        other => {
            let _ = other;
            None
        }
    }
}

fn assistant_notice(
    stop_reason: &pi_ai::StopReason,
    error_message: Option<&str>,
) -> Option<String> {
    match stop_reason {
        pi_ai::StopReason::Error => Some(format!(
            "\nError: {}",
            error_message.unwrap_or("Unknown error")
        )),
        pi_ai::StopReason::Aborted => Some(format!(
            "\n{}",
            error_message
                .filter(|message| *message != "Request was aborted")
                .unwrap_or("Operation aborted")
        )),
        pi_ai::StopReason::Length => {
            Some("\nResponse was truncated before completion.".to_string())
        }
        other => {
            let _ = other;
            None
        }
    }
}

/// 按 ref `assistant-message.ts:118-150` 把连续 thinking 块合成 run，再让扩展给折叠标签。
///
/// 回放路径（本文件 `render_initial_messages`）已经这么做；流式路径过去只在
/// `ThinkingDelta` 里建 `label: None`，所以扩展装好了也一直显示 `Thinking...`。
fn thinking_labels_for_message(
    content: &[pi_ai::types::Content],
) -> Vec<(Option<String>, Option<bool>)> {
    let mut groups: Vec<serde_json::Value> = Vec::new();
    let mut current: Vec<serde_json::Value> = Vec::new();
    for block in content {
        if matches!(block, pi_ai::types::Content::Thinking { .. }) {
            if let Ok(value) = serde_json::to_value(block) {
                current.push(value);
            }
        } else if !current.is_empty() {
            if current.iter().any(|block| {
                block
                    .get("thinking")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|text| !text.trim().is_empty())
            }) {
                groups.push(serde_json::Value::Array(std::mem::take(&mut current)));
            } else {
                current.clear();
            }
        }
    }
    if !current.is_empty()
        && current.iter().any(|block| {
            block
                .get("thinking")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|text| !text.trim().is_empty())
        })
    {
        groups.push(serde_json::Value::Array(current));
    }
    // **固定传 `false`**：让扩展像 ref 一样从"组件当前未折叠"出发做它的默认折叠决策
    // （`pi-ai-summary` 只在 `row.hideThinkingBlock === false` 时才 adopt）。
    // 返回的 `hidden` 与这里不同即视为覆盖；全局设置由渲染层兜底。
    crate::ext_tools::thinking_labels(&groups, false)
}

/// 本轮**新产出**的尾部：`produced` 是整段上下文，前 `history_size` 条是传进去的历史。
///
/// 只有尾部可以并回历史/写盘；把整段并回去会让历史每轮翻倍（真机现象：
/// "越往后轮次 Working 等得越久"，离线实测请求体 5.8k → 33MB、第 20 轮 21 秒）。
/// 用户消息正文（ref `contentText(message.content, "")`）：裸字符串或文本块数组取文本。
fn user_content_text(content: &pi_ai::UserContent) -> String {
    match content {
        pi_ai::UserContent::Text(text) => text.clone(),
        pi_ai::UserContent::Blocks(blocks) => text_of(blocks),
    }
}

/// `custom_message` 的正文（JSON：字符串或 `[{"type":"text","text":…}]`）。
fn json_content_text(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|item| item.get("text").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _other => String::new(),
    }
}

fn produced_tail(
    history_size: usize,
    produced: &[pi_ai::message::Message],
) -> &[pi_ai::message::Message] {
    produced
        .get(history_size.min(produced.len())..)
        .unwrap_or(&[])
}

/// 排队消息自动提交前暂存的编辑器草稿（提交后原样放回，不覆盖用户正在写的内容）。
struct EditorDraftRestore {
    input: String,
    cursor: usize,
    pastes: std::collections::BTreeMap<u32, String>,
    paste_counter: u32,
    pending_images: Vec<(String, String)>,
}

/// 手动压缩的产物（后台线程 → 事件队列）。
pub struct ManualCompaction {
    /// 摘要正文。
    pub summary: String,
    /// 压缩前的 token 数。
    pub tokens_before: u64,
    /// 压缩后的上下文消息（调用方用它替换进程内历史）。
    pub messages: Vec<pi_ai::message::Message>,
    /// 重建好的会话区（`buildContextEntries` 的渲染结果；**不含**压缩块本身）。
    pub transcript: Vec<pi_tui::TranscriptItem>,
}

/// 执行一次手动压缩（ref `agent-session.ts:2406-2550`）。
///
/// 纯编排，**不做 I/O 之外的判断**：能不能压由 `prepare_compaction` 决定（"Already
/// compacted" / "Nothing to compact (session too small)" 两条错误文案也在那里），
/// 摘要与写条目由 `perform_auto_compaction` 完成（自动压缩共用同一条路径，
/// 区别只有 `reason: "manual"` 与自定义指令）。
///
/// 返回 `Ok(None)` = 不需要压缩（会话太小）；`Err` = 真的失败（调用方转成 `Error:` 状态行）。
pub fn run_manual_compaction(
    parts: &AgentParts,
    custom_instructions: Option<&str>,
    thinking_level: &str,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<Option<ManualCompaction>, String> {
    let Some(writer_slot) = parts.writer.as_ref() else {
        return Err("no session file".to_string());
    };
    // 压缩期间**独占**会话写器：ref 的 `compact()` 先 `await this.abort()` 再压，
    // 因此不会有并发的回合写入。持有同一把锁表达同一语义。
    let mut guard = writer_slot
        .lock()
        .map_err(|_| "session writer lock is poisoned".to_string())?;
    let path = guard.path().to_path_buf();
    // 会话文件**可能还不存在**（懒创建：`--no-session` 之外的新会话在首条消息落盘前
    // 没有文件）。ref 的 `getBranch()` 读的是内存里的条目，空会话就是空数组 ⇒
    // `prepareCompaction` 返回 null ⇒ `Nothing to compact (session too small)`。
    // 这里同样按"空条目"处理，而不是报 `Failed to read session`（真机上那是句
    // 让人摸不着头脑的错误）。
    let entries = if path.is_file() {
        pi_core::session_io::SessionFile::read(&path)
            .map_err(|error| format!("Failed to read session: {error}"))?
            .entries
    } else {
        Vec::new()
    };
    let mut config = auto_compaction_config(parts);
    config.thinking_level = Some(thinking_level.to_string());
    let (provider, runtime) = (
        std::sync::Arc::clone(&parts.provider),
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| format!("runtime: {error}"))?,
    );
    // `perform_auto_compaction` 负责：`prepare_compaction` 的判定（"Already compacted" /
    // "Nothing to compact (session too small)" 两条错误文案都在那里）→ 摘要请求 →
    // 写 `compaction` 条目 → 用投影重建上下文。
    // ref `agent-session.ts:2412` 的 `_compactionAbortController`：摘要请求可被 esc 中止
    // （`interactive-mode.ts:3562-3566` 把 `onEscape` 换成 `abortCompaction()`）。
    // 取消后**不写 compaction 条目**（`perform_auto_compaction` 在写之前就返回错误）。
    let outcome = runtime
        .block_on(crate::auto_compaction::perform_auto_compaction_cancellable(
            &entries,
            &config,
            custom_instructions,
            Some("manual"),
            // 手动 `/compact` 不重跑回合（ref 的手动路径同样写死 false）。
            false,
            None,
            provider.as_ref(),
            &mut guard,
            cancel,
        ))
        .map_err(|error| {
            if cancel.is_cancelled() {
                "Compaction cancelled".to_string()
            } else {
                error
            }
        })?;
    drop(guard);
    if cancel.is_cancelled() {
        // 中止语义（ref `:2537-2549`）：`aborted: true`、`errorMessage: undefined`
        // ⇒ 屏幕上是 `Compaction cancelled`（`:3600-3603` 的 `showError`）。
        return Err("Compaction cancelled".to_string());
    }
    let Some(run) = outcome else {
        return Ok(None);
    };
    // ref `:3577-3592`：`buildContextEntries()` 的第一个条目必须是刚写的 compaction；
    // 屏幕上的会话区 = `entries.slice(1)`（保留的旧条目 + 压缩之后的条目），
    // 压缩块由调用方追加在末尾。
    let rebuilt = pi_core::session_io::SessionFile::read(&path)
        .map_err(|error| format!("Failed to read session: {error}"))?;
    let messages = rebuilt.context_messages();
    let retained: Vec<pi_ai::message::Message> = messages
        .iter()
        .filter(|message| !matches!(message, pi_ai::message::Message::CompactionSummary { .. }))
        .cloned()
        .collect();
    let summary = run
        .result_event
        .get("summary")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    let tokens_before = run
        .result_event
        .get("tokensBefore")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    Ok(Some(ManualCompaction {
        summary,
        tokens_before,
        messages,
        transcript: transcript_from_messages_compact(&retained),
    }))
}

/// 分叉会话切到新文件后的统一收尾：在旧会话上下文派发 `session_shutdown`，再登记新会话
/// 并派发 `session_start{reason:"fork", previousSessionFile}`（ref `teardownCurrent` +
/// `createRuntime`）。
fn finish_fork_lifecycle(
    previous_path: Option<&std::path::Path>,
    previous_leaf: Option<String>,
    path: &std::path::Path,
) {
    let new_leaf = pi_core::session_io::SessionFile::read(path)
        .ok()
        .and_then(|file| {
            file.entries
                .iter()
                .rev()
                .find_map(|entry| entry.id().map(str::to_string))
        });
    if let Some(previous) = previous_path {
        crate::ext_tools::set_session_file(previous);
    }
    crate::ext_tools::set_ctx_leaf_id(previous_leaf.as_deref());
    crate::ext_tools::emit_session_shutdown("fork", Some(path));
    crate::ext_tools::set_session_file(path);
    crate::ext_tools::set_ctx_leaf_id(new_leaf.as_deref());
    crate::ext_tools::emit_event(
        "session_start",
        crate::ext_tools::session_start_payload("fork", previous_path),
    );
}

/// 新建会话（ref `/new` → `handleClearCommand` `:6657-6670` → `runtimeHost.newSession()`
/// `agent-session-runtime.ts:226-252`）：
/// ① `session_before_switch{reason:"new"}`（扩展可取消）
/// ② 建新会话（新文件）
/// ③ teardown 旧会话 → `session_shutdown{reason:"new"}` + `session_start{reason:"new"}`
/// ④ 清屏重绘 + `✓ New session started`
///
/// 与扩展的 `ctx.newSession()` **共用**（ref 里两者都走 `handleClearCommand`）。
pub fn run_new_session(state: &mut pi_tui::TuiState, parts: Option<&std::sync::Arc<AgentParts>>) {
    let Some(parts) = parts else {
        let _ = pi_tui::apply(
            state,
            pi_tui::TuiEvent::Status("Failed to create session".to_string()),
        );
        return;
    };
    let previous = parts
        .writer
        .as_ref()
        .and_then(|writer| writer.lock().ok().map(|guard| guard.path().to_path_buf()));
    if crate::ext_tools::emit_session_before_switch("new", None) {
        let _ = pi_tui::apply(
            state,
            pi_tui::TuiEvent::Status("Session switch cancelled".to_string()),
        );
        return;
    }
    let thinking = state.thinking_level.clone();
    // provider/model 取**当前生效**的那份（`/model` 可能已切换）。
    let (provider_name, model_id) = parts
        .model_state
        .lock()
        .map(|guard| (guard.provider_name.clone(), guard.model_id.clone()))
        .unwrap_or_else(|_| ("openai-completions".to_string(), "unknown".to_string()));
    let created = crate::session_writer::SessionWriter::create(
        &parts.session_dir,
        std::path::Path::new(&parts.cwd),
        &provider_name,
        &model_id,
        &thinking,
    );
    match created {
        Ok(mut writer) => {
            let path = writer.path().to_path_buf();
            // ref `teardownCurrent(reason, targetSessionFile)`：旧会话收尾时派发
            // `session_shutdown{reason:"new", targetSessionFile}`。
            crate::ext_tools::emit_session_shutdown("new", Some(&path));
            // 新会话的叶子从新 writer 的最后一条（thinking_level_change）开始，不能沿用
            // 旧会话共享叶子；否则扩展 appendEntry 与首条消息会挂到旧会话条目上。
            crate::ext_tools::set_ctx_leaf_id(writer.last_entry_id());
            writer.set_chain(crate::ext_tools::session_chain());
            writer.sync_ctx_identity();
            crate::ext_tools::set_session_id(writer.session_id());
            if let Some(slot) = parts.writer.as_ref() {
                if let Ok(mut guard) = slot.lock() {
                    *guard = writer;
                }
            }
            crate::ext_tools::emit_event(
                "session_start",
                crate::ext_tools::session_start_payload("new", previous.as_deref()),
            );
            // 清屏：把转录区、工具块、用量与状态都清掉（ref 的 `chatContainer.clear()`）。
            state.transcript.clear();
            state.extension_status.clear();
            state.extension_widgets.clear();
            state.custom_lines = None;
            let _ = pi_tui::apply(
                state,
                pi_tui::TuiEvent::Status("✓ New session started".to_string()),
            );
        }
        Err(_error) => {
            let _ = pi_tui::apply(
                state,
                pi_tui::TuiEvent::Status("Failed to create session".to_string()),
            );
        }
    }
}

/// 切到另一个已有会话文件（ref `/resume` 选中会话 / `ctx.switchSession`
/// → `agent-session-runtime.ts:200-224` 的 `switchSession`）。
///
/// 重放按**投影**（与树导航同一条路径），切写器、派发
/// `session_shutdown{reason:"resume"}` 与 `session_start{reason:"resume"}`，
/// 刷 footer 用量，最后一行 `Resumed session`。返回是否成功。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchSessionOutcome {
    Switched,
    Cancelled,
    Failed,
}

/// 同 [`switch_to_session`]，但区分扩展取消与读取/切换失败。
pub fn switch_to_session_outcome(
    state: &mut pi_tui::TuiState,
    parts: Option<&std::sync::Arc<AgentParts>>,
    path: &std::path::Path,
) -> SwitchSessionOutcome {
    switch_to_session_outcome_with_hook(state, parts, path, true)
}

/// `dispatch_hook=false` 用于**扩展自己发起的 `ctx.switchSession`**：同步 host RPC
/// 嵌套派发 `session_before_switch` 会自锁（同 `ctx.fork` 的已知限制）。
fn switch_to_session_outcome_with_hook(
    state: &mut pi_tui::TuiState,
    parts: Option<&std::sync::Arc<AgentParts>>,
    path: &std::path::Path,
    dispatch_hook: bool,
) -> SwitchSessionOutcome {
    if dispatch_hook && crate::ext_tools::emit_session_before_switch("resume", Some(path)) {
        return SwitchSessionOutcome::Cancelled;
    }
    let Ok(file) = pi_core::session_io::SessionFile::read(path) else {
        return SwitchSessionOutcome::Failed;
    };
    let previous = parts.and_then(|parts| {
        parts
            .writer
            .as_ref()
            .and_then(|writer| writer.lock().ok().map(|guard| guard.path().to_path_buf()))
    });
    let projected = file.projected_messages();
    state.transcript = transcript_from_messages_compact(&projected);
    // ref 的 `renderInitialMessages()` 在**每次**会话载入（含 resume）时都会
    // `populateHistory: true`；不清空已有历史，按顺序继续追加（去连续重复）。
    seed_input_history(&mut state.history, &projected);
    if let Some(parts) = parts {
        if let Some(writer) = parts.writer.as_ref() {
            if let Ok(mut opened) = crate::session_writer::SessionWriter::open(path) {
                // ref `teardownCurrent("resume", target)`：切换前派发
                // `session_shutdown`（带 targetSessionFile）。
                crate::ext_tools::emit_session_shutdown("resume", Some(opened.path()));
                crate::ext_tools::set_ctx_leaf_id(opened.last_entry_id());
                opened.set_chain(crate::ext_tools::session_chain());
                opened.sync_ctx_identity();
                crate::ext_tools::set_session_id(opened.session_id());
                if let Ok(mut guard) = writer.lock() {
                    *guard = opened;
                }
            }
        }
        // 从被切换到的会话累加 usage（footer 的 `↑n ↓n $x` 按整个会话条目求和）。
        let window_tokens = context_window_of(parts);
        let totals = crate::session_writer::session_usage_totals(path);
        let _ = pi_tui::apply(
            state,
            pi_tui::TuiEvent::Usage {
                input: totals.input,
                output: totals.output,
                percent: Some(0.0),
                window: format!("{}k", window_tokens / 1000),
                auto: true,
                cost: (totals.cost != 0.0).then_some(totals.cost),
                cache_read: totals.cache_read,
                cache_write: totals.cache_write,
                cache_hit_rate: totals.cache_hit_rate,
            },
        );
    }
    // P9-1-E1b/S3：按 ref 的 reason 派发 `session_start{reason:"resume"}`
    // （`agent-session.ts:430` 的 `sessionStartEvent`）。
    crate::ext_tools::emit_event(
        "session_start",
        crate::ext_tools::session_start_payload("resume", previous.as_deref()),
    );
    let _ = pi_tui::apply(
        state,
        pi_tui::TuiEvent::Status("Resumed session".to_string()),
    );
    SwitchSessionOutcome::Switched
}

/// 切到另一个已有会话文件（兼容旧调用，返回是否成功）。
pub fn switch_to_session(
    state: &mut pi_tui::TuiState,
    parts: Option<&std::sync::Arc<AgentParts>>,
    path: &std::path::Path,
) -> bool {
    switch_to_session_outcome(state, parts, path) == SwitchSessionOutcome::Switched
}

/// `/reload` 与扩展 `ctx.reload()` 的共用实现（ref `handleReloadCommand` `:6170-6250`）。
///
/// 重载 keybindings / extensions / skills / prompts / themes / context files，
/// 然后给一行状态。流式回答中拒绝（`:6171-6178`），否则重载会与正在跑的回合抢扩展宿主。
pub fn run_reload(
    state: &mut pi_tui::TuiState,
    keymap: &std::sync::Mutex<pi_tui::keybindings::Keymap>,
) {
    if state.working {
        let _ = pi_tui::apply(
            state,
            pi_tui::TuiEvent::Status(
                "Wait for the current response to finish before reloading.".to_string(),
            ),
        );
        return;
    }
    let cwd = std::path::PathBuf::from(&state.cwd);
    let agent_dir = state.agent_dir.clone();
    // 换掉扩展宿主（ESM 模块缓存决定了只能换进程）。
    match crate::ext_tools::reload_host(&agent_dir, &cwd) {
        Ok(()) => {
            // 重新派发 `session_start`（与首次启动同一路径）。
            crate::ext_tools::dispatch_reload_startup();
            // `resources_discover`（reason="reload"）：扩展贡献的技能目录随重载生效
            // （ref `agent-session.ts:2940-2965`）。
            let discovered = crate::ext_tools::emit_resources_discover(&cwd, "reload");
            if !discovered.is_empty() {
                let result =
                    pi_core::skills::load_skills(&cwd, &agent_dir, &discovered.skill_paths);
                let mut names: Vec<String> = result
                    .skills
                    .iter()
                    .filter(|skill| !skill.disable_model_invocation)
                    .map(|skill| skill.name.clone())
                    .collect();
                names.sort();
                state.skill_labels = names;
            }
            // 重载主题/隐藏思考等运行期设置（ref `:6232` 的 `applyRuntimeSettings`）。
            state.hide_thinking_block = crate::settings::hide_thinking_block(&agent_dir);
            state.editor_padding_x = crate::settings::editor_padding_x(&agent_dir);
            if let Ok(settings) = std::fs::read_to_string(agent_dir.join("settings.json"))
                .ok()
                .and_then(|text| crate::settings::parse(&text).ok())
                .ok_or(())
            {
                state.fullscreen_exit_output =
                    settings.fullscreen_exit_output_setting().to_string();
                state.fullscreen_scrollbar = settings.fullscreen_scrollbar_setting().to_string();
                state.fullscreen_copy_on_select = settings.fullscreen_copy_on_select_setting();
            }
            // **重载键位**（ref `:6228` 的 `this.keybindings.reload()`）：读
            // `<agent_dir>/keybindings.json` 并替换输入线程用的表。少了这一步，
            // 状态行里那句 "Reloaded keybindings" 就是假的——用户改完
            // keybindings.json 后必须重启才生效。
            match pi_tui::keybindings::load(&agent_dir) {
                Ok(fresh) => {
                    state.keymap = fresh.clone();
                    if let Ok(mut guard) = keymap.lock() {
                        *guard = fresh;
                    }
                }
                Err(message) => {
                    let _ = pi_tui::apply(
                        state,
                        pi_tui::TuiEvent::Status(format!("Reload failed: {message}")),
                    );
                }
            }
            let _ = pi_tui::apply(
                state,
                pi_tui::TuiEvent::Status(
                    "Reloaded keybindings, extensions, skills, prompts, themes, and context files"
                        .to_string(),
                ),
            );
        }
        Err(error) => {
            let _ = pi_tui::apply(
                state,
                pi_tui::TuiEvent::Status(format!("Reload failed: {error}")),
            );
        }
    }
}

/// 自动压缩用的配置：**以当前生效模型为准**。
///
/// Ctrl+P / `/model` 切换后，窗口与 maxTokens 都要跟着换，否则判定用旧模型的口径
/// （ref 每轮都读 `this.model`）。
#[must_use]
pub fn auto_compaction_config(parts: &AgentParts) -> crate::auto_compaction::CompactionConfig {
    let mut config = parts.compaction.clone();
    if let Ok(state) = parts.model_state.lock() {
        if state.context_window > 0 {
            config.context_window = state.context_window;
        }
        config.model.clone_from(&state.model_id);
        config.model_provider.clone_from(&state.provider_name);
        // 按当前模型重算 `compaction.modelOverrides`（换模型后必须用新模型的覆盖）。
        if let Some(settings) = crate::settings::compaction_settings_for_agent_dir(
            &parts.agent_dir,
            &state.provider_name,
            &state.model_id,
        ) {
            config.settings = settings;
        }
    }
    config
}

/// 回合后自动压缩的判定（读会话文件 → `auto_compaction_plan`）。
///
/// 与执行分开，是因为状态行（`Auto-compacting...`）必须在摘要请求**之前**出现，
/// 而"要不要压"正是那个时刻已知的事实（ref `:2769` 早于 `:2828`）。
/// `skip_aborted_check`：回合后检查传 `true`（ref `_handlePostAgentRun` 的默认值）；
/// **提示词前**的检查传 `false`——被中止的回合走不到回合后的检查，只能在那里接住它
/// （ref `agent-session.ts:1693-1698`）。
#[must_use]
pub fn auto_compaction_plan_for(
    parts: &AgentParts,
    assistant: &pi_ai::AssistantMessage,
    skip_aborted_check: bool,
) -> Option<crate::auto_compaction::AutoCompactionPlan> {
    let path = parts
        .writer
        .as_ref()
        .and_then(|writer| writer.lock().ok().map(|guard| guard.path().to_path_buf()))?;
    if !path.is_file() {
        return None;
    }
    let entries = pi_core::session_io::SessionFile::read(&path)
        .map(|file| file.entries)
        .unwrap_or_default();
    crate::auto_compaction::auto_compaction_plan(
        &entries,
        &auto_compaction_config(parts),
        assistant,
        skip_aborted_check,
    )
}

/// 溢出恢复已经试过一次时的失败文案（ref `agent-session.ts:2671-2690` 逐字）。
pub const OVERFLOW_RECOVERY_EXHAUSTED: &str = "Error: Context overflow recovery failed after one \
     compact-and-retry attempt. Try reducing context or switching to a larger-context model.";

/// 一次 TUI 自动压缩的结果（工作线程用它决定"是否重跑本回合"）。
pub struct AutoCompactionOutcome {
    /// 压缩后的上下文（调用方用它替换进程内历史）。
    pub messages: Vec<pi_ai::message::Message>,
    /// 重建好的会话区（**不含**压缩块本身）。
    pub transcript: Vec<pi_tui::TranscriptItem>,
    /// 摘要正文与压缩前 token 数（压缩块用）。
    pub summary: String,
    pub tokens_before: u64,
    /// 是否要**重跑**本回合（ref `_checkCompaction` 的 `willRetry`）。
    pub will_retry: bool,
}

/// 回合结束后的自动压缩（ref `agent-session.ts:2579-2598` 的 `_checkCompaction`）。
///
/// 这是 TUI 路径此前**完全缺失**的一环：print/rpc 都有（`print_mode.rs` 的同名逻辑），
/// 只有 TUI 回合结束后直接 `emit_settled()` ⇒ 上下文一旦越过窗口就只能反复 400，
/// 且每次重试还在往上加 token（真机现象）。
///
/// 三种情形（ref 同名注释）：
/// 1. 溢出且要重试：省略失败的 assistant（写 `context_edit(replacement:null)`）→ 压缩 →
///    调用方重跑该回合一次；
/// 2. 溢出但已成功收尾：压缩、不重跑；
/// 3. 越过阈值：压缩、不重跑。
///
/// 返回 `None` = 不需要压缩（ref 此时**一个事件都不发**）。
pub fn run_auto_compaction(
    parts: &AgentParts,
    plan: &crate::auto_compaction::AutoCompactionPlan,
    sink: &dyn pi_core::agent::EventSink,
) -> Option<AutoCompactionOutcome> {
    let writer_slot = parts.writer.as_ref()?;
    // 新会话在首条消息落盘前没有文件：此时不可能有可压内容（ref 同理）。
    let mut guard = writer_slot.lock().ok()?;
    let path = guard.path().to_path_buf();
    if !path.is_file() {
        return None;
    }
    let config = auto_compaction_config(parts);
    let entries = match pi_core::session_io::SessionFile::read(&path) {
        Ok(file) => file.entries,
        Err(error) => {
            crate::tui_notices::warn(format!("pi-rs: 读会话失败：{error}"));
            return None;
        }
    };
    let mut entries = entries;
    // 只发失败事件、不压缩（ref `agent-session.ts:2671-2690`：溢出恢复已经试过一次）。
    if let Some(message) = plan.failure {
        emit_compaction_end(sink, plan.reason, None, false, message);
        return None;
    }
    // `_omitRecoveryAttempt`（ref `agent-session.ts:1015-1031`，调用点 `:2695`）：
    // 先对失败/截断的 assistant 写一条 `context_edit(targetId, null)`，投影因此省略它，
    // 压缩才有切点。这一步与 `will_retry` 无关（ref `:2655-2700` 的注释也这么说）：
    // Case 2 同样要先省略那条"已成功但超窗"的响应才有切点。
    let target = entries.iter().rev().find_map(|entry| {
        if let pi_core::session::SessionEntry::Message {
            id,
            message: pi_ai::message::Message::Assistant(assistant),
            ..
        } = entry
        {
            matches!(
                assistant.stop_reason,
                pi_ai::StopReason::Error | pi_ai::StopReason::Length
            )
            .then(|| id.clone())
        } else {
            None
        }
    });
    if let Some(target) = target {
        match guard.append_context_edit(&target) {
            Ok(entry) => {
                if let Ok(parsed) =
                    serde_json::from_value::<pi_core::session::SessionEntry>(entry.clone())
                {
                    entries.push(parsed);
                }
                crate::ext_tools::emit_event(
                    "entry_appended",
                    serde_json::json!({"type": "entry_appended", "entry": entry}),
                );
            }
            Err(error) => crate::tui_notices::warn(format!("pi-rs: 写 context_edit 失败：{error}")),
        }
    }
    // ref `:2761-2769`：**先** `prepareCompaction`，拿到方案才发 `compaction_start`；
    // 给不出方案时一个事件都不发。省略失败助手（上面那条 `context_edit`）之后才有切点，
    // 所以这一步必须放在它后面。此前无条件先发 start ⇒ 无切点时留下"只有 start 没有 end"。
    let has_cut_point = pi_core::agent::compaction::prepare_compaction(&entries, &config.settings)
        .ok()
        .flatten()
        .is_some();
    if !has_cut_point {
        return None;
    }
    // `compaction_start` 在摘要请求**之前**（ref `:2769` 早于 `:2828` 的 `compact()`）。
    // 状态行文案照 `status-indicator.ts:85-99`：溢出路径多一段前缀。
    emit_compaction_start(sink, plan.reason);
    let (provider, runtime) = (
        parts.model_state.lock().map_or_else(
            |_| std::sync::Arc::clone(&parts.provider),
            |state| std::sync::Arc::clone(&state.provider),
        ),
        match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                emit_compaction_end(
                    sink,
                    plan.reason,
                    None,
                    false,
                    &format!("Auto-compaction failed: {error}"),
                );
                return None;
            }
        },
    );
    let outcome = runtime.block_on(crate::auto_compaction::perform_auto_compaction(
        &entries,
        &config,
        None,
        Some(plan.reason),
        plan.will_retry,
        Some(sink),
        provider.as_ref(),
        &mut guard,
    ));
    match outcome {
        Ok(Some(run)) => {
            let result = run.result_event.clone();
            let summary = result
                .get("summary")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            let tokens_before = result
                .get("tokensBefore")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            emit_compaction_end_value(sink, plan.reason, Some(result), false, plan.will_retry);
            let retained: Vec<pi_ai::message::Message> = run
                .messages
                .iter()
                .filter(|message| {
                    !matches!(message, pi_ai::message::Message::CompactionSummary { .. })
                })
                .cloned()
                .collect();
            Some(AutoCompactionOutcome {
                messages: run.messages,
                transcript: transcript_from_messages_compact(&retained),
                summary,
                tokens_before,
                will_retry: plan.will_retry,
            })
        }
        // 没有可压内容：ref 此时**不产生任何 compaction 事件**。start 只有在
        // `prepare_compaction` 成功后才发，所以这里静默返回（状态行由调用方按需清）。
        Ok(None) => None,
        Err(error) => {
            let message = if plan.reason == "overflow" {
                format!("Context overflow recovery failed: {error}")
            } else {
                format!("Auto-compaction failed: {error}")
            };
            emit_compaction_end(sink, plan.reason, None, false, &message);
            None
        }
    }
}

/// `compaction_start`（事件 + 状态行）。
fn emit_compaction_start(sink: &dyn pi_core::agent::EventSink, reason: &str) {
    sink.emit(pi_core::agent::AgentEvent::CompactionStart {
        reason: reason.to_string(),
    });
}

/// `compaction_end`（失败或中止）。
fn emit_compaction_end(
    sink: &dyn pi_core::agent::EventSink,
    reason: &str,
    result: Option<serde_json::Value>,
    aborted: bool,
    error_message: &str,
) {
    let error_message = (!error_message.is_empty()).then(|| error_message.to_string());
    sink.emit(pi_core::agent::AgentEvent::CompactionEnd {
        reason: reason.to_string(),
        result,
        aborted,
        will_retry: false,
        error_message,
    });
}

/// `compaction_end`（成功，带 `result`）。
fn emit_compaction_end_value(
    sink: &dyn pi_core::agent::EventSink,
    reason: &str,
    result: Option<serde_json::Value>,
    aborted: bool,
    will_retry: bool,
) {
    sink.emit(pi_core::agent::AgentEvent::CompactionEnd {
        reason: reason.to_string(),
        result,
        aborted,
        will_retry,
        error_message: None,
    });
}

/// 把会话里的历史消息转成 TUI transcript 项（`--continue` / `/resume` 重放用）。
///
/// ref 侧没有"只看裸字符串"的限制：`content` 既可能是字符串，也可能是块数组
/// （`[{"type":"text","text":"…"}]`），两种都要显示（`message.ts` 的 `UserMessage` 联合）。
/// 终端展示前的图片准备（ref `tool-execution.ts:215-241` + `:389-398`）：
/// **Kitty 只接受 PNG**，非 PNG 要先转成 PNG；转换失败的图片按 ref 的 `continue` 语义跳过。
/// 非 Kitty 协议原样返回（iTerm2 直接吃 jpeg/gif/webp）。
fn image_for_display(data: String, mime_type: String) -> Option<(String, String)> {
    if pi_tui::image::images_protocol() != Some(pi_tui::image::ImageProtocol::Kitty) {
        return Some((data, mime_type));
    }
    let converted = pi_core::image_process::convert_to_png_base64(&data, &mime_type)?;
    Some((converted, "image/png".to_string()))
}

/// 把历史里的**用户消息**灌进编辑器历史（ref `interactive-mode.ts:4060` 的
/// `renderInitialMessages()` → `renderSessionEntries(..., { populateHistory: true })`
/// → `editor.addToHistory(textContent)`，见 `:3818-3819`）。
///
/// 语义照抄 ref `editor.ts:425-434`：按**提交顺序**加入、跳过空白、
/// 跳过与上一条相同的（连续重复）、上限 100 条（超出丢最旧）。
/// 顺序与 `TuiState.history` 一致（最近的**在末尾**，↑ 从末尾往回走）。
fn seed_input_history(history: &mut Vec<String>, messages: &[pi_ai::message::Message]) {
    for message in messages {
        let pi_ai::message::Message::User { content, .. } = message else {
            continue;
        };
        let text = match content {
            pi_ai::UserContent::Text(text) => text.clone(),
            pi_ai::UserContent::Blocks(blocks) => blocks
                .iter()
                .filter_map(|block| match block {
                    pi_ai::types::Content::Text { text, .. } => Some(text.as_str()),
                    _other => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if history.last().is_some_and(|last| last == trimmed) {
            continue;
        }
        history.push(trimmed.to_string());
        if history.len() > 100 {
            history.remove(0);
        }
    }
}

fn transcript_from_messages(messages: &[pi_ai::message::Message]) -> Vec<pi_tui::TranscriptItem> {
    transcript_from_messages_with_payload(messages, true)
}

fn transcript_from_messages_compact(
    messages: &[pi_ai::message::Message],
) -> Vec<pi_tui::TranscriptItem> {
    transcript_from_messages_with_payload(messages, crate::ext_tools::host_available())
}

/// 按显式叶子投影会话消息（ref `buildSessionProjection(..., leafId)`）。
///
/// `/tree` 无摘要导航不会写新条目，文件最后一条仍是旧分支；不能再用
/// `SessionFile::projected_messages()` 的 Unspecified 回落，否则会读回旧分支。
fn projected_messages_for_leaf(
    path: &std::path::Path,
    leaf: Option<&str>,
) -> Vec<pi_ai::message::Message> {
    let Ok(file) = pi_core::session_io::SessionFile::read(path) else {
        return Vec::new();
    };
    let selector = match leaf {
        Some(id) => pi_core::agent::projection::LeafSelector::Id(id),
        None => pi_core::agent::projection::LeafSelector::Null,
    };
    pi_core::agent::projection::build_session_resume_snapshot(&file.entries, selector)
        .map(|snapshot| snapshot.messages)
        .unwrap_or_default()
}

fn transcript_from_messages_with_payload(
    messages: &[pi_ai::message::Message],
    include_payload: bool,
) -> Vec<pi_tui::TranscriptItem> {
    let profiling = crate::stages::enabled();
    let profile_start = std::time::Instant::now();
    let mut args_time = std::time::Duration::ZERO;
    let mut result_time = std::time::Duration::ZERO;
    let mut thinking_time = std::time::Duration::ZERO;
    let mut tool_calls = 0usize;
    let mut tool_results = 0usize;
    let mut thinking_blocks = 0usize;
    let mut args_bytes = 0usize;
    let mut out = Vec::new();
    // F49/Y2：`toolResult` 必须**按 `toolCallId` 配对**回填到对应的工具行。
    // ref `interactive-mode.ts:3982-4010`：`renderSessionItems` 建
    // `ToolExecutionComponent` 时把它放进 `renderedPendingTools`（键是 `content.id`），
    // 之后遇到 `message.role === "toolResult"` 就 `renderedPendingTools.get(message.toolCallId)`
    // 再 `updateResult(message)`。
    // 旧实现两条都缺：`ToolCall` 分支把 `output/is_error/result_payload` 全写死 `None`，
    // `ToolResult` 落到"忽略"分支 ⇒ 恢复后 edit 无 diff、bash 无输出、report_to_user 只有 `done`。
    // `toolCallId -> 该 id 待配对的下标队列`（先进先出：每个结果配**最早**那个未配对调用）。
    //
    // 同一个 id 可能在历史里出现多次（重试把同一次调用连同结果又写了一遍）。
    // 用「单个下标」时后一份会覆盖前一份 ⇒ 先出现的那一行永远拿不到结果
    // （`output` 为 `None`），渲染成"运行中"或直接展开；真机会话实测过 14 行。
    let mut pending: std::collections::BTreeMap<String, std::collections::VecDeque<usize>> =
        std::collections::BTreeMap::new();
    let mut thinking_groups: Vec<(usize, Vec<usize>, Vec<serde_json::Value>)> = Vec::new();
    for message in messages {
        match message {
            pi_ai::message::Message::User { content, .. } => {
                // `content` 两种形态都要重放：裸字符串（golden 的种子会话）与
                // **块数组**（真实会话文件里 user 消息一律是 `[{"type":"text",…}]`）。
                // 之前只处理裸字符串 ⇒ `-c` 续写只显示助手那一条（用户实测"`-c` 没啥用"）。
                let text = match content {
                    pi_ai::UserContent::Text(text) => text.clone(),
                    pi_ai::UserContent::Blocks(blocks) => text_of(blocks),
                };
                if !text.is_empty() {
                    out.push(pi_tui::TranscriptItem::User(text));
                }
            }
            pi_ai::message::Message::Assistant(assistant) => {
                // ref `interactive-mode.ts` 的 `renderInitialMessages` 复用同一个
                // `AssistantMessageComponent`：内容块**按顺序**渲染 —— thinking 块、工具调用行、
                // 文本块都要出现（真实会话里 assistant 常有 thinking + toolCall 而没有文本）；
                // 失败回合的 `content` 是空数组，只靠 `errorMessage` 表达，也要补一行 `Error: …`。
                let mut text = String::new();
                let mut out_items: Vec<pi_tui::TranscriptItem> = Vec::new();
                let mut thinking_slots: Vec<usize> = Vec::new();
                let mut thinking_content: Option<Vec<serde_json::Value>> = None;
                let push_text = |text: &mut String, items: &mut Vec<pi_tui::TranscriptItem>| {
                    if !text.is_empty() {
                        items.push(pi_tui::TranscriptItem::Assistant(std::mem::take(text)));
                    }
                };
                for block in &assistant.content {
                    match block {
                        pi_ai::types::Content::Text { text: chunk, .. } => text.push_str(chunk),
                        pi_ai::types::Content::Thinking { thinking, .. } => {
                            push_text(&mut text, &mut out_items);
                            // ref `assistant-message.ts:129-134`：思考块按 **trim 后是否为空** 过滤，
                            // 一整段全是空白时该 run 直接跳过、**不渲染任何行**（`:135-137`
                            // `if (thinkingBlocks.length === 0) continue;`）。
                            // 此前只判 `is_empty()`，纯空白（`" "`）会渲染出一行标签 ——
                            // 真机实测多出的 6 行 `Thinking...` 就是这类块。
                            if thinking.trim().is_empty() {
                                continue;
                            }
                            // F51/Z1：扩展若接管了思考折叠（ref 的
                            // `AssistantMessageComponent.updateContent` 原型补丁），
                            // 就只显示它给的**一行标签**（`+ Thought[: preview]`），
                            // 不再把整段思考铺进转录 —— 真机 95 MB 会话里这一项决定了
                            // 恢复时的行数与写出字节（TS 94 个标签 / pi-rs 2 个）。
                            // F52/B：**全文与标签都保留**。全文给"可见态"（ctrl+t 切回来后
                            // 必须有内容可渲染），标签给"隐藏态"。
                            let label = {
                                thinking_blocks += 1;
                                thinking_slots.push(out_items.len());
                                None
                            };
                            out_items.push(pi_tui::TranscriptItem::Thinking {
                                text: thinking.clone(),
                                label,
                                hidden: None,
                            });
                        }
                        pi_ai::types::Content::ToolCall {
                            id: call_id,
                            name,
                            arguments,
                            ..
                        } => {
                            push_text(&mut text, &mut out_items);
                            tool_calls += 1;
                            let args_started = profiling.then(std::time::Instant::now);
                            let args_json = serde_json::to_string(arguments).unwrap_or_default();
                            if let Some(started) = args_started {
                                args_time += started.elapsed();
                            }
                            args_bytes += args_json.len();
                            out_items.push(pi_tui::TranscriptItem::ToolCall {
                                // F51/Z1：**必须用会话里的真实 toolCallId**。此前用
                                // `format!("replay-{}", out_items.len())`，而 `out_items` 每条
                                // assistant 消息都会重置 ⇒ id 在整段转录里**重复**（每条消息都从
                                // `replay-0` 起）⇒ 工具行请求按 id 去重后只剩 3 个，
                                // 463 个工具行里 460 个永远拿不到折叠行（实测 `keys=0/3`）。
                                id: call_id.clone(),
                                output: None,
                                is_error: false,
                                started_at: None,
                                took: None,
                                // 历史工具行不在逐消息构建阶段同步请求扩展渲染；
                                // 宿主就绪后由 fill_extension_renderers 对非内置工具统一补发，
                                // 内置工具直接走原生渲染，避免每个历史工具两次无效 RPC。
                                render_lines: None,
                                result_render_lines: None,
                                result_payload: None,
                                // 恢复/重放的工具行同样要经折叠路径：上层在重放完成后
                                // 统一请求一次（见 `tool_row_request`）。
                                collapsed_row: None,
                                // 宿主侧是否有该工具的定义：稍后由
                                // `fill_extension_renderers` 查询并回填。
                                tool_known: None,
                                // 会话消息里带着工具调用的参数 ⇒ 折叠行能按工具取字段。
                                args_json: Some(args_json),
                                name: name.clone(),
                                // F59/E3b：**不克隆整个 arguments**（write/edit 的参数里带
                                // 整份文件内容，克隆一次就是几 MB）。`tool_summary_for` 只
                                // 按 key 取一个字符串字段，借用一个临时 Map 即可。
                                summary: tool_summary_from_args(name, arguments),
                            });
                            // 登记以便后续 `toolResult` 按 id 配对（ref 的
                            // `renderedPendingTools.set(content.id, component)`）。
                            pending
                                .entry(call_id.clone())
                                .or_default()
                                .push_back(out_items.len() - 1 + out.len());
                        }
                        pi_ai::types::Content::Image { .. } => {}
                    }
                }
                // ref `assistant-message.ts:182-199`：`Error: …` 只在**没有工具调用**时
                // 由助手组件渲染。带工具调用的失败回合改成把错误文案塞进**待定工具的
                // 结果**（`interactive-mode.ts:3898-3908` 的
                // `component.updateResult({content:[{type:"text",text:errorMessage}],isError:true})`）
                // —— 文案**不带** `Error: ` 前缀，位置在工具块内部（尾随空行之前）。
                // 此前两者都做：多出一条 `Error: …` 通知行，且工具块正文为空。
                let has_tool_calls = out_items
                    .iter()
                    .any(|item| matches!(item, pi_tui::TranscriptItem::ToolCall { .. }));
                // 回放路径的失败提示（无工具调用时用）：作为独立的 `Notice` 追加，
                // 与实时路径（`TuiEvent::AssistantNotice`）同口径。
                let mut pending_notice: Option<String> = None;
                let failure_text = assistant_failure_text(
                    &assistant.stop_reason,
                    assistant.error_message.as_deref(),
                );
                if let Some(failure) = failure_text.as_deref().filter(|_| has_tool_calls) {
                    for item in out_items.iter_mut() {
                        if let pi_tui::TranscriptItem::ToolCall {
                            output,
                            is_error: flag,
                            result_payload,
                            ..
                        } = item
                        {
                            *output = Some(failure.to_string());
                            *flag = true;
                            // 扩展的折叠行/结果渲染读的是 `result`（`isError` + 正文），
                            // 只填 `output/is_error` 会让它们仍显示成功标记
                            // （真实会话实测：TS `✗ write`，我们 `✓ write`）。
                            if result_payload.is_none() {
                                *result_payload = Some(
                                    serde_json::json!({
                                        "content": [{ "type": "text", "text": failure }],
                                        "isError": true,
                                        "details": serde_json::Value::Null,
                                    })
                                    .to_string(),
                                );
                            }
                        }
                    }
                } else {
                    pending_notice = assistant_notice(
                        &assistant.stop_reason,
                        assistant.error_message.as_deref(),
                    );
                }
                push_text(&mut text, &mut out_items);
                // 提示是**独立块**且用 `error` 色（ref `assistant-message.ts:182-199`：
                // `Spacer(1)` + `Text(theme.fg("error", …))`）。
                // 实时路径早已这样（`TuiEvent::AssistantNotice` → `TranscriptItem::Notice`），
                // 回放（`-c`/`/resume`/`/fork`）此前把它拼进助手正文 ⇒ 颜色是终端默认色
                // （实测 fg=None，与普通文字一样）。
                if let Some(notice) = pending_notice {
                    out_items.push(pi_tui::TranscriptItem::Notice(
                        notice.trim_start_matches('\n').to_string(),
                    ));
                }
                let base = out.len();
                if !thinking_slots.is_empty() {
                    let started = profiling.then(std::time::Instant::now);
                    thinking_content.get_or_insert_with(|| {
                        assistant
                            .content
                            .iter()
                            .filter(|block| matches!(block, pi_ai::types::Content::Thinking { .. }))
                            .filter_map(|block| serde_json::to_value(block).ok())
                            .collect()
                    });
                    if let Some(started) = started {
                        thinking_time += started.elapsed();
                    }
                    if let Some(content) = thinking_content.take() {
                        thinking_groups.push((base, thinking_slots, content));
                    }
                }
                out.extend(out_items);
            }
            // `bashExecution`（`!` 命令记录）：TUI 的 bash 渲染组件尚未实现（F9 批次），
            // `-c` 重放时暂不显示；会话读写与上下文投影已按 ref 处理。
            // F49/Y2：结果回填（ref `interactive-mode.ts:3995-4010`）。
            pi_ai::message::Message::ToolResult {
                tool_call_id,
                content,
                is_error,
                extra,
                ..
            } => {
                let Some(index) = pending
                    .get_mut(tool_call_id)
                    .and_then(std::collections::VecDeque::pop_front)
                else {
                    continue;
                };
                tool_results += 1;
                // 图片块：紧跟在工具块之后各插一条 `TranscriptItem::Image`
                // （ref `tool-execution.ts:384-405`：spacer + Image 组件按顺序追加）。
                let images: Vec<(String, String)> = content
                    .iter()
                    .filter_map(|block| {
                        if let pi_ai::message::ToolResultContent::Image {
                            data, mime_type, ..
                        } = block
                        {
                            Some((data.clone(), mime_type.clone()))
                        } else {
                            None
                        }
                    })
                    .collect();
                let result_started = profiling.then(std::time::Instant::now);
                // 正文：`content` 里的 text 块按换行拼接（ref `render-utils.ts` 的
                // `getTextOutput` 同口径）。直接构造最终 String，避免 Vec<String> 克隆。
                let mut output_text = String::new();
                let mut first_text = true;
                for block in content {
                    if let pi_ai::message::ToolResultContent::Text { text, .. } = block {
                        if !first_text {
                            output_text.push('\n');
                        }
                        output_text.push_str(text);
                        first_text = false;
                    }
                }
                // 同 id 的**每一行**都写入同一份结果（它们代表同一次调用）：
                // `output`/`is_error`/`result_payload` 三样都要一致，否则先出现的那一份
                // 在扩展眼里是"仍在运行"，折叠行会渲染成 `·`。
                //
                // 无扩展宿主时原生渲染只需要 edit 的 `details.diff`；其它工具的完整
                // `result_payload` 只在扩展折叠行/展开重渲染里使用。大工具结果（几十 MB）
                // 每一条都序列化一份 JSON 会显著抬高启动内存，这里按需生成。
                let needs_payload = include_payload
                    || matches!(
                        out.get(index),
                        Some(pi_tui::TranscriptItem::ToolCall { name, .. }) if name == "edit"
                    );
                let payload_json = needs_payload.then(|| {
                    serde_json::json!({
                        "content": content
                            .iter()
                            .map(|block| match block {
                                pi_ai::message::ToolResultContent::Text { text, .. } =>
                                    serde_json::json!({ "type": "text", "text": text }),
                                pi_ai::message::ToolResultContent::Image { .. } =>
                                    serde_json::json!({ "type": "text", "text": "" }),
                            })
                            .collect::<Vec<_>>(),
                        "isError": *is_error,
                        // `details` 是**扁平**进条目对象的（`#[serde(flatten)] extra`），
                        // ref 的 `result.details` 就取自这里（edit 的 diff、bash 的 exitCode）。
                        "details": extra
                            .get("details")
                            .cloned()
                            .unwrap_or(serde_json::Value::Null),
                    })
                    .to_string()
                });
                if let Some(pi_tui::TranscriptItem::ToolCall {
                    output,
                    is_error: flag,
                    result_payload,
                    ..
                }) = out.get_mut(index)
                {
                    *output = Some(output_text);
                    *flag = *is_error;
                    if let Some(payload_json) = payload_json {
                        *result_payload = Some(payload_json);
                    }
                }
                if let Some(started) = result_started {
                    result_time += started.elapsed();
                }
                // 图片条目追加在工具块**之后**（ref 的组件顺序：spacer + Image）。
                for (data, mime_type) in images {
                    let Some((data, mime_type)) = image_for_display(data, mime_type) else {
                        continue;
                    };
                    out.push(pi_tui::TranscriptItem::Image {
                        data,
                        mime_type,
                        filename: None,
                    });
                }
            }
            pi_ai::message::Message::System { .. }
            | pi_ai::message::Message::Custom { .. }
            | pi_ai::message::Message::BashExecution { .. }
            | pi_ai::message::Message::BranchSummary { .. }
            | pi_ai::message::Message::CompactionSummary { .. } => {}
        }
    }
    if !thinking_groups.is_empty() {
        let started = profiling.then(std::time::Instant::now);
        let mut labels = Vec::new();
        let mut groups = Vec::new();
        for (base, slots, content) in thinking_groups {
            labels.push((base, slots));
            groups.push(serde_json::Value::Array(content));
        }
        let results = crate::ext_tools::thinking_labels(&groups, false);
        if let Some(started) = started {
            thinking_time += started.elapsed();
        }
        for ((base, slots), (label, hidden)) in labels.into_iter().zip(results) {
            for slot in slots {
                if let Some(pi_tui::TranscriptItem::Thinking {
                    label: target,
                    hidden: target_hidden,
                    ..
                }) = out.get_mut(base + slot)
                {
                    if label.is_some() {
                        *target = label.clone();
                    }
                    *target_hidden = hidden;
                }
            }
        }
    }
    if profiling {
        crate::stages::mark_stats(
            "transcript_profile",
            &format!(
                "messages={} tool_calls={} tool_results={} thinking_blocks={} args_bytes={} args_ms={} result_ms={} thinking_ms={} total_ms={}",
                messages.len(),
                tool_calls,
                tool_results,
                thinking_blocks,
                args_bytes,
                args_time.as_millis(),
                result_time.as_millis(),
                thinking_time.as_millis(),
                profile_start.elapsed().as_millis()
            ),
        );
    }
    out
}

/// 把结果载荷里的正文截到 8 KiB（F51/Z1）。
///
/// 只用于**摘要不依赖正文**的工具（见 `tool_row_request` 的注释）：折叠行要的
/// `details.exitCode` / `details.diff` 都在 `details` 里，正文只是体积。
fn truncate_result_payload(mut payload: serde_json::Value) -> serde_json::Value {
    const LIMIT: usize = 8 * 1024;
    if let Some(blocks) = payload
        .get_mut("content")
        .and_then(|value| value.as_array_mut())
    {
        for block in blocks.iter_mut() {
            if let Some(text) = block.get("text").and_then(|value| value.as_str()) {
                if text.len() > LIMIT {
                    let mut cut = LIMIT;
                    while cut > 0 && !text.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    block["text"] = serde_json::Value::String(text[..cut].to_string());
                }
            }
        }
    }
    payload
}

/// 为**非内置工具**补扩展渲染器（F51/Z0）。
///
/// 内置工具（bash/edit/read/write/ls/grep/find/powershell）由 `pi-tui` 原生渲染，
/// 不走 RPC；其余工具（扩展注册的，如 `report_to_user`、`todo`）在 ref 里靠
/// `renderCall`/`renderResult` 决定行内容 —— 恢复路径此前完全没有请求它们，
/// 于是这些工具恢复后丢掉自己的渲染器（头部退化成"名字 + 参数摘要"）。
fn fill_extension_renderers(items: &mut [pi_tui::TranscriptItem]) {
    for item in items.iter_mut() {
        let pi_tui::TranscriptItem::ToolCall {
            name,
            args_json,
            result_payload,
            is_error,
            render_lines,
            result_render_lines,
            tool_known,
            ..
        } = item
        else {
            continue;
        };
        if matches!(
            name.as_str(),
            "bash" | "powershell" | "edit" | "read" | "write" | "ls" | "grep" | "find"
        ) {
            continue;
        }
        // 是否有定义（决定"名字"还是"名字 + JSON 参数块"）。
        if tool_known.is_none() {
            *tool_known = crate::ext_tools::tool_definition_known(name);
        }
        if render_lines.is_none() {
            if let Some(args) = args_json
                .as_deref()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
            {
                *render_lines = crate::ext_tools::render_tool_block(
                    name,
                    "call",
                    serde_json::json!({ "args": args }),
                    4096,
                );
            }
        }
        if result_render_lines.is_none() {
            if let Some(payload) = result_payload
                .as_deref()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
            {
                *result_render_lines = crate::ext_tools::render_tool_block(
                    name,
                    "result",
                    serde_json::json!({
                        "result": payload,
                        "options": { "expanded": false, "isPartial": false },
                    }),
                    4096,
                );
            }
        }
        let _ = is_error;
    }
}

/// 把内容块里的文本按行拼接（忽略 thinking / 工具调用 / 图片）。
/// 与 [`tool_summary_for`] 相同，但**借用** `arguments`（不复制整个对象）。
///
/// F59/E3b：`serde_json::Value::Object(arguments.clone())` 在 `write`/`edit` 上会克隆
/// 整份文件内容（单条几 MB，2917 条累计可观）。这里直接按 key 取 `&str`。
fn tool_summary_from_args(
    name: &str,
    arguments: &serde_json::Map<String, serde_json::Value>,
) -> String {
    let field = |keys: &[&str]| -> Option<String> {
        keys.iter()
            .find_map(|key| arguments.get(*key).and_then(|value| value.as_str()))
            .map(str::to_string)
    };
    let picked = match name {
        // ref 的路径键序 `file_path ?? path ?? filePath`（`renderers/write.ts:103` 等）。
        "read" | "write" | "edit" | "ls" | "grep" | "find" => {
            field(&["file_path", "path", "filePath"])
        }
        "bash" | "powershell" => field(&["command"]),
        "todo" | "report_to_user" => field(&["kind"]),
        _other => None,
    };
    if let Some(text) = picked {
        return text;
    }
    match arguments.values().find_map(|value| value.as_str()) {
        Some(text) => text.to_string(),
        None if arguments.is_empty() => String::new(),
        None => serde_json::Value::Object(arguments.clone()).to_string(),
    }
}

fn text_of(blocks: &[pi_ai::types::Content]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            pi_ai::types::Content::Text { text, .. } => Some(text.as_str()),
            pi_ai::types::Content::Thinking { .. }
            | pi_ai::types::Content::ToolCall { .. }
            | pi_ai::types::Content::Image { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 安装 panic hook：先把终端恢复，再调用原 hook（保证 panic 也能恢复）。
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mut out = std::io::stdout();
        let _ = execute!(
            out,
            event::DisableBracketedPaste,
            cursor::Show,
            terminal::LeaveAlternateScreen
        );
        let _ = out.flush();
        let _ = terminal::disable_raw_mode();
        // 崩溃现场落盘（ref 也写 `pi-tui-crash.log`，见 `tui-main-screen.ts:519`）：
        // 写到配置目录下的 `crash.log`，真机崩溃后可直接把该文件发回来定位。
        // 只做**追加**，不覆盖历史；写不了就算了（不能因为日志再 panic 一次）。
        if let Ok(dir) = std::env::var("PI_CODING_AGENT_DIR") {
            let path = std::path::Path::new(&dir).join("crash.log");
            let message = info
                .payload()
                .downcast_ref::<&str>()
                .map(|text| (*text).to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "（无消息）".to_string());
            let location = info
                .location()
                .map(|place| format!("{}:{}:{}", place.file(), place.line(), place.column()))
                .unwrap_or_else(|| "（无位置）".to_string());
            append_crash_entry(&path, &location, &message);
            let _ = writeln!(
                std::io::stderr(),
                "pi-rs 崩溃：{message}（{location}）——详情已写入 {}",
                path.display()
            );
        }
        previous(info);
    }));
}

/// 监听 SIGINT/SIGTERM，置位后由主循环负责恢复并退出。
///
/// Windows 没有 `SIGTERM`/进程组语义：Ctrl+C 由 crossterm 变成按键事件，
/// 主循环按 `TuiEvent::Quit` 处理，所以这里在 Windows 上是**空实现**。
#[cfg(windows)]
pub fn watch_signals(flag: Arc<AtomicBool>) {
    let _ = flag;
}

/// 监听 SIGINT/SIGTERM（Unix）。
#[cfg(unix)]
pub fn watch_signals(flag: Arc<AtomicBool>) {
    // **必须在独立线程的独立 runtime 里监听**：`run` 的主循环用阻塞式 `recv_timeout`，
    // 若信号任务挂在同一个 current-thread runtime 上就永不被 poll ⇒ 信号置不了位、
    // 进程不退出、终端停在 raw（P7-3/W4 实测：SIGINT/SIGTERM 两例卡住）。
    std::thread::spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        runtime.block_on(async move {
            let mut sigint =
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()) {
                    Ok(stream) => stream,
                    Err(_) => return,
                };
            let mut sigterm =
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                    Ok(stream) => stream,
                    Err(_) => return,
                };
            // **SIGHUP 必须一起监听**（F2 追加）：ref 的交互模式在非 Windows 上把
            // `SIGHUP` 与 `SIGTERM` 并列为优雅关停信号
            // （`interactive-mode.ts:4233-4252`：`signals.push("SIGHUP")`，处理器里先
            // `killTrackedDetachedChildren()` 再 `shutdown({fromSignal:true})`）。
            // 不监听时 SSH/终端断开（SIGHUP）会按默认动作直接杀进程 ⇒ 终端停在 raw、
            // 队列里的按键被 shell 读走，表现为退出后打印 `0;5:3u` 这类残片。
            let mut sighup =
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()) {
                    Ok(stream) => stream,
                    Err(_) => return,
                };
            tokio::select! {
                _ = sigint.recv() => flag.store(true, Ordering::SeqCst),
                _ = sigterm.recv() => flag.store(true, Ordering::SeqCst),
                _ = sighup.recv() => flag.store(true, Ordering::SeqCst),
            }
        });
    });
}

/// 最小 base64 编码（RFC 4648，带 `=` 填充）——OSC 52 剪贴板需要它，避免新增依赖。
#[must_use]
pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).map_or(0, |byte| u32::from(*byte));
        let b2 = chunk.get(2).map_or(0, |byte| u32::from(*byte));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(TABLE[((triple >> 18) & 0x3f) as usize]));
        out.push(char::from(TABLE[((triple >> 12) & 0x3f) as usize]));
        out.push(if chunk.len() > 1 {
            char::from(TABLE[((triple >> 6) & 0x3f) as usize])
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            char::from(TABLE[(triple & 0x3f) as usize])
        } else {
            '='
        });
    }
    out
}

/// 切换模型后刷新 footer 的 `x%/Nk`：`window` 跟着**当前**模型走（ref `footer.ts:151-158`
/// 每次渲染都取当前模型），百分比按同口径重算（有 usage 用 input，否则用 system 估算）。
fn refresh_model_window(
    state: &mut pi_tui::TuiState,
    parts: &AgentParts,
    history: &std::sync::Mutex<Vec<pi_ai::message::Message>>,
) {
    let window_tokens = context_window_of(parts);
    // 基数取**最后一条 assistant 的 usage**（ref `agent-session.ts:3858-3902` 的
    // `calculateContextTokens(usage)`），**不是** footer 上那个 `↑88M` 的累计值：
    // 真机上拿累计值一除就变成 `33416.0%/262k`。
    let last_input = history
        .lock()
        .ok()
        .and_then(|messages| {
            messages.iter().rev().find_map(|message| {
                if let pi_ai::message::Message::Assistant(assistant) = message {
                    // ref `compaction.ts:170-183` `getAssistantUsage`：**中止/失败**的 assistant
                    // 与 `calculateContextTokens(usage) == 0` 的响应一律跳过，否则恢复会话时
                    // 最后一条是 aborted（usage 全 0）⇒ 退化成"只算 system"，页脚显示 1.0%
                    // 而 TS 用更早那条真实 usage 显示 138.6%（真机实测）。
                    let usable = !matches!(
                        assistant.stop_reason,
                        pi_ai::StopReason::Aborted | pi_ai::StopReason::Error
                    );
                    let tokens = pi_ai::calculate_context_tokens(&assistant.usage);
                    (usable && tokens > 0).then_some(tokens)
                } else {
                    None
                }
            })
        })
        .unwrap_or(0);
    // ref `compaction.ts:218-246`：有可用 usage ⇒ `usage + 其后消息估算`；没有才逐条估。
    let percent = if window_tokens == 0 {
        None
    } else {
        let mut estimate_messages = vec![parts.system_message.clone()];
        if let Ok(guard) = history.lock() {
            estimate_messages.extend(guard.iter().cloned());
        }
        let projected =
            pi_core::agent::compaction::estimate_context_tokens(&estimate_messages).tokens;
        Some(projected as f64 / window_tokens as f64 * 100.0)
    };
    let _ = last_input;
    let _ = apply(
        state,
        TuiEvent::Usage {
            input: state.usage_input,
            output: state.usage_output,
            percent,
            window: pi_tui::format_tokens(window_tokens),
            auto: true,
            cost: if state.usage_cost > 0.0 {
                Some(state.usage_cost)
            } else {
                None
            },
            cache_read: state.usage_cache_read,
            cache_write: state.usage_cache_write,
            cache_hit_rate: state.usage_cache_hit_rate,
        },
    );
}

/// 切换模型时重建的结果：provider 实例 + 该模型的上下文窗口。
pub struct BuiltModel {
    pub provider: std::sync::Arc<dyn pi_ai::Provider>,
    pub context_window: u64,
    pub api: String,
    pub max_tokens: u64,
    pub reasoning: bool,
    pub supports_images: bool,
    pub instruction_role: Option<String>,
    /// 该模型的 ref **Model 对象**（`ai/src/types.ts:982-1002`）。
    /// `model_select` 事件要原样带上它（`extensions/types.ts:914-919`）。
    pub model_json: serde_json::Value,
}

/// 切换前的模型（`model_select` 的 `previousModel`，ref `types.ts:917`）。
///
/// 只带 `id`/`provider`/`reasoning`/`contextWindow`——与 [`set_ctx_model_object`]
/// 存的同一个最小形状。`state.model` 为空（尚未选过模型）时返回 `None`。
fn previous_model_json(parts: &AgentParts) -> Option<serde_json::Value> {
    let (id, provider, context_window) = parts
        .model_state
        .lock()
        .map(|guard| {
            (
                guard.model_id.clone(),
                guard.provider_name.clone(),
                guard.context_window,
            )
        })
        .ok()?;
    if id.is_empty() {
        return None;
    }
    let reasoning = crate::list_models::model_is_reasoning(&parts.agent_dir, &provider, &id);
    Some(serde_json::json!({
        "id": id,
        "provider": provider,
        "reasoning": reasoning,
        "contextWindow": context_window,
    }))
}

/// 用 `models.json` + 内置目录重新解析并构造指定模型的 provider（`Ctrl+P` 用）。
fn rebuild_provider(
    parts: &AgentParts,
    provider: &str,
    model_id: &str,
) -> Result<BuiltModel, String> {
    let path = parts.agent_dir.join("models.json");
    // 没有 `models.json` 是正常状态（只放 `auth.json` 的机器）：按空配置走内置目录。
    let config = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<pi_ai::config::ModelsConfig>(&text)
            .map_err(|error| format!("models.json 解析失败：{error}"))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            pi_ai::config::ModelsConfig::default()
        }
        Err(error) => return Err(format!("{} 读取失败：{error}", path.display())),
    };
    let catalog = crate::runtime::load_builtin_catalog(&parts.agent_dir);
    let resolved = config
        .resolve_with_catalog(provider, model_id, catalog.as_deref())
        .map_err(|error| format!("{provider}/{model_id} 解析失败：{error}"))?;
    let built = crate::runtime::build_provider(&resolved, None)?;
    // 切换模型后图片管线的档位随之更新（F300）。
    crate::runtime::apply_image_limits(&resolved);
    Ok(BuiltModel {
        provider: built,
        context_window: resolved.context_window,
        api: resolved.api.clone(),
        max_tokens: resolved.max_tokens,
        reasoning: resolved.reasoning,
        supports_images: resolved.input_supported.iter().any(|kind| kind == "image"),
        instruction_role: resolved.instruction_role(),
        model_json: crate::ext_tools::model_json(&resolved),
    })
}

/// 把 `/settings` 的一次改值落到界面状态上（ref 里由 `onChange` 回调改 settings 并重绘）。
///
/// 目前只有 `autocompact` 会影响可见输出：状态行的 ` (auto)` 后缀（`footer.ts:151`）。
/// 为 `/settings → Per-Model Thinking Level` 收集第 1/2 步要用的模型条目。
///
/// 模型列表来自 `list_models::collect_models`（`models.json` + 内置目录里已认证的 provider），
/// 当前模型排在最前（ref `settings-selector.ts:604-612` 的排序），其后按 provider 名排。
/// 档位集合走 `thinking_selector::supported_levels`（非 reasoning 模型只有 `off`）；
/// 当前覆盖值读 `settings.modelThinkingLevels["provider/modelId"]`。
fn model_thinking_entries(
    agent_dir: &std::path::Path,
    current_provider: &str,
    current_model: &str,
) -> Vec<crate::settings_selector::ModelThinkingEntry> {
    let models_json_text = std::fs::read_to_string(agent_dir.join("models.json")).ok();
    let authenticated =
        crate::list_models::authenticated_providers(agent_dir, models_json_text.as_deref());
    let catalog = crate::runtime::load_builtin_catalog(agent_dir);
    let rows = crate::list_models::collect_models(
        models_json_text.as_deref(),
        catalog.as_deref(),
        &authenticated,
    );
    let mut entries: Vec<crate::settings_selector::ModelThinkingEntry> = rows
        .iter()
        .map(|row| crate::settings_selector::ModelThinkingEntry {
            id: row.id.clone(),
            provider: row.provider.clone(),
            levels: crate::thinking_selector::supported_levels(row.reasoning, None),
            override_level: crate::settings::model_thinking_level(
                agent_dir,
                &row.provider,
                &row.id,
            ),
        })
        .collect();
    if entries.is_empty() {
        // 一个模型都没配（例如刚装上还没登录）：至少给出当前模型，避免空面板。
        entries.push(crate::settings_selector::ModelThinkingEntry {
            id: current_model.to_string(),
            provider: current_provider.to_string(),
            levels: vec!["off"],
            override_level: crate::settings::model_thinking_level(
                agent_dir,
                current_provider,
                current_model,
            ),
        });
    }
    // 当前模型优先（ref 的排序第一条），其余按 provider 名稳定排序。
    entries.sort_by(|a, b| {
        let a_current = a.provider == current_provider && a.id == current_model;
        let b_current = b.provider == current_provider && b.id == current_model;
        b_current
            .cmp(&a_current)
            .then_with(|| a.provider.cmp(&b.provider))
    });
    entries
}

/// Theme 子菜单里的**实时预览**（ref `settings-selector.ts:298-303` 的 `onThemePreview`）：
/// 光标移动就按当前行切换主题，`Esc` 退出时由调用点恢复持久化的设置。
fn preview_theme(state: &mut TuiState, selector: &SelectorUi) {
    let SelectorUi::Theme(submenu) = selector else {
        return;
    };
    let Some(setting) = submenu.preview() else {
        return;
    };
    let resolved = crate::settings::resolve_theme_name(
        Some(&setting),
        std::env::var("COLORFGBG").ok().as_deref(),
    );
    let _ = apply(state, TuiEvent::ThemeName(resolved));
}

fn apply_settings_change(
    state: &mut pi_tui::TuiState,
    change: Option<(&'static str, String)>,
    agent_dir: Option<&std::path::Path>,
) -> Option<String> {
    let (id, value) = change?;
    if id == "autocompact" {
        pi_tui::set_auto_compact(state, value == "true");
    }
    // `Show images` / `Image width`（ref `settings-selector.ts:727-744`）：改完立刻按新值渲染
    // （ref 的 `onChange` 直接改 `config` 并 `requestRender()`）。
    if id == "show-images" {
        state.show_images = value == "true";
    }
    if id == "image-width-cells" {
        if let Ok(width) = value.parse::<u32>() {
            state.image_width_cells = width.max(1);
        }
    }
    // 图片归一化开关**当场生效**（ref `getImageAutoResize()` 每次读设置，不是启动快照）。
    if id == "auto-resize-images" {
        pi_core::image_process::set_auto_resize(value == "true");
    }
    // fullscreen 设置改完立即生效（ref `settings-selector.ts` 的 onChange 回写 config）。
    if id == "fullscreen-scrollbar" {
        state.fullscreen_scrollbar = match value.as_str() {
            "always" => "always".to_string(),
            "hidden" => "hidden".to_string(),
            _other => "auto".to_string(),
        };
    }
    if id == "fullscreen-copy-on-select" {
        state.fullscreen_copy_on_select = value == "true";
    }
    if id == "fullscreen-exit-output" {
        state.fullscreen_exit_output = if value == "resume-hint" {
            "resume-hint".to_string()
        } else {
            "transcript".to_string()
        };
    }
    // 写回 settings.json（ref `onChange` → `SettingsManager.save()`）。
    // 数字项的界面值是**标签**（如 `5 min`）而不是毫秒时，`json_value_for` 会返回 `None`，
    // 此时不落盘（宁可少写也不写错值）；这类条目要等 c3 补标签→数值映射。
    if let Some(agent_dir) = agent_dir {
        // 界面值不是该类型的合法值（如 `http-idle-timeout` 的 `5 min` 标签）时
        // `persist_change` 返回 `Ok(false)` ⇒ 不写，避免写错值。
        let _ = crate::settings::persist_change(agent_dir, id, &value);
    }
    // ref 里这几项改值后会 `showStatus(...)` 往会话区追一行（`interactive-mode.ts:4837-4840`
    // `HTTP idle timeout:`、`:4841-4843` `Cache warming:`、`:4950-4953` `TUI mode:`）。
    match id {
        "http-idle-timeout" => Some(format!("HTTP idle timeout: {value}")),
        "cache-warming-mode" => Some(format!("Cache warming: {value}")),
        "tui-mode" => Some(format!("TUI mode: {value}")),
        "autocompact"
        | "auto-resize-images"
        | "block-images"
        | "skill-commands"
        | "show-hardware-cursor"
        | "editor-padding"
        | "output-padding"
        | "autocomplete-max-visible"
        | "clear-on-shrink"
        | "terminal-progress"
        | "steering-mode"
        | "follow-up-mode"
        | "transport"
        | "hide-thinking"
        | "mermaid-rendering"
        | "cache-miss-notices"
        | "collapse-changelog"
        | "quiet-startup"
        | "install-telemetry"
        | "default-project-trust"
        | "double-escape-action"
        | "tree-filter-mode"
        | "warnings"
        | "model-thinking"
        | "fullscreen-exit-output"
        | "fullscreen-scrollbar"
        | "fullscreen-copy-on-select"
        | "theme" => None,
        other => {
            // 未在表里的 id（新增条目忘记登记）不产生状态行，不 panic。
            let _ = other;
            None
        }
    }
}

/// 当前生效的模型与它的 provider（P7-7f M：`Ctrl+P` / `/model` 选中会替换）。
pub struct CurrentModelState {
    /// 模型 id（`models.json` 的 `id`）。
    pub model_id: String,
    /// provider 标识（`openai-completions` 等）。
    pub provider_name: String,
    /// 已构造的 provider 实例。
    pub provider: std::sync::Arc<dyn pi_ai::Provider>,
    /// 该模型的上下文窗口 token 数（切换模型时跟着换；footer 的 `x%/Nk` 与
    /// 无 usage 时的百分比估算都读它，ref `footer.ts:151-158` 用的是**当前**模型）。
    pub context_window: u64,
    pub api: String,
    pub max_tokens: u64,
    pub reasoning: bool,
    pub supports_images: bool,
    pub instruction_role: Option<String>,
}

/// 当前生效模型的上下文窗口：优先取 `model_state`（切换后已更新），
/// 退化到装配时的值（`context_window` 与 `model_state` 不一致只可能发生在测试桩里）。
pub fn context_window_of(parts: &AgentParts) -> u64 {
    parts
        .model_state
        .lock()
        .map(|state| state.context_window)
        .ok()
        .filter(|window| *window > 0)
        .unwrap_or(parts.context_window)
}

/// 打开中的选择器（P7-7）。两者共用一套按键拦截：字符进搜索框、Enter/Esc 关闭。
/// 扩展发起的阻塞式 UI 询问（`ctx.ui.select/confirm/input`）。
///
/// 版式照 ref `components/extension-selector.ts:38-100`：选择器**替换编辑器**
/// （`interactive-mode.ts:2624-2628` 的 `editorContainer.clear(); addChild(selector)`），
/// 我们复用 `BelowEditor` 面板（它本来就替换编辑器输入行、夹在上下边框之间）。
struct ExtAsk {
    /// `select` / `confirm` / `input`。
    kind: String,
    /// 标题。
    title: String,
    /// `select` 的候选。
    options: Vec<String>,
    /// 当前高亮项。
    selected: usize,
    /// `input` 已输入的文本。
    buffer: String,
    /// 回填答案。
    reply: Option<tokio::sync::oneshot::Sender<serde_json::Value>>,
    /// `confirm` 的正文（ref `types.ts:142` 的 `message`）。
    message: Option<String>,
}

impl ExtAsk {
    /// 面板内容（不含编辑器上下边框）。
    fn lines(&self) -> Vec<String> {
        let mut lines = vec![String::new(), format!(" {}", self.title), String::new()];
        match self.kind.as_str() {
            "select" => {
                for (index, option) in self.options.iter().enumerate() {
                    if index == self.selected {
                        lines.push(format!(" → {option}"));
                    } else {
                        lines.push(format!("   {option}"));
                    }
                }
                lines.push(String::new());
                lines.push(" ↑↓ navigate  enter select  escape/ctrl+c cancel".to_string());
            }
            "confirm" => {
                lines.push(String::new());
                if let Some(message) = self.message.as_deref() {
                    for line in message.split('\n') {
                        lines.push(format!(" {line}"));
                    }
                }
                lines.push(" enter yes  escape/ctrl+c cancel".to_string());
            }
            "editor" => {
                // 多行：逐行显示（空内容也给一行，光标位置可见）。
                if self.buffer.is_empty() {
                    lines.push(" ".to_string());
                } else {
                    for line in self.buffer.split('\n') {
                        lines.push(format!(" {line}"));
                    }
                }
                lines.push(String::new());
                lines.push(
                    " enter submit  alt+enter/ctrl+j newline  escape/ctrl+c cancel".to_string(),
                );
            }
            _other => {
                lines.push(format!("> {}", self.buffer));
                lines.push(String::new());
                lines.push(" enter submit  escape/ctrl+c cancel".to_string());
            }
        }
        lines.push(String::new());
        lines
    }

    fn answer(&mut self, value: serde_json::Value) {
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(value);
        }
    }
}

enum SelectorUi {
    /// `/model`（P7-7a）。
    Model(crate::model_selector::ModelSelector),
    /// `/thinking`（P7-7b）。
    Thinking(crate::thinking_selector::ThinkingSelector),
    /// `/settings`（P7-7c1）；第二项是面板宽度（行内两列对齐用）。
    Settings(crate::settings_selector::SettingsSelector, usize),
    /// `/settings` → Theme 子菜单（P7-7c3b）。
    Theme(crate::settings_selector::ThemeSubmenu),
    /// `/settings` → Warnings 子菜单（P7-7c3c）。
    Warnings(crate::settings_selector::WarningsSubmenu),
    /// `/settings` → `Default thinking level per model` 两步子菜单（P7-7c3d）。
    ModelThinking(crate::settings_selector::ModelThinkingSubmenu),
    /// `/resume` 会话选择器（P7-7d1）；第二项是面板宽度（头部右对齐用）。
    Resume(crate::settings_selector::ResumeSelector, usize),
    /// `/tree` 会话树（P7-7e1/e2）；第二项是面板宽度（头部边框用）。
    Tree(crate::settings_selector::TreeSelector, usize),
    /// `/fork` 的用户消息选择器（ref `interactive-mode.ts:5351-5353`）。
    Fork(crate::settings_selector::ForkSelector),
    /// `/scoped-models` 模型配置面板（ref `scoped-models-selector.ts:97-220`）。
    ScopedModels(crate::settings_selector::ScopedModelsSelector),
    Trust(crate::settings_selector::TrustSelector),
    /// `/tree` 选中非叶子后的 `Summarize branch?` 提示（P7-7e e4a）。
    Summarize(crate::settings_selector::SummarizeSelector),
    /// `/tree` 的 `shift+l` 标签输入（P7-7e）；第二项是面板宽度（头部块用）。
    Label(crate::settings_selector::LabelInput, usize),
}

impl SelectorUi {
    fn push(&mut self, ch: char) {
        match self {
            SelectorUi::Model(sel) => sel.push(ch),
            SelectorUi::Thinking(sel) => sel.push(ch),
            SelectorUi::Settings(sel, _) => sel.push(ch),
            // 子菜单没有搜索框（`SelectSubmenu` 未开 searchable）⇒ 字符忽略。
            SelectorUi::Theme(_) | SelectorUi::Warnings(_) => {}
            SelectorUi::ModelThinking(sel) => sel.push(ch),
            SelectorUi::Resume(_, _)
            | SelectorUi::Fork(_)
            | SelectorUi::ScopedModels(_)
            | SelectorUi::Trust(_) => {}
            SelectorUi::Tree(_, _) | SelectorUi::Summarize(_) => {}
            SelectorUi::Label(sel, _) => sel.push(ch),
        }
    }

    fn pop(&mut self) {
        match self {
            SelectorUi::Model(sel) => sel.pop(),
            SelectorUi::Thinking(sel) => sel.pop(),
            SelectorUi::Settings(sel, _) => sel.pop(),
            SelectorUi::Theme(_) | SelectorUi::Warnings(_) => {}
            SelectorUi::ModelThinking(sel) => sel.pop(),
            SelectorUi::Resume(_, _)
            | SelectorUi::Fork(_)
            | SelectorUi::ScopedModels(_)
            | SelectorUi::Trust(_) => {}
            SelectorUi::Tree(_, _) | SelectorUi::Summarize(_) => {}
            SelectorUi::Label(sel, _) => sel.pop(),
        }
    }

    /// 上移选中项（只有 `/settings` 支持；其余选择器单条/忽略）。
    fn move_up(&mut self) {
        match self {
            SelectorUi::Settings(sel, _) => sel.move_up(),
            SelectorUi::Theme(sel) => sel.move_up(),
            SelectorUi::Warnings(_) => {}
            SelectorUi::ModelThinking(sel) => sel.move_up(),
            SelectorUi::Resume(sel, _) => sel.move_up(),
            SelectorUi::Fork(sel) => sel.move_up(),
            SelectorUi::ScopedModels(sel) => sel.move_up(),
            SelectorUi::Trust(sel) => sel.move_up(),
            SelectorUi::Tree(sel, _) => sel.move_up(),
            SelectorUi::Summarize(sel) => sel.move_up(),
            SelectorUi::Label(_, _) => {}
            SelectorUi::Model(sel) => sel.move_up(),
            SelectorUi::Thinking(_) => {}
        }
    }

    /// 下移选中项（只有 `/settings` 支持）。
    fn move_down(&mut self) {
        match self {
            SelectorUi::Settings(sel, _) => sel.move_down(),
            SelectorUi::Theme(sel) => sel.move_down(),
            SelectorUi::Warnings(_) => {}
            SelectorUi::ModelThinking(sel) => sel.move_down(),
            SelectorUi::Resume(sel, _) => sel.move_down(),
            SelectorUi::Fork(sel) => sel.move_down(),
            SelectorUi::ScopedModels(sel) => sel.move_down(),
            SelectorUi::Trust(sel) => sel.move_down(),
            SelectorUi::Tree(sel, _) => sel.move_down(),
            SelectorUi::Summarize(sel) => sel.move_down(),
            SelectorUi::Label(_, _) => {}
            SelectorUi::Model(sel) => sel.move_down(),
            SelectorUi::Thinking(_) => {}
        }
    }

    /// 是否为子菜单（`Esc`/`Enter` 语义分叉用）。
    fn is_submenu(&self) -> bool {
        matches!(
            self,
            SelectorUi::Theme(_) | SelectorUi::Warnings(_) | SelectorUi::ModelThinking(_)
        )
    }

    /// 是否为 `/settings` 选择器（`Enter` 语义分叉用）。
    fn is_settings(&self) -> bool {
        matches!(self, SelectorUi::Settings(_, _))
    }

    /// 激活当前条目（只有 `/settings` 支持：循环改值）；返回被改动的 `(id, 新值)`。
    fn activate(&mut self) -> Option<(&'static str, String)> {
        match self {
            SelectorUi::Settings(sel, _) => sel.activate(),
            // 子菜单的 Enter 由调用点单独处理（要回退到父列表）。
            SelectorUi::Theme(_)
            | SelectorUi::Warnings(_)
            | SelectorUi::ModelThinking(_)
            | SelectorUi::Resume(_, _)
            | SelectorUi::Fork(_)
            | SelectorUi::ScopedModels(_)
            | SelectorUi::Trust(_)
            | SelectorUi::Tree(_, _)
            | SelectorUi::Summarize(_)
            | SelectorUi::Label(_, _)
            | SelectorUi::Model(_)
            | SelectorUi::Thinking(_) => None,
        }
    }

    fn lines(&self) -> Vec<String> {
        match self {
            SelectorUi::Model(sel) => sel.lines(),
            SelectorUi::Thinking(sel) => sel.lines(),
            SelectorUi::Settings(sel, cols) => sel.lines(*cols),
            SelectorUi::Theme(sel) => sel.lines(),
            SelectorUi::Warnings(sel) => sel.lines(),
            SelectorUi::ModelThinking(sel) => sel.lines(),
            SelectorUi::Resume(sel, cols) => sel.lines(*cols),
            SelectorUi::Fork(sel) => sel.lines(),
            SelectorUi::ScopedModels(sel) => sel.lines(),
            SelectorUi::Trust(sel) => sel.lines(),
            SelectorUi::Tree(sel, cols) => pad_tree_selected(sel.lines(*cols), *cols),
            SelectorUi::Summarize(sel) => sel.lines(),
            SelectorUi::Label(sel, cols) => sel.lines(*cols),
        }
    }
}

/// 一个"可切换模型"：`provider + modelId`。
///
/// ref 的 `settings.enabledModels` 形如 `provider/modelId`，而模型 id 自身可能含 `/`
/// （如 `deepseek/deepseek-v4.1-flash`）⇒ 解析时按**第一个** `/` 切分。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelChoice {
    pub provider: String,
    pub id: String,
    /// 显示名（`models.json` 的 `name`；缺省与 `id` 相同）。
    ///
    /// `/scoped-models` 面板的分页行与 `Model Name:` 行用它（ref
    /// `scoped-models-selector.ts:262-268` 用 `item.model.name`）；Ctrl+P 只用 `id`。
    pub name: String,
}

/// 按 `/scoped-models` 的启用集合过滤 Ctrl+P 候选，并**按启用顺序**排列
/// （ref `scoped-models-selector.ts:77-81` 的 `getSortedIds` + `:250-270` 的
/// `setScopedModels`：循环顺序就是启用列表的顺序）。
///
/// `enabled == None`（全部启用）时保持 `available_models` 的原顺序。
/// 显式列表里**不在可用集**的 id 会被丢掉（ref 的 `filter((id) => modelsById.has(id))`）。
#[must_use]
fn scoped_model_choices(
    available: &[ModelChoice],
    enabled: &std::sync::Arc<std::sync::Mutex<pi_tui::scoped_models::EnabledIds>>,
) -> Vec<ModelChoice> {
    let Ok(guard) = enabled.lock() else {
        return available.to_vec();
    };
    let Some(list) = guard.as_ref() else {
        return available.to_vec();
    };
    // 一次建 `provider/id -> choice` 表；此前对列表里每个 id 做 `available.iter().find`，
    // scope 与可用模型都为 N 时是 O(N²)（模型多时在 Ctrl+P/面板路径上可见）。
    let by_id: std::collections::HashMap<String, &ModelChoice> = available
        .iter()
        .map(|choice| (format!("{}/{}", choice.provider, choice.id), choice))
        .collect();
    let mut out: Vec<ModelChoice> = Vec::with_capacity(list.len());
    for id in list {
        if let Some(choice) = by_id.get(id) {
            out.push((*choice).clone());
        }
    }
    out
}

/// `Ctrl+P` 的下一个候选（ref `interactive-mode.ts:4378-4394` 的循环语义）。
///
/// 真机实测：`enabledModels` 里只要有一条解析不出来（如 models.json 里没有该 id），
/// 旧实现会把**同一条错误重复到永远**——当前模型不变 ⇒ 下一次又算到同一个 `index+1`，
/// 其余模型统统切不到。这里改成逐个往后试，只返回**第一个能解析**的模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextModel<P> {
    /// 找到可用的下一个模型（带回已构建好的 provider，避免重复构建）。
    Chosen(ModelChoice, P),
    /// 可切换列表不足 2 项（ref 显示 `Only one model available`）。
    OnlyOne,
    /// 列表里的其它项全部解析失败（带回最后一条错误文案）。
    NoneSwitchable(String),
}

/// 从 `current` 往后逐个尝试，跳过解析失败的项。
///
/// `try_build` 负责把候选模型变成 provider（真实实现是 [`rebuild_provider`]，
/// 单测里传闭包以便构造失败场景）。
#[cfg(test)]
fn next_switchable_model<P>(
    choices: &[ModelChoice],
    current_id: &str,
    current_provider: &str,
    try_build: impl FnMut(&ModelChoice) -> Result<P, String>,
) -> NextModel<P> {
    next_switchable_model_directed(choices, current_id, current_provider, true, try_build)
}

/// `forward = false` 时按 `app.model.cycleBackward`（`ctrl+shift+p`）**反向**走。
///
/// ref `interactive-mode.ts:2998-2999`：两个键位绑到同一个 `cycleModel(direction)`
/// （`:2960-2997` 里 `direction === "forward" ? +1 : -1`）。
pub fn next_switchable_model_directed<P>(
    choices: &[ModelChoice],
    current_id: &str,
    current_provider: &str,
    forward: bool,
    mut try_build: impl FnMut(&ModelChoice) -> Result<P, String>,
) -> NextModel<P> {
    if choices.len() <= 1 {
        return NextModel::OnlyOne;
    }
    let len = choices.len();
    let start = choices
        .iter()
        .position(|choice| choice.id == current_id && choice.provider == current_provider)
        .unwrap_or(0);
    let mut last_error: Option<String> = None;
    for offset in 1..len {
        let index = if forward {
            (start + offset) % len
        } else {
            (start + len - offset % len) % len
        };
        let choice = &choices[index];
        match try_build(choice) {
            Ok(provider) => return NextModel::Chosen(choice.clone(), provider),
            Err(error) => last_error = Some(error),
        }
    }
    NextModel::NoneSwitchable(last_error.unwrap_or_else(|| "没有可切换的模型".to_string()))
}

/// 起一轮 agent run 所需的部件（W3-2：由 `main.rs` 用与 print 模式相同的装配构造后传入）。
pub struct AgentParts {
    /// 已构造好的 provider（print 路径同一个函数产物）。
    pub provider: std::sync::Arc<dyn pi_ai::Provider>,
    /// 会话里 `compaction` 条目的总数（ref `interactive-mode.ts:4064-4070`：
    /// `renderInitialMessages()` 末尾按它打一行 `Session compacted N times`）。
    pub compaction_count: usize,
    /// 已解析的工具集（`print_mode::default_tools` 等）。
    pub tools: Vec<std::sync::Arc<dyn pi_core::tools::tool::Tool>>,
    /// 已加载的 skills（`/skill:<name> args` 展开用，ref `agent-session.ts:1797-1821`）。
    pub skills: Vec<pi_core::skills::Skill>,
    /// 循环配置（模型/系统提示/上限等）。
    pub config: pi_core::agent::LoopConfig,
    /// 上下文窗口 token 数（footer 的 `x%/Nk` 用它换算）。
    pub context_window: u64,
    /// 会话里 system 条目的**原始形态**（`content: ""` + `sections` + `toolsAdded`）：footer 百分比
    /// 的估算要经 `estimate_tokens` 走 system 分支，照 ref `compaction.ts:320-336`。
    pub system_message: pi_ai::message::Message,
    /// 工作目录（`/resume` 的 `Current Folder` 作用域按它过滤会话）。
    pub cwd: String,
    /// `settings.branchSummary.reserveTokens`（分支摘要保留预算）。
    pub branch_summary_reserve_tokens: u64,
    /// `--continue/-c` 时被续写的会话文件路径（`None` = 新建会话）。
    pub resumed_path: Option<std::path::PathBuf>,
    /// 恢复会话时**已解析**的条目（`-c`/`--session`/`-r`）。
    ///
    /// 为什么带过来：footer 的累计用量（`session_usage_totals`）本来按路径重读整个文件，
    /// 116 MB 会话等于解析第二遍（F56/D 实测 ~1.9 s）。这里复用同一份 entries。
    /// 未恢复会话时为 `None`。
    pub resumed_entries: Option<std::sync::Arc<Vec<pi_core::session::SessionEntry>>>,
    /// `--continue` 时从会话里读出的历史消息（按顺序进 `history` 与 transcript）。
    pub initial_messages: Vec<pi_ai::message::Message>,
    /// 启动后要**自动发出**的首条提示词（ref `interactive-mode.ts:1164-1170`：
    /// `initialMessage` 直接 `session.prompt(...)`，不是预填编辑器）。
    pub initial_prompt: Option<String>,
    /// 首条提示词的图片附件（`@file` 的图片）。
    pub initial_images: Vec<(String, String)>,
    /// 其余位置参数消息（ref `initialMessages`）：首条之后逐条发出。
    pub queued_prompts: Vec<String>,
    /// 启动期告警（ref `showWarning`：`Spacer(1)` + `Text("Warning: …")` 进转录区）。
    /// 此前只 `eprintln!` 到 stderr ⇒ TUI 里完全看不见（真实配置实测：`enabledModels`
    /// 里匹配不到的 pattern，TS 打两条 `Warning: No models match pattern …`、我们的屏幕上一片空白）。
    pub startup_warnings: Vec<String>,
    /// 该 provider 下可切换的模型 id 列表（`models.json` 顺序；Ctrl+P 循环用）。
    pub available_models: Vec<ModelChoice>,
    /// **全部可用模型**（不受 `enabledModels` 限制），供 `/scoped-models` 面板列出。
    ///
    /// ref 的面板用 `modelRuntime.getAvailableSnapshot()`（`scoped-models-selector.ts:5220`
    /// 的 `allModels`）——那是**运行时全部可用模型**，与"当前 scope"是两个概念：
    /// scope 只是过滤，可开关的对象仍是全集。`available_models` 在配置了
    /// `enabledModels` 时**只含 scope 内的模型**，拿它当全集会让面板只能操作
    /// 已经启用的那些（实测：scope=[p/m2] 时面板只有 m2 一行，无法启用 m1）。
    pub all_available_models: Vec<ModelChoice>,
    /// `/scoped-models` 面板改动的**本会话生效**范围（ref
    /// `scoped-models-selector.ts:24-90` 的 `EnabledIds`：`None` = 全部启用）。
    ///
    /// 为什么单独一个共享槽而不是改 `available_models`：面板要能**即时**影响
    /// Ctrl+P（ref 的 `onChange` 立刻调 `session.setScopedModels`），而
    /// `available_models` 是装配期的只读快照（还被 `/model` 共用）。
    /// 按 `ctrl+s` 才写 settings.json，两者是两个层次。
    pub scoped_models: std::sync::Arc<std::sync::Mutex<pi_tui::scoped_models::EnabledIds>>,
    /// `settings.enabledModels` **是否显式配置**（ref 的 `scopedModels` 非空才是）。
    /// 没有配置时 `available_models` 会回落到 provider 下的全部模型，但那**不是** scope，
    /// 启动屏不应打印 `Model scope:` 行（T01 实测：多打一行会让整屏下移）。
    pub scoped_models_configured: bool,
    /// `models.json` 里**配置了模型的 provider 名**（去重）。
    /// ref ``footerData.getAvailableProviderCount()``（`components/footer.ts:193-200`）用它决定
    /// 是否显示 `(provider)` 前缀——不是"当前 scoped 列表里的 provider"。
    pub provider_names: Vec<String>,
    /// `/login` 的 provider 列表（`models.json` 的 provider 键；ref 遍历运行时 provider）。
    pub login_providers: Vec<String>,
    /// `-c`/`/resume` 时从会话里恢复的思考档位（最后一个 `thinking_level_change`）。
    pub initial_thinking_level: Option<String>,
    /// 当前模型是否推理（`models.json` 的 `reasoning`；决定思考档位集合）。
    pub supports_thinking: bool,
    /// 当前模型状态：模型 id + 已构造的 provider（Ctrl+P / `/model` 选中会替换它）。
    pub model_state: std::sync::Arc<std::sync::Mutex<CurrentModelState>>,
    /// 会话目录（`PI_CODING_AGENT_SESSION_DIR`）：`/resume` 扫描 `*.jsonl`。
    pub session_dir: std::path::PathBuf,
    /// 配置目录（`PI_CODING_AGENT_DIR`）：`/settings` 改值要写回
    /// `<agent_dir>/settings.json`（ref `settings-manager.ts:668-700`）。
    pub agent_dir: std::path::PathBuf,
    /// 会话写入器（`--no-session` 时为 `None`）：每轮结束把新消息按既有格式落盘（W4 会话层对拍的前提）。
    pub writer: Option<std::sync::Arc<std::sync::Mutex<crate::session_writer::SessionWriter>>>,
    /// 手动 `/compact` 用的压缩参数（ref `agent-session.ts:2415` 的
    /// `settingsManager.getCompactionSettings(model)`）。
    ///
    /// 与自动压缩同一份配置来源（`settings.compaction_settings()`），但这里带上下文窗口
    /// 与模型能力，`perform_auto_compaction` 才能在不带自定义指令时按 `prepare_compaction`
    /// 判定"能不能压/压到哪"。
    pub compaction: crate::auto_compaction::CompactionConfig,
}

/// 启动字节（切默认后只剩主屏路径）：`2004h` → kitty push/查询/DA1 → `2031h` → DSR 996 → 隐藏光标。
#[must_use]
pub fn startup_bytes() -> &'static [u8] {
    // Windows 走 crossterm 事件路径，**没有** Unix 那套协商层（`input.rs` + `term_negotiate`
    // + `osc11`）来消费查询应答；而 conhost 会把 DA1 应答（`\x1b[?1;0c`）写回输入缓冲，
    // 于是这些字符被当成按键插进编辑器（真机实测：启动后编辑框里已有 `[?1;0c`，`Ctrl+D`
    // 与 `Ctrl+L` 因 `input` 非空而失效）。不发查询就不会有应答；kitty 的 CSI-u 编码同样
    // 没有解析方，因此在 Windows 上也不发 kitty 查询/推送。
    #[cfg(windows)]
    {
        // **不在 Windows 上请求括号粘贴**（P8e-17）：ConPTY 会把 wezterm 回送的
        // `ESC[200~`/`ESC[201~` 拆坏——真机事件日志（`PI_TUI_EVENT_DUMP`）里整段粘贴
        // 只有按键、**一个 Esc 都没有**，末尾却多出 `1~`：说明 `ESC[20` 被 ConPTY 在
        // 我们之下吞掉、`1~` 当成普通字符送进来，应用侧无法阻止。
        // 不请求标记时终端只发纯文本，交给 `PasteBurst` 合批（conhost 通道本来就这么走）。
        b"\x1b[?2031h\x1b[?996n\x1b[?25l"
    }
    #[cfg(not(windows))]
    {
        // kitty flags **5 而不是 ref 的 7**（关掉位2=上报事件类型）：抬起事件是退出残片的唯一来源，
        // 不请求它就从机制上杜绝 `0;5:3u` 一类回显。偏离登记见 `notes/decisions.md`「F4/S4 改」。
        // 只发 ref 有的那三段：bracketed paste、kitty push+查询、DA1；再隐藏光标。
        // 此前额外发的 `?2031h`（in-band resize）与 `?996n`（DSR 查询）**ref 完全没有**
        // （`terminal.ts` 全文无此二者），且 `?996n` 的应答若未被读走会留在 tty 输入队列里，
        // 退出后被 shell 读成输入（真机"退出后方向键/输入异常"的疑似来源）。
        // 末尾追加 OSC 11 背景色查询（ref `tui.ts:1427`）：`theme` 写成 auto 形式或
        // 未设置时，用它决定 light/dark（`settings::theme_for_rgb`）。
        // **必须同时登记配额**（`Osc11State`），否则应答会被当成普通按键插进编辑器——
        // 见 `input.rs` 的 `forward_sequence` 与 `osc11::Osc11State::query_background`。
        b"\x1b[?2004h\x1b[>5u\x1b[?u\x1b[c\x1b[?25l\x1b]11;?\x07"
    }
}

/// r3 的退出字节：`2004l` → `\x1b[<u`（kitty pop）→（若开过）`\x1b[>4;0m` → `\x1b[?25h`。
///
/// 顺序依据 `terminal.ts:428` / `:434-440` / `:441`。`modify_other_keys` 由协商层状态决定
/// （本批未接线 ⇒ 恒为 `false`，但仍按参数保留以便接线后直接使用）。
#[must_use]
pub fn r3_exit_bytes(kitty_pushed: bool, modify_other_keys: bool) -> String {
    let mut out = String::from("\x1b[?2004l");
    if kitty_pushed {
        out.push_str("\x1b[<u");
    }
    if modify_other_keys {
        out.push_str("\x1b[>4;0m");
    }

    out.push_str("\x1b[?25h");
    out
}

/// 退出前把光标移到**内容末尾下方**并换行（`tui-main-screen.ts:168-176` `beforeTerminalStop`）。
///
/// TS：`write(" ")` → 按 `targetRow - hardwareCursorRow` 写 `\e[nA/B` → `"\r\n"`。
/// 该序列会让主屏**多滚一行**，因此 golden 的全文比"仅内容"多一行（P7-6o(续3)/W2.4 实测）。
/// r3 未实现它时，T05 的全文会比 TS 少一行。返回要写出的字节。
#[must_use]
pub fn before_terminal_stop_bytes(target_row: usize, hardware_cursor_row: usize) -> String {
    let mut out = String::from(" ");
    let delta = target_row as i64 - hardware_cursor_row as i64;
    if delta > 0 {
        out.push_str(&format!("\x1b[{delta}B"));
    } else if delta < 0 {
        out.push_str(&format!("\x1b[{}A", -delta));
    }
    out.push_str("\r\n");
    out
}

/// 退出写的**幂等闸门**（P7-6n/W2）：第一次返回 `true` 并置位，之后恒 `false`。
pub fn take_exit_once(restored: &mut bool) -> bool {
    if *restored {
        return false;
    }
    *restored = true;
    true
}

/// 把请求的思考档位夹到**模型支持的档位集合**内（ref `sdk.ts:251-254`
/// 的 `clampThinkingLevel`）：不支持的档位取"不超过它的最高支持档"，
/// 比所有支持档都低时取最低支持档。纯函数，便于单测。
fn clamp_thinking_level(available: &[String], requested: &str) -> String {
    const ORDER: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
    if available.iter().any(|level| level == requested) {
        return requested.to_string();
    }
    let Some(requested_index) = ORDER.iter().position(|item| *item == requested) else {
        // 未知档位：ref `models.ts:942-943` 返回 `availableLevels[0] ?? "off"`。
        return available
            .first()
            .cloned()
            .unwrap_or_else(|| "off".to_string());
    };
    // ref `models.ts:945-952`：**先向上找**（requestedIndex → 更大），再向下回退。
    for index in requested_index..ORDER.len() {
        if let Some(candidate) = ORDER.get(index) {
            if available.iter().any(|level| level == candidate) {
                return (*candidate).to_string();
            }
        }
    }
    for index in (0..requested_index).rev() {
        if let Some(candidate) = ORDER.get(index) {
            if available.iter().any(|level| level == candidate) {
                return (*candidate).to_string();
            }
        }
    }
    available
        .first()
        .cloned()
        .unwrap_or_else(|| "off".to_string())
}

/// 登录成功后解析该 provider 的默认模型（ref `completeProviderAuthentication`：
/// 刷新可用模型并选中默认模型）。取 `settings.defaultModel`（若属于该 provider），
/// 否则取 `models.json` 里该 provider 的第一个模型；都没有则保持 `no-model`。
fn model_after_login(agent_dir: &std::path::Path, provider: &str) -> Option<String> {
    // 文件可能根本不存在（零配置机器）：任一缺失都不算错误，继续往下回落内置目录。
    let settings: serde_json::Value = std::fs::read_to_string(agent_dir.join("settings.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(serde_json::Value::Null);
    let models: serde_json::Value = std::fs::read_to_string(agent_dir.join("models.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(serde_json::Value::Null);
    let ids: Vec<String> = models
        .get("providers")
        .and_then(|providers| providers.get(provider))
        .and_then(|entry| entry.get("models"))
        .and_then(|models| models.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|model| model.get("id")?.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let default_id = settings
        .get("defaultModel")
        .and_then(|value| value.as_str())
        .map(str::to_string);
    let default_provider = settings
        .get("defaultProvider")
        .and_then(|value| value.as_str());
    if default_provider == Some(provider) {
        if let Some(id) = default_id.filter(|id| ids.iter().any(|known| known == id)) {
            return Some(id);
        }
    }
    if let Some(id) = ids.first() {
        return Some(id.clone());
    }
    // `models.json` 没配这个 provider 时，用内置目录里该 provider 的第一个模型
    crate::runtime::load_builtin_catalog(agent_dir)
        .and_then(|catalog| catalog.first_model(provider).map(str::to_string))
}

/// `/login` 面板条目（ref `interactive-mode.ts:354-402` 的选择器条目）。
#[derive(Debug, Clone)]
pub struct LoginItem {
    pub label: String,
    /// `None` = 认证方式这一层（"Sign in with an account" / "Sign in with an API key"）
    pub id: Option<String>,
    pub auth_type: crate::login_options::AuthType,
}

/// `/login` 面板渲染（选中项前缀 `→`，其余缩进；提示行照 ref 原文）。
fn login_render(state: &mut pi_tui::TuiState, items: &[LoginItem], index: usize) {
    let mut lines = vec![" Select authentication method:".to_string(), String::new()];
    if items.iter().all(|item| item.id.is_some()) {
        // provider 这一层：ref 的标题是同一条 "Select authentication method:" 之后的列表，
        // 这里保持同样形式的列表，不额外加标题。
        lines.truncate(1);
        lines.push(String::new());
    }
    // ref `oauth-selector.ts:115-150`：最多 8 项，窗口以选中项为中心，
    // 被裁剪时补一行 `  (n/total)`。此前把全部 provider 一次铺出来，条目多于屏幕高度
    // 时视口会滚到底部 —— 选中的那项被顶出视图（用户报的"焦点停在最后一个供应商"）。
    let (start, end) = pi_tui::selector_window(items.len(), index, 8);
    for (position, item) in items.iter().enumerate().take(end).skip(start) {
        let marker = if position == index { " → " } else { "   " };
        lines.push(format!("{marker}{}", item.label));
    }
    if start > 0 || end < items.len() {
        lines.push(pi_tui::selector_scroll_hint(index, items.len()));
    }
    lines.push(String::new());
    lines.push(" ↑↓ navigate  enter select  escape/ctrl+c cancel".to_string());
    state.open_panel(pi_tui::PanelPlacement::BelowEditor, lines);
}

/// 认证方式层（ref `/login` 第一屏）。
fn login_method_items() -> Vec<LoginItem> {
    vec![
        LoginItem {
            label: "Sign in with an account".to_string(),
            id: None,
            auth_type: crate::login_options::AuthType::Oauth,
        },
        LoginItem {
            label: "Sign in with an API key".to_string(),
            id: None,
            auth_type: crate::login_options::AuthType::ApiKey,
        },
    ]
}

/// provider 层（按认证方式过滤）。
/// 面板行的行内分段（目前用于 `/resume` 的标题行）：左侧标题**粗体**（终端默认前景）、
/// 右侧作用域/排序状态 `muted`（ref `session-selector.ts` 的 header 行）。
/// 面板其余行仍走整行样式。
fn panel_spans_for(
    lines: &[String],
    palette: &pi_tui::theme::Palette,
) -> Vec<(usize, Vec<pi_tui::style::Span>)> {
    use pi_tui::style::{LineStyle, Span};
    let title_style = LineStyle {
        fg: None,
        bg: None,
        bold: true,
        dim: false,
        italic: false,
        underline: false,
        strike: false,
        inverse: false,
    };
    let mut out = Vec::new();
    // `/resume` 删除确认行：`Delete session? ` 是 `error`(167)，其后的
    // `enter confirm · escape/ctrl+c cancel` 是 `dim`(241)（golden T57 行 16 逐格）。
    for (row, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("Delete session?") {
            let lead = line.len() - trimmed.len();
            let head_end = lead + "Delete session? ".len();
            let _ = rest;
            // 后续是 keyHint 形式（`enter confirm · escape/ctrl+c cancel`）：
            // 键名 `dim`、说明 `muted`、` · ` 分隔符默认色（golden T57 行 16 逐格）。
            let mut spans = vec![Span::new(lead, head_end, LineStyle::fg(palette.error))];
            let mut offset = head_end;
            for (index, part) in line[head_end..].split(" · ").enumerate() {
                if index > 0 {
                    offset += " · ".len();
                }
                let key_end = part.find(' ').unwrap_or(part.len());
                if key_end > 0 {
                    spans.push(Span::new(
                        offset,
                        offset + key_end,
                        LineStyle::fg(palette.dim),
                    ));
                }
                if key_end < part.len() {
                    spans.push(Span::new(
                        offset + key_end,
                        offset + part.len(),
                        LineStyle::fg(palette.muted),
                    ));
                }
                offset += part.len();
            }
            out.push((row, spans));
        }
    }
    // `/resume` 会话行：选中行前缀 `› ` accent；右侧的「路径 + 计数 + 年龄」列在 TS 是
    // `dim`（golden T63 行 21/22 逐格：`›`/空格 = 109、右列 = 241）。
    if lines
        .iter()
        .any(|l| l.trim_start().starts_with("Resume Session"))
    {
        for (row, line) in lines.iter().enumerate() {
            if line.trim_start().starts_with("Resume Session") || line.starts_with('>') {
                continue;
            }
            let selected = line.starts_with("› ");
            if !selected && !line.starts_with("  ") {
                continue;
            }
            let lead = line.len() - line.trim_start().len();
            let Some(gap_rel) = line[lead..].find("  ") else {
                continue;
            };
            let gap = lead + gap_rel;
            let rest = &line[gap..];
            let trimmed_rest = rest.trim_start();
            if trimmed_rest.is_empty() {
                continue;
            }
            let right_start = gap + (rest.len() - trimmed_rest.len());
            let mut spans = Vec::new();
            let in_delete_confirm = lines
                .iter()
                .any(|l| l.trim_start().starts_with("Delete session?"));
            if in_delete_confirm && selected {
                // 删除确认态：选中行的标题文字变 `error`(167)（golden T57 行 21 逐格）。
                spans.push(Span::new(0, line.len(), LineStyle::bg(palette.selected_bg)));
                spans.push(Span::new(0, "› ".len(), LineStyle::fg(palette.accent)));
                let title_end = line[..gap].trim_end().len();
                if title_end > "› ".len() {
                    spans.push(Span::new(
                        "› ".len(),
                        title_end,
                        LineStyle::fg(palette.error).bold(),
                    ));
                }
                // 右列（路径/计数/年龄）在确认态也变 `error`（非粗体；golden T57 行 21）。
                spans.push(Span::new(
                    right_start,
                    line.trim_end().len().max(right_start + 1),
                    LineStyle::fg(palette.error),
                ));
                out.push((row, spans));
                continue;
            }
            if selected {
                // 先铺一层整行底色（分段路径下未被 span 覆盖的格子会丢行级底色），
                // 再叠 `› ` 的 accent 与右列的 dim。
                spans.push(Span::new(0, line.len(), LineStyle::bg(palette.selected_bg)));
                spans.push(Span::new(0, "› ".len(), LineStyle::fg(palette.accent)));
            }
            spans.push(Span::new(
                right_start,
                line.trim_end().len().max(right_start + 1),
                LineStyle::fg(palette.dim),
            ));
            out.push((row, spans));
        }
    }
    // `/hotkeys` 面板：表格行 ` │ Ctrl+L │ 说明` 的**键名列**是 `accent`（golden T15 第 0 行逐格）。
    if lines.iter().any(|l| l.starts_with(" ├")) {
        for (row, line) in lines.iter().enumerate() {
            if !line.starts_with(" │") {
                continue;
            }
            let Some(first) = line.find('│') else {
                continue;
            };
            let after_first = first + '│'.len_utf8();
            let Some(second_rel) = line[after_first..].find('│') else {
                continue;
            };
            let second = after_first + second_rel;
            let cell = &line[after_first..second];
            let trimmed = cell.trim();
            if trimmed.is_empty() {
                continue;
            }
            let start = after_first + (cell.len() - cell.trim_start().len());
            out.push((
                row,
                vec![Span::new(
                    start,
                    start + trimmed.len(),
                    LineStyle::fg(palette.accent),
                )],
            ));
        }
    }
    // `/session` 面板：` Session Info` / ` Messages` / ` Tokens` 这类标题行是粗体，
    // `File:`、`Total:` 这些「标签: 值」行的标签段是 `dim`（golden T04 行 4/10 逐格）。
    if lines.iter().any(|l| l.trim() == "Session Info") {
        for (row, line) in lines.iter().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.is_empty() {
                continue;
            }
            let lead = line.len() - trimmed.len();
            if let Some(colon) = trimmed.find(':') {
                out.push((
                    row,
                    vec![Span::new(
                        lead,
                        lead + colon + 1,
                        LineStyle::fg(palette.dim),
                    )],
                ));
            } else {
                out.push((
                    row,
                    vec![Span::new(lead, line.trim_end().len(), title_style)],
                ));
            }
        }
    }
    // `/model` 选中行：`→ ✓ model-name` 是 accent，其后的 `[provider] · default` 段是
    // `muted`（golden T26 行 18 逐格：`[openai-completions] · default` = 244，前面的空格
    // 保持默认色）。
    for (row, line) in lines.iter().enumerate() {
        if !line.starts_with("→ ") {
            continue;
        }
        if let Some(pos) = line.find(" [") {
            let mut spans = vec![Span::new(0, pos, LineStyle::fg(palette.accent))];
            spans.push(Span::new(
                pos + 1,
                line.trim_end().len().max(pos + 2),
                LineStyle::fg(palette.muted),
            ));
            out.push((row, spans));
        }
    }
    // `/model` 面板底部信息行（`Model Name: …`、`Model catalogs refreshed.`）在 TS 是
    // `success` 绿（143；golden T26 行 20/22 逐格）。
    for (row, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("Model Name:") || trimmed.starts_with("Model catalogs refreshed") {
            let lead = line.len() - trimmed.len();
            out.push((
                row,
                vec![Span::new(
                    lead,
                    line.trim_end().len(),
                    LineStyle::fg(palette.md_code_block),
                )],
            ));
        }
    }
    // `/tree` 列表行：`  • <type>: <摘要>` —— `• ` 是 accent，`<type>: ` 按类型着色
    // （assistant = green、user = accent），摘要保持默认（golden T61 行 10/11 逐格取样）。
    for (row, line) in lines.iter().enumerate() {
        let selected = line.starts_with("› ");
        if !selected && !line.starts_with("  • ") {
            continue;
        }
        let search_from = if selected { "› ".len() } else { 2 };
        let Some(bullet_rel) = line[search_from..].find("• ") else {
            continue;
        };
        let bullet_start = search_from + bullet_rel;
        let type_start = bullet_start + "• ".len();
        let type_end = line[type_start..].find(": ").unwrap_or(0);
        let kind = &line[type_start..type_start + type_end];
        let color = match kind {
            "assistant" => Some(palette.md_code_block),
            "user" => Some(palette.accent),
            _other => Some(palette.dim),
        };
        let Some(color) = color else { continue };
        if !selected && !matches!(kind, "assistant" | "user") {
            continue;
        }
        let cut = (type_start + type_end + 2).min(line.len());
        let mut spans = Vec::new();
        if selected {
            // 选中行：底色只铺到文字末尾（行已被补齐到整宽，尾部补位不染色）。
            spans.push(Span::new(
                0,
                line.trim_end().len(),
                LineStyle::bg(palette.selected_bg),
            ));
        }
        let prefix_start = if selected { 0 } else { 2 };
        spans.push(Span::new(
            prefix_start,
            type_start,
            LineStyle::fg(palette.accent),
        ));
        if type_end > 0 {
            spans.push(Span::new(type_start, cut, LineStyle::fg(color)));
        } else if selected {
            spans.push(Span::new(
                type_start,
                line.trim_end().len(),
                LineStyle::fg(color),
            ));
        }
        out.push((row, spans));
    }
    // `/resume` 面板的操作提示行：行首关键字（`tab scope`、`ctrl+s`）是 `dim`(241)、
    // 其余是 `muted`(244)（golden T63 行 16/17 实测）。
    for (row, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed == "Custom summarization instructions" {
            // 摘要输入面板的标题行整段 `accent`（golden T66 行 16 逐格）。
            let lead = line.len() - trimmed.len();
            out.push((
                row,
                vec![Span::new(lead, line.len(), LineStyle::fg(palette.accent))],
            ));
            continue;
        }
        if trimmed.starts_with("enter submit") {
            // 文本输入面板底部提示：按 `  ` 分段，每段 `键名` dim + 说明 muted，
            // 段间两个空格保持默认色（golden T66 行 22 逐格）。
            let lead = line.len() - trimmed.len();
            let mut spans = Vec::new();
            let mut offset = lead;
            for (index, part) in line[lead..].split("  ").enumerate() {
                if index > 0 {
                    offset += 2;
                }
                let kw_len = part.find(' ').unwrap_or(part.len());
                let keyword = &part[..kw_len];
                // 只有**键名**才是 `dim`：`tab`/`ctrl+s`/`enter` 这按键名片段；
                // `re:<pattern>`、`"phrase"` 这类是示例占位、整段 `muted`
                // （golden T63 行 16 逐格：`re:<pattern>` 与 `"phrase"` 都是 244）。
                let is_key = keyword.starts_with("ctrl+")
                    || keyword.starts_with("shift+")
                    || keyword.starts_with("alt+")
                    || keyword.starts_with("escape")
                    || matches!(keyword, "tab" | "enter" | "escape" | "space");
                if is_key {
                    spans.push(Span::new(
                        offset,
                        offset + kw_len,
                        LineStyle::fg(palette.dim),
                    ));
                    if kw_len < part.len() {
                        spans.push(Span::new(
                            offset + kw_len,
                            offset + part.len(),
                            LineStyle::fg(palette.muted),
                        ));
                    }
                } else {
                    spans.push(Span::new(
                        offset,
                        offset + part.len(),
                        LineStyle::fg(palette.muted),
                    ));
                }
                offset += part.len();
            }
            out.push((row, spans));
            continue;
        }
        if trimmed.starts_with("tab scope ·") || trimmed.starts_with("ctrl+s sort ·") {
            // 整行按 ` · ` 切段：键名 `dim`、说明与 ` · ` 分隔符 `muted`
            // （golden T62 行 17 逐格：`ctrl+s`=241、` sort · ctrl+n` 里 sort 与分隔符=244、
            // 下一个键 `ctrl+n` 又是 241）。
            let lead = line.len() - trimmed.len();
            let mut spans = Vec::new();
            let mut offset = lead;
            for (index, part) in line[lead..].split(" · ").enumerate() {
                if index > 0 {
                    spans.push(Span::new(
                        offset,
                        offset + " · ".len(),
                        LineStyle::fg(palette.muted),
                    ));
                    offset += " · ".len();
                }
                let kw_len = part.find(' ').unwrap_or(part.len());
                let keyword = &part[..kw_len];
                // 只有**键名**才是 `dim`（`tab`/`ctrl+s`/`enter` 之类）；`re:<pattern>`、
                // `"phrase"` 是示例占位、整段 `muted`（golden T63 行 16 逐格）。
                let is_key = keyword.starts_with("ctrl+")
                    || keyword.starts_with("shift+")
                    || keyword.starts_with("alt+")
                    || keyword.starts_with("escape")
                    || matches!(keyword, "tab" | "enter" | "escape" | "space");
                if is_key {
                    spans.push(Span::new(
                        offset,
                        offset + kw_len,
                        LineStyle::fg(palette.dim),
                    ));
                    if kw_len < part.len() {
                        spans.push(Span::new(
                            offset + kw_len,
                            offset + part.len(),
                            LineStyle::fg(palette.muted),
                        ));
                    }
                } else {
                    spans.push(Span::new(
                        offset,
                        offset + part.len(),
                        LineStyle::fg(palette.muted),
                    ));
                }
                offset += part.len();
            }
            out.push((row, spans));
        }
    }
    // `/settings` 面板：描述行（`  <描述文字>`，无列对齐双空格）与计数行 `  (n/m)`
    // 在 ref 里是 `dim`（`getSettingsListTheme().description` / `hint`）；面板行没有
    // 行级样式通道，这里按面板内行给出 span。
    // 首行是搜索框（`>` 或 `> <搜索词>`；T32 里输入 `http` 后首行是 `> http`）。
    // 设置面板（带搜索框首行 `>`）**或**设置子菜单面板（有 `→ ` 选中行）。
    let is_settings_panel = lines
        .first()
        .is_some_and(|l| l.trim_start().starts_with('>'))
        || (lines.iter().any(|l| l.starts_with("→ "))
            && !lines.iter().any(|l| {
                let t = l.trim_start();
                t.starts_with("Model Name:") || t.starts_with("Only showing models")
            }));
    if is_settings_panel {
        for (row, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            let is_counter = trimmed.starts_with('(')
                && trimmed.ends_with(')')
                && trimmed.contains('/')
                && !trimmed.contains(" · ");
            let is_description = line.starts_with("  ")
                && !line.trim_start().contains("  ")
                && !trimmed.starts_with('(');
            if is_counter || is_description {
                out.push((
                    row,
                    vec![Span::new(0, line.len(), LineStyle::fg(palette.dim))],
                ));
                continue;
            }
            // 行内「名字 + 若干空格 + 说明/取值」：说明段（≥2 空格之后）在 TS 是 `muted`
            // （`/settings` 的取值列、子菜单选项的说明；golden T33 行 13、T29 行 12 实测）。
            if line.starts_with("→ ") {
                // 选中行整行是 accent（由 chrome 的 `→ ` 规则着色），不能给它加分段 span
                // （分段路径会忽略行级样式）。
                continue;
            }
            let lead = line.len() - line.trim_start().len();
            if let Some(gap) = line[lead..].find("  ") {
                let after = lead + gap;
                let rest = &line[after..];
                let trimmed_rest = rest.trim_start();
                if !trimmed_rest.is_empty() {
                    let start = after + (rest.len() - trimmed_rest.len());
                    out.push((
                        row,
                        vec![Span::new(start, line.len(), LineStyle::fg(palette.muted))],
                    ));
                }
            }
        }
    }
    for (row, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if !(trimmed.starts_with("Resume Session") || trimmed.starts_with("Rename Session")) {
            continue;
        }
        let lead = line.len() - trimmed.len();
        let title_len = trimmed
            .find(['○', '◉'])
            .map_or(trimmed.trim_end().len(), |at| {
                trimmed[..at].trim_end().len()
            });
        let title_end = lead + title_len;
        let mut spans = vec![Span::new(0, title_end.min(line.len()), title_style)];
        if let Some(at) = line.find(['○', '◉']) {
            // 右侧状态按 `"  "` 分段，每段单独上色（段间空格保持默认）：
            // - `Name: All` / `Sort: Threaded` 这类 `label: value`：label `muted`、value `accent`；
            // - `○ Current Folder | ◉ All`：`◉` 那项 `accent`、其余 `muted`。
            // （T67 golden 逐格：c75/c76 段间空格 `fg=null`、c77..c82 `Name: ` muted、c83 起 `All` accent。）
            let right = &line[at..];
            let mut offset = 0usize;
            for part in right.split("  ") {
                let seg_start = at + offset;
                let seg_end = seg_start + part.len();
                if !part.is_empty() {
                    if let Some(colon) = part.find(": ") {
                        let value_start = seg_start + colon + 2;
                        spans.push(Span::new(
                            seg_start,
                            value_start,
                            LineStyle::fg(palette.muted),
                        ));
                        spans.push(Span::new(
                            value_start,
                            seg_end,
                            LineStyle::fg(palette.accent),
                        ));
                    } else if let Some(pos) = part.find('◉') {
                        let end = part[pos..].find(" |").map_or(part.len(), |bar| pos + bar);
                        spans.push(Span::new(
                            seg_start,
                            seg_start + pos,
                            LineStyle::fg(palette.muted),
                        ));
                        spans.push(Span::new(
                            seg_start + pos,
                            seg_start + end,
                            LineStyle::fg(palette.accent),
                        ));
                        if seg_start + end < seg_end {
                            spans.push(Span::new(
                                seg_start + end,
                                seg_end,
                                LineStyle::fg(palette.muted),
                            ));
                        }
                    } else {
                        spans.push(Span::new(seg_start, seg_end, LineStyle::fg(palette.muted)));
                    }
                }
                offset += part.len() + 2;
            }
        }
        out.push((row, spans));
    }
    out
}

/// 打开 BelowEditor 面板；若能算出分段就带分段打开。
fn open_below_editor_panel(
    state: &mut pi_tui::TuiState,
    lines: Vec<String>,
    palette: &pi_tui::theme::Palette,
) {
    open_below_editor_panel_named(state, lines, palette, &[]);
}

/// 同 [`open_below_editor_panel`]，额外给「已命名会话」的行上 `warning` 色。
fn open_below_editor_panel_named(
    state: &mut pi_tui::TuiState,
    lines: Vec<String>,
    palette: &pi_tui::theme::Palette,
    named_rows: &[usize],
) {
    use pi_tui::style::{LineStyle as PanelLineStyle, Span as PanelSpan};
    let mut spans = panel_spans_for(&lines, palette);
    for row in named_rows {
        if let Some(line) = lines.get(*row) {
            let lead = line.len() - line.trim_start().len();
            // 只染名字/摘要本身：列之间是 ≥2 空格的对齐填充，右侧还有 `right` 列
            // （计数 + 年龄），那些格子保持默认（golden T67 行 22 逐格）。
            let tail = &line[lead..];
            let end = lead + tail.find("  ").unwrap_or(tail.trim_end().len());
            if end > lead {
                // 同一行可能已由 `panel_spans_for` 生成其它分段（右列 dim 等）——必须
                // **合并**进同一项：渲染层按行号赋值，两个同号项会后者覆盖前者。
                let named_span = PanelSpan::new(lead, end, PanelLineStyle::fg(palette.warning));
                match spans.iter_mut().find(|(r, _)| r == row) {
                    Some((_, existing)) => existing.insert(0, named_span),
                    None => spans.push((*row, vec![named_span])),
                }
            }
        }
    }
    // `/settings` 搜索框（首行以 `>` 开头）：软件光标画在 `> ` 之后，位置随搜索词长度
    // 变化（golden T29 行 10：空搜索时反显格在 c2；T32 `> http` 时在 c6）。
    let mut cursor = lines.iter().enumerate().find_map(|(row, line)| {
        if line.starts_with('>') {
            let suffix_len = line
                .strip_prefix("> ")
                .map_or(0, |rest| rest.chars().count());
            Some((row, 2 + suffix_len))
        } else {
            None
        }
    });
    if cursor.is_none()
        && lines
            .iter()
            .any(|line| line.trim() == "Custom summarization instructions")
    {
        // 文本输入提示面板：输入行是**面板内第一条整宽边框之后**的那一行（golden T66 行 19
        // 的 c0 反显；面板自带上下边框，不能按「最后一行」算）。
        cursor = lines
            .iter()
            .position(|line| line.trim_start().starts_with('─'))
            .map(|border| (border + 1, 0));
    }
    if spans.is_empty() {
        state.open_panel(pi_tui::PanelPlacement::BelowEditor, lines);
    } else {
        state.open_panel_with_spans(pi_tui::PanelPlacement::BelowEditor, lines, spans);
    }
    state.set_panel_cursor(cursor);
}

/// 面板自身的「带特殊着色行」查询：`/resume` 会给出已命名会话的行号。
trait NamedPanelLines {
    fn panel_lines(&self, cols: usize) -> Vec<String>;
    fn named_rows(&self) -> Vec<usize> {
        Vec::new()
    }
}

impl NamedPanelLines for crate::settings_selector::ResumeSelector {
    fn panel_lines(&self, cols: usize) -> Vec<String> {
        self.lines(cols)
    }
    fn named_rows(&self) -> Vec<usize> {
        self.named_lines()
    }
}

impl NamedPanelLines for crate::settings_selector::TreeSelector {
    fn panel_lines(&self, cols: usize) -> Vec<String> {
        pad_tree_selected(self.lines(cols), cols)
    }
}

/// 打开 `/resume` 面板：顺带把「已命名会话」的行号交给渲染层上 `warning` 色。
fn open_resume_panel<T: NamedPanelLines>(
    state: &mut pi_tui::TuiState,
    sel: &T,
    cols: usize,
    palette: &pi_tui::theme::Palette,
) {
    let lines = sel.panel_lines(cols);
    let named = sel.named_rows();
    open_below_editor_panel_named(state, lines, palette, &named);
}

#[expect(dead_code, reason = "旧版 /resume 面板保留供对照，当前生产路径无调用")]
fn open_resume_panel_old(
    state: &mut pi_tui::TuiState,
    sel: &crate::settings_selector::ResumeSelector,
    cols: usize,
    palette: &pi_tui::theme::Palette,
) {
    let lines = sel.lines(cols);
    let named = sel.named_lines();
    open_below_editor_panel_named(state, lines, palette, &named);
}

/// 把 `/tree` 的**选中行**补齐到整宽：底色 span 只铺到文字末尾，尾部补位保持无底色
/// （TS 的 `selectedBg` 只覆盖文字，golden T58 行 22 逐格）。在渲染入口处理而不是在
/// `TreeSelector::lines()` 里，避免改动选择器自身的行输出（有既有单测断言）。
fn pad_tree_selected(lines: Vec<String>, cols: usize) -> Vec<String> {
    lines
        .into_iter()
        .map(|mut line| {
            if line.starts_with("› ") && line.contains("• ") {
                let width = pi_tui::display_width(&line);
                if width < cols {
                    line.push_str(&" ".repeat(cols - width));
                }
            }
            line
        })
        .collect()
}

fn login_provider_items(
    providers: &[String],
    auth_type: crate::login_options::AuthType,
) -> Vec<LoginItem> {
    crate::login_options::login_options(providers)
        .into_iter()
        .filter(|option| option.auth_type == auth_type)
        .map(|option| LoginItem {
            label: format!("{} ({})", option.name, option.auth_type.as_str()),
            id: Some(option.id),
            auth_type: option.auth_type,
        })
        .collect()
}

/// 登录成功后重建 agent 部件的回调（无模型启动时 `parts` 为 None，登录后要用新凭据建出来）。
pub type RebuildParts = Box<dyn Fn() -> Option<(std::sync::Arc<AgentParts>, String)> + Send + Sync>;

/// F38/K4：扩展 UI 的状态摘要（用量/模型/思考档/主题/展开态/错误态）。
///
/// 摘要改变 ⇒ 重跑扩展的 `render(width)`；相同则命中 runner 侧缓存，不重复渲染。
fn ext_ui_digest(state: &pi_tui::TuiState) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    state.status.hash(&mut hasher);
    state.model.hash(&mut hasher);
    state.model_provider.hash(&mut hasher);
    state.thinking_level.hash(&mut hasher);
    state.theme_name.hash(&mut hasher);
    state.tools_expanded.hash(&mut hasher);
    state.usage_input.hash(&mut hasher);
    state.usage_output.hash(&mut hasher);
    state.usage_cache_read.hash(&mut hasher);
    state.usage_cache_write.hash(&mut hasher);
    state.retrying.hash(&mut hasher);
    state.extension_issues.hash(&mut hasher);
    state.extension_status.hash(&mut hasher);
    // 会话内容（回合推进/工具结果/助手文本）也要算进摘要：ref 是**每帧**调 `render(width)`，
    // 扩展常在 render 里读自增计数（`turn_end` 等），只按用量/模型做键会让它停在旧值。
    state.transcript.len().hash(&mut hasher);
    state.working.hash(&mut hasher);
    if let Some(last) = state.transcript.last() {
        std::mem::discriminant(last).hash(&mut hasher);
        format!("{last:?}").len().hash(&mut hasher);
    }
    hasher.finish()
}

pub fn run(
    mut state: TuiState,
    mut parts: Option<std::sync::Arc<AgentParts>>,
    rebuild: Option<RebuildParts>,
    ui_events: Option<std::sync::mpsc::Receiver<TuiEvent>>,
    ui_asks: Option<std::sync::mpsc::Receiver<pi_ext_host::UiAsk>>,
    fullscreen: bool,
) -> std::io::Result<i32> {
    install_panic_hook();
    // fullscreen 视口状态（滚动位置 / 搜索 / 复制提示）。
    let mut alt = pi_tui::alt_screen::AltScreen::default();
    sync_fullscreen_settings(&mut alt, &state);
    // 滚动条拖动状态：`active` = 正在拖，`grab` = 按下时指针相对滑块顶部的偏移。
    let mut scrollbar_drag = ScrollbarDrag::default();
    // 按下时命中的 OSC 8 链接（ref `pressedUrl`）：抬起且未拖动时打开它。
    let mut pressed_url: Option<String> = None;
    // 启动后要自动发出的提示词队列（ref `initialMessage` + `initialMessages`）。
    let mut auto_prompts: std::collections::VecDeque<(String, Vec<(String, String)>)> =
        std::collections::VecDeque::new();
    if let Some(parts) = parts.as_ref() {
        if let Some(prompt) = parts.initial_prompt.clone() {
            if !prompt.trim().is_empty() {
                auto_prompts.push_back((prompt, parts.initial_images.clone()));
            }
        }
        for prompt in &parts.queued_prompts {
            if !prompt.trim().is_empty() {
                auto_prompts.push_back((prompt.clone(), Vec::new()));
            }
        }
    }
    // 待随下一次 Submit 一起发出的图片（`@file` 附件）。
    let mut pending_images: Vec<(String, String)> = Vec::new();
    // ref `_overflowRecoveryAttempted`（`agent-session.ts:355`）：**同一回合只做一次**溢出恢复，
    // 用户提交新消息时复位（ref 在 `message_start`(user) 里复位，`:898`）。
    // 跨线程共享：回合后的压缩判断跑在 spawn 出来的线程里，主循环负责复位。
    let overflow_attempted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // 映射层要据此把 `tui.altScreen.*` 的键**先**拦截（ref 的 alt-screen 输入监听器
    // 全局消费它们，不进焦点组件）。
    crate::ext_tools::set_fullscreen(fullscreen);
    // `settings.retry`（ref `getRetrySettings()`）：启用开关 / 次数 / 退避基数 / 上限。
    // 单独读一次：`state` 归 pi-tui，不认识 pi-cli 的 settings 类型。
    let retry_settings = std::fs::read_to_string(state.agent_dir.join("settings.json"))
        .ok()
        .and_then(|text| crate::settings::parse(&text).ok())
        .map(|settings| settings.retry_settings())
        .unwrap_or_default();
    // 图片显示开关（`settings.terminal.showImages`，ref `settings-manager.ts:1205-1207` 默认 true）。
    {
        let settings = std::fs::read_to_string(state.agent_dir.join("settings.json"))
            .ok()
            .and_then(|text| crate::settings::parse(&text).ok());
        state.show_images = settings
            .as_ref()
            .and_then(|settings| settings.terminal.as_ref())
            .and_then(|terminal| terminal.show_images)
            .unwrap_or(true);
        // 内联图片宽度（`settings.terminal.imageWidthCells`，ref `settings-manager.ts:1219-1231`
        // 的 `getImageWidthCells`，默认 60；`Math.max(1, floor(w))`）。
        state.image_width_cells = settings
            .as_ref()
            .and_then(|settings| settings.terminal.as_ref())
            .and_then(|terminal| terminal.image_width_cells)
            .map_or(60, |width| width.max(1));

        // 能力覆盖（ref `settings-manager.ts:1190-1203` 的 `detectCapabilities` 入参）：
        // `terminal.images` 可为 `kitty` / `iterm2` / `auto` / `false`。
        if let Some(terminal) = settings
            .as_ref()
            .and_then(|settings| settings.terminal.as_ref())
        {
            let images = terminal.images_override().map(|mode| {
                mode.map(|mode| {
                    if mode == "iterm2" {
                        pi_tui::image::ImageProtocol::Iterm2
                    } else {
                        pi_tui::image::ImageProtocol::Kitty
                    }
                })
            });
            let hyperlinks = terminal.hyperlinks;
            let true_color = terminal.true_color;
            pi_tui::image::set_capability_overrides(images, hyperlinks, true_color);
        }
        // 进入历史前的图片归一化开关（ref `settings-manager.ts:1306-1308` 默认 true）。
        let auto_resize = settings
            .as_ref()
            .and_then(|settings| settings.images.as_ref())
            .and_then(|images| images.auto_resize)
            .unwrap_or(true);
        pi_core::image_process::set_auto_resize(auto_resize);
    }
    // 最终答案标记（`pi-ai-summary` 的 `piAiSummary.finalAnswerMarker`；默认 `off`）。
    state.fullscreen = fullscreen;
    state.answer_marker = std::fs::read_to_string(state.agent_dir.join("settings.json"))
        .ok()
        .and_then(|text| crate::settings::parse(&text).ok())
        .and_then(|settings| settings.pi_ai_summary)
        .map_or(pi_tui::AnswerMarker::Off, |summary| {
            pi_tui::AnswerMarker::parse(summary.final_answer_marker.as_deref())
        });
    // **`session_start` 在后台线程派发**（F279）。
    //
    // 背景：`append_system_message` 末尾本会 `flush_pending_session_start()`，而 TUI 的
    // 装配（建 writer + 写 system）发生在进入主循环**之前** ⇒ 扩展在
    // `session_start` 里调 `ctx.newSession()` / `ctx.fork()` / `ctx.navigateTree()` 时，
    // 它们经 `host.action.call` **同步等回执**，而回执由主循环发出、主循环还没开始
    // ⇒ 扩展等到超时（实测 `fork: no interactive UI in this mode`）。
    //
    // 不能在本函数开头直接 flush：那仍然跑在主循环之前。放到独立线程里派发，
    // 让本线程立刻进入事件循环去处理它投递过来的会话动作。
    // 派发完成后置位：**用户发起**的会话切换（`/new`）必须排在它之后，否则会出现
    // "新会话的 `session_start{reason:"new"}` 先于启动的 startup 事件"这种顺序倒置
    // （`p9_f28_session_id` 在满载时因此只捕获到 1 个 session_start）。
    // 注意**不能**给扩展发起的会话动作加这个等待：它们可能就在 startup 的处理器里
    // 同步调用，等待即自等（实测会挂到超时）。
    let startup_flush_done =
        std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    {
        let done = std::sync::Arc::clone(&startup_flush_done);
        let _ = std::thread::Builder::new()
            .name("pi-session-start".to_string())
            .spawn(move || {
                crate::ext_tools::flush_pending_session_start_now();
                if let Ok(mut flag) = done.0.lock() {
                    *flag = true;
                    done.1.notify_all();
                }
            });
    }
    // 项目信任警告作为**会话区首条内容**（ref `interactive-mode.ts:4070-4094`：
    // 它加在 `chatContainer` 的第一个子节点位置，且有其它内容时先补一个空行）。
    //
    // 放在这里而不是渲染层特判：它是一次性内容，进入转录后随会话区滚动、
    // 不再重复计算；渲染层只需按 `Warning` 的样式上色。
    // F63/K：`settings.json` 的加载期诊断（F63/D 的校验 + 解析失败）作为**会话区**
    // 的 warning 行呈现，与 ref `interactive-mode.ts:1129-1137` 的 `showWarning`
    // （`startupDiagnostics`）同一位置。
    //
    // 为什么不能写 stderr：inline 模式下 stderr 直接画在首行、把启动屏挤下去
    // （实测警告占据了 TUI 第一行）。
    if let Ok(mut pending) = crate::settings::pending_diagnostics().lock() {
        let messages: Vec<String> = pending.drain(..).collect();
        for (offset, message) in messages.into_iter().enumerate() {
            state
                .transcript
                .insert(offset, pi_tui::TranscriptItem::Warning(message));
        }
    }
    if state.project_trust_warning {
        let already = state
            .transcript
            .iter()
            .any(|item| matches!(item, pi_tui::TranscriptItem::Warning(_)));
        if !already {
            state.transcript.insert(
                0,
                pi_tui::TranscriptItem::Warning(
                    "This project is not trusted. Project .pi resources and packages are ignored. Use /trust to save a trust decision, then restart pi."
                        .to_string(),
                ),
            );
        }
    }
    let sig_flag = Arc::new(AtomicBool::new(false));
    watch_signals(Arc::clone(&sig_flag));

    // 输入读取：crossterm `event::read` 的**独立线程 + mpsc**（W0(a) 的 A/B 对照结论：
    // B 在 T02/T03、UTF-8 多字节、方向键四类用例下均正常 ⇒ 采用 B；此前'crossterm 收不到输入'
    // 的结论是 helper 写块被吞掉造成的假象，已在 notes/decisions.md 记更正）。
    // 键位表（`<agent_dir>/keybindings.json` + 默认值）。**启动时读一次**；
    // `/reload` 会重新读（ref `handleReloadCommand` 的 `keybindings.reload()`）。
    //
    // 读失败只打警告并回落默认值：配置写坏不该让整个 TUI 起不来
    // （ref `loadRawConfig` 解析失败同样返回 `undefined` ⇒ 全默认）。
    //
    // 用 `Arc<Mutex<…>>` 共享给**输入线程**（它负责把字节翻译成 `TuiEvent`）；
    // `/reload` 在主线程替换内容，输入线程下一次按键就读到新表。
    let keymap = std::sync::Arc::new(std::sync::Mutex::new(
        match pi_tui::keybindings::load(&state.agent_dir) {
            Ok(keymap) => keymap,
            Err(message) => {
                crate::tui_notices::warn(format!("Warning: {message}（使用默认键位）"));
                pi_tui::keybindings::Keymap::defaults()
            }
        },
    ));
    // 渲染层也要能读到（`/hotkeys` 面板按生效键位生成）。
    if let Ok(guard) = keymap.lock() {
        state.keymap = guard.clone();
    }
    let (tx, rx) = std::sync::mpsc::channel::<TuiEvent>();
    // 跨 Submit 存活的消息历史：第二轮请求体因此天然包含第一轮的 user+assistant（T08 的重点）。
    // 回合串行化状态（P7-7f/perf）：`busy` = 有回合在跑；`queued_inputs` = 等待提交的输入。
    let mut busy = false;
    // 每次新回合递增；TuiEventSink 携带它，主循环据此丢弃旧回合迟到的 Working(false)。
    let mut run_epoch: u64 = 0;
    // 排队消息自动提交时暂存的草稿与图片，提交动作完成后恢复。
    let mut queued_draft_restore: Option<EditorDraftRestore> = None;
    let mut queued_draft_images_restore: Option<Vec<(String, String)>> = None;
    let mut queued_submit_pending = false;
    // `/login` 无参面板状态：(候选项, 选中下标)
    let mut login_panel: Option<(Vec<LoginItem>, usize)> = None;
    let mut queued_inputs: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    // `--continue` 时把历史消息灌进 `history`，并把可显示的部分放进 transcript
    // （否则续写的会话在 TUI 里是空屏、`/tree` 也看不到历史）。
    // 思考档位集合（ref `ai/src/models.ts:924-933`）：非推理模型只有 `off`，
    // 推理模型是 `EXTENDED_THINKING_LEVELS`（`off/minimal/low/medium/high/xhigh/max`）。
    // 状态区右侧与初始状态行：ref `footer.ts:170-171` 取**已解析模型**的 id、`:193-200` 在可用
    // provider 多于 1 个时加 `(provider)` 前缀、`:151-158` 的初始上下文百分比按该模型的
    // `contextWindow` 算。此前右侧取 settings 的 `defaultModel`、状态行写死 `0.0%/128k`
    // （真机实测 200k 模型启动时显示 `0.0%/128k (auto)`，与 ref 差 72k）。
    if let Some(parts_ref) = parts.as_ref() {
        if let Ok(current) = parts_ref.model_state.lock() {
            state.model = current.model_id.clone();
            state.model_provider = current.provider_name.clone();
        }
        // `ctx.model` 必须是 **Model 对象**（ref `types.ts:327`）：扩展读 `.id/.provider/.reasoning`。
        crate::ext_tools::set_ctx_model_object(
            &state.model,
            &state.model_provider,
            parts_ref.supports_thinking,
            context_window_of(parts_ref),
        );
        // 优先用"models.json 里配了模型的 provider 数"（与 ref 的 getAvailableProviderCount 同口径）；
        // 没有该信息时退回 scoped 列表里的 provider 去重数。
        state.login_providers = parts_ref.login_providers.clone();
        state.available_provider_count = if parts_ref.provider_names.is_empty() {
            let mut providers: Vec<&str> = parts_ref
                .available_models
                .iter()
                .map(|choice| choice.provider.as_str())
                .collect();
            providers.sort_unstable();
            providers.dedup();
            providers.len()
        } else {
            parts_ref.provider_names.len()
        };
        state.status = format!(
            "0.0%/{} (auto)",
            pi_tui::format_tokens(context_window_of(parts_ref))
        );
        // 可用 provider 数要同步给扩展（页脚右侧决定是否加 `(provider)` 前缀）。
        crate::ext_tools::set_ctx_available_providers(state.available_provider_count);
    }
    if let Some(parts_ref) = parts.as_ref() {
        // ref `interactive-mode.ts:905-916`：启动屏的 `Model scope:` 行来自 scopedModels。
        state.model_scope = if parts_ref.scoped_models_configured {
            parts_ref
                .available_models
                .iter()
                .map(|choice| choice.id.clone())
                .collect()
        } else {
            Vec::new()
        };
        // 非推理模型：ref 不显示档位（`footer.ts:206-211`），因此这里**不改**
        // `state.thinking_level`（保持 `TuiState` 的初值），也不能被当成"off 档"。
        if !parts_ref.supports_thinking {
            crate::stages::trace_thinking(
                "not_reasoning",
                None,
                "off",
                &format!(
                    "supports_thinking=false provider={} model={}",
                    parts_ref
                        .model_state
                        .lock()
                        .map(|s| s.provider_name.clone())
                        .unwrap_or_default(),
                    parts_ref
                        .model_state
                        .lock()
                        .map(|s| s.model_id.clone())
                        .unwrap_or_default()
                ),
            );
        }
        if parts_ref.supports_thinking {
            // ref `ai/src/models.ts:924-931`：`xhigh`/`max` **只有在模型声明了
            // `thinkingLevelMap` 对应项时才出现**；没有映射表的推理模型只有这五档。
            state.available_thinking_levels = ["off", "minimal", "low", "medium", "high"]
                .iter()
                .map(|level| (*level).to_string())
                .collect();
            // ref `sdk.ts:251-254` `clampThinkingLevel(model, level)`：模型能力之外的
            // 档位夹到**支持的最高档**（如模型只到 `medium` 时 `high` → `medium`）。
            let requested = parts_ref
                .initial_thinking_level
                .clone()
                .unwrap_or_else(|| "medium".to_string());
            let clamped = clamp_thinking_level(&state.available_thinking_levels, &requested);
            // F56/G2-3：解析完成点也记一行（`requested` → `clamped` 若被夹）。
            crate::stages::trace_thinking(
                "tui_clamp",
                Some(requested.as_str()),
                &clamped,
                &format!(
                    "supports_thinking={} available={}",
                    parts_ref.supports_thinking,
                    state.available_thinking_levels.join(",")
                ),
            );
            state.thinking_level = clamped;
            // 初始思考档位同步给扩展（页脚右侧 `… • <level>`，ref `footer.ts:184-190`）。
            crate::ext_tools::update_ctx_model(None, Some(state.thinking_level.as_str()));
        }
    }
    // 启动告警画在帧最顶部（`Model scope:` 之前），不再塞进转录区 —— ref 里它们是
    // 框架之上的 `console.log`（T80 golden 首行就是 `Warning: No models match …`）。
    //
    // **`parts` 为 `None` 时保留 `state` 已有的值**：无模型路径（`build_provider`
    // 失败）会提前 `return Ok(None)`，那条路把诊断写进了 `state.startup_warnings`；
    // 此前这里无条件覆盖成空数组，把那些告警整个抹掉——实测 `auth.json` 写坏时
    // 屏幕上只剩一句 "没有可用的 API key"，文件格式错一个字都看不到。
    if let Some(parts) = parts.as_ref() {
        state.startup_warnings = parts.startup_warnings.clone();
    }
    // **无 `AgentParts` 时（无模型路径）也要把启动期配置诊断补上**：
    // `build_tui_agent_parts` 有多条提前 `return Ok(None)` 的分支
    // （resolve 失败 / build_provider 失败），谁先命中取决于配置坏在哪一步，
    // 在每个分支里各搬一次既啰嗦又容易漏。统一在这里兜底——`parts` 为 `None`
    // 就说明那条路没搬。
    if parts.is_none() {
        if let Ok(mut list) = crate::settings::startup_config_diagnostics().lock() {
            state.startup_warnings.extend(list.drain(..));
        }
    }
    // F496：ref `interactive-mode.ts:899-916` + golden T80/T80-light 的启动顺序：
    // `Warning:` 与 `Model scope:` 是在 `ui.start()` 之前直接 `console.log` 的普通行，
    // 打印在终端启动序列/首帧**之前**（首屏先看到模型信息，而不是先看到空编辑器框）。
    {
        let theme = pi_tui::theme::resolve(&state.theme_name);
        let palette = pi_tui::theme::Palette::of(&theme);
        let dim = pi_tui::style::rgb_to_256(palette.dim.0, palette.dim.1, palette.dim.2);
        let muted = pi_tui::style::rgb_to_256(palette.muted.0, palette.muted.1, palette.muted.2);
        let mut out = std::io::stdout();
        for warning in &state.startup_warnings {
            let text = format!("Warning: {warning}").replace('\t', "    ");
            let _ = writeln!(out, "\x1b[33m{text}\x1b[39m");
        }
        if !state.model_scope.is_empty() && !state.quiet_startup {
            let text = format!("Model scope: {}", state.model_scope.join(", "));
            let _ = writeln!(
                out,
                "\x1b[38;5;{dim}m{text}\x1b[38;5;{muted}m (Ctrl+P to cycle)\x1b[39m\x1b[39m"
            );
        }
        let _ = out.flush();
    }
    // 这两类内容已经以 console 行写到 TUI 帧上方；从 state 清掉，避免后续整帧重绘时
    // 在画面内重复打印一次（ref 的 TUI 组件树不含这两行）。
    state.startup_warnings.clear();
    state.model_scope.clear();
    let mut guard = TerminalGuard::new()?;
    // fullscreen：进备用屏幕并关自动折行（ref `tui-alt-screen.ts:61-64` 的
    // `~1049h` + `~7l`）。退出时在收尾处写对应的复原序列。
    // 终端支持图片时查询单元格像素尺寸（ref `tui.ts:922-930` 的 `queryCellSize`：
    // 只在 `capabilities.images` 为真时发 `CSI 16 t`，应答 `CSI 6;h;w t` 由输入线程处理）。
    if pi_tui::image::images_protocol().is_some() {
        let mut out = std::io::stdout();
        let _ = out.write_all("\x1b[16t".as_bytes());
        let _ = out.flush();
    }
    if fullscreen {
        let mut out = std::io::stdout();
        let _ = out.write_all(pi_tui::alt_screen::enter_bytes().as_bytes());
        let _ = out.write_all("\u{1b}[2J\u{1b}[H".as_bytes());
        let _ = out.flush();
    }
    let mut cols = terminal::size().map(|(c, _)| c as usize).unwrap_or(80);
    // 把初始宽度告诉扩展宿主：页脚/组件按 `render(width)` 排版（ref `footer.ts`）。
    crate::ext_tools::update_ctx_width(cols);
    let mut rows = terminal::size().map(|(_, r)| r as usize).unwrap_or(24);
    // R2 需要上一帧的屏幕行；R1 忽略它。resize 时必须清空（下一帧整屏重画）。
    let mut previous: Vec<String> = Vec::new();
    // P7-6n/W2：`r3` 的差分状态（R1/R2 不使用）。
    let mut diff_state = pi_tui::diff::DiffState::new();
    // ref `settings-manager.ts:1235-1241`：`terminal.clearOnShrink` 优先，
    // 其次环境变量 `PI_CLEAR_ON_SHRINK === "1"`，默认 false。
    // pi-rs 默认额外打开 `pin_bottom_on_shrink`：内容缩短但仍有满屏历史时，
    // 在可见视口内逐行重画并把视口钉到底部（不作 2J/3J 清屏、不清 scrollback），
    // 避免 footer 上移留白再被后续新行滚回底部（真机"最下方跳跃"；显式 false/0 可退回上游行为）。
    let configured_clear_on_shrink = std::fs::read_to_string(state.agent_dir.join("settings.json"))
        .ok()
        .and_then(|text| crate::settings::parse(&text).ok())
        .and_then(|settings| settings.terminal.and_then(|t| t.clear_on_shrink));
    let clear_on_shrink_env = std::env::var("PI_CLEAR_ON_SHRINK").ok();
    let (clear_on_shrink, pin_bottom_on_shrink) =
        resolve_clear_on_shrink_policy(configured_clear_on_shrink, clear_on_shrink_env.as_deref());
    diff_state.clear_on_shrink = clear_on_shrink;
    diff_state.pin_bottom_on_shrink = pin_bottom_on_shrink;
    // P7-6an/U：`showHardwareCursor`（ref `tui.ts:478` 默认 false，由 settings.json 传入，
    // `cli/startup-ui.ts:89`）。开启后 r3 每帧写 `\x1b[?25h` 显示硬件光标。
    // ref `core/settings-manager.ts:1369-1370`：
    //   `this.settings.showHardwareCursor ?? process.env.PI_HARDWARE_CURSOR === "1"`
    // ⇒ settings 优先、环境变量兜底、缺省 false（`tui.ts:478`）。此前这里只在
    // `PI_CODING_AGENT_DIR` 显式设置时才读 settings，默认配置目录下永远拿不到开关。
    let settings_show_hardware_cursor = parts
        .as_ref()
        .and_then(|parts| std::fs::read_to_string(parts.agent_dir.join("settings.json")).ok())
        .and_then(|text| serde_json::from_str::<crate::settings::Settings>(&text).ok())
        .and_then(|settings| settings.show_hardware_cursor);
    diff_state.show_hardware_cursor = resolve_show_hardware_cursor(
        settings_show_hardware_cursor,
        std::env::var("PI_HARDWARE_CURSOR").ok().as_deref(),
    );
    // P7-6am/P'：跨帧复用条目渲染缓存（宽度变化由缓存内部自动失效）。
    let mut render_cache = pi_tui::RenderCache::new();
    // F497：不再在 transcript/扩展就绪前同步画“编辑器+页脚”早帧。
    // ref 正常启动的 JS 事件循环在首个渲染定时器前完成 `renderInitialMessages()`，用户先看到
    // `Model scope:` 控制台模型信息，随后才是完整首帧；F493 的同步早帧在实际大 session 启动时
    // 会停留成空编辑器框架（T80 dark golden 的该帧是定时器竞态产物）。首个完整帧在下方装入
    // transcript/扩展状态后由主循环绘制。
    // F58/E1：**借用**而不是 `clone()`。`initial_messages` 是 6.4 万条会话的全量 `Vec<Message>`，
    // 克隆一次的代价与"再解析一遍"同阶（600 万次 Rc/Box 分配）。
    // ref 侧 `renderInitialMessages()`（`interactive-mode.ts:4056-4062`）直接用
    // `this.sessionManager.buildContextEntries()` 的引用，不复制消息。
    // 预测：省掉这次 clone 后 `tui_enter → transcript_built` 应明显下降。
    let initial: &[pi_ai::message::Message] = parts
        .as_ref()
        .map(|parts| parts.initial_messages.as_slice())
        .unwrap_or(&[]);
    crate::stages::mark("tui_enter");
    if !initial.is_empty() {
        // F59/E3b：细分 `transcript_from_messages` —— 它在循环里对**每个**工具调用/结果
        // 同步发一次扩展 RPC（`render_tool_block`），大会话 30307 个 toolCall 时可能是主体。
        crate::stages::mark("transcript_from_messages_begin");
        let mut items = transcript_from_messages(initial);
        crate::stages::mark("transcript_from_messages_done");
        crate::stages::mark("transcript_built");
        // F51/Z0：**非内置工具**的渲染器来自扩展（ref 恢复时用的是
        // `getRegisteredToolDefinition(name)`，里面带着扩展注册的 `renderCall`/
        // `renderResult`）。内置工具（bash/edit/read/write/ls/grep/find）由 pi-tui 原生渲染，
        // 不在这里请求 —— 否则大会话会对成千上万条内置工具行各发一次 RPC。
        // `transcript_from_messages` 里已经请求过一次；那时宿主可能还没就绪，
        // 这里再补一次（幂等：只补仍为空的行）。
        crate::stages::mark("transcript_before_ext_renderers");
        fill_extension_renderers(&mut items);
        crate::stages::mark("transcript_renderers_filled");
        state.transcript.extend(items);
        // 恢复会话时**把用户消息灌进编辑器历史**（↑/↓ 才能翻到之前的输入）。
        // 此前完全没做：`-c` 之后 ↑ 只能翻到本次进程里输入过的内容。
        seed_input_history(&mut state.history, initial);
    }
    // ref `interactive-mode.ts:4064-4070`：`renderInitialMessages()` 之后，如果会话里
    // 有 `compaction` 条目就补一行 `Session compacted N times`（单数 `1 time`）。
    // 它走 `showStatus`（`Spacer(1)` + `Text(msg, 1, 0)` + dim），因此是**状态行**而不是
    // 转录块；此前 pi-rs 完全没有这一行（G2/B，真实 26 次压缩的会话上 TS 有、我们没有）。
    if let Some(count) = parts.as_ref().map(|parts| parts.compaction_count) {
        if count > 0 {
            let times = if count == 1 {
                "1 time".to_string()
            } else {
                format!("{count} times")
            };
            state
                .transcript
                .push(pi_tui::TranscriptItem::Status(format!(
                    "Session compacted {times}"
                )));
        }
    }
    // `-c` 续写：footer 的用量/费用要**接着会话累计**（T61 golden：`↑200 ↓40 $0.000`）。
    // F44/S2：恢复路径改用**带缓存字段**的累加器（此前用 `settings_selector::session_usage`，
    // 它只有 input/output/cost ⇒ `-c` 后底栏缺 `R`/`W`/`CH`）。
    let resumed_usage = parts.as_ref().and_then(|parts| {
        // 优先用已解析的 entries（零重读）；老调用方只给了路径时退回按路径读。
        if let Some(entries) = parts.resumed_entries.as_deref() {
            return Some(crate::session_writer::session_usage_totals_of(entries));
        }
        let path = parts.resumed_path.as_ref()?;
        Some(crate::session_writer::session_usage_totals(path))
    });
    // 最近一条 assistant 的 `calculateContextTokens(usage)`（含 cache；**不是**历史累加）。
    let last_assistant_input = initial
        .iter()
        .rev()
        .find_map(|message| match message {
            pi_ai::message::Message::Assistant(assistant) => {
                // 同 `compaction.ts:170-183`：中止/失败或 usage 为 0 的不算。
                let usable = !matches!(
                    assistant.stop_reason,
                    pi_ai::StopReason::Aborted | pi_ai::StopReason::Error
                );
                let tokens = pi_ai::calculate_context_tokens(&assistant.usage);
                (usable && tokens > 0).then_some(tokens)
            }
            other => {
                let _ = other;
                None
            }
        })
        .unwrap_or(0);
    // `history` 需要**拥有**一份（agent run 的上下文要在它上面追加），
    // 所以这里克隆**一次**即可；上面渲染路径是借用，不再额外复制。
    let history: std::sync::Arc<std::sync::Mutex<Vec<pi_ai::message::Message>>> =
        std::sync::Arc::new(std::sync::Mutex::new(initial.to_vec()));
    // OSC 11 的背景色应答如何影响主题（ref `theme.ts:693-706`）：
    // - `theme` 是 `"<light>/<dark>"` ⇒ 二选一；
    // - `theme` **未设置** ⇒ 按背景色直接判 `"light"`/`"dark"`（这一步此前没做，
    //   未设置时恒用默认 dark，与 ref 的"自动贴合终端"不符）；
    // - 其它（显式主题名）⇒ 不受影响。
    // Windows 走 crossterm 输入路径，没有 OSC 11 应答，这段不参与编译。
    #[cfg(not(windows))]
    let auto_theme_for_background = match state.theme_setting_for_background.as_deref() {
        Some(setting) => crate::settings::parse_auto_theme(setting)
            .map(|(light, dark)| AutoTheme::Pair(light, dark)),
        None => Some(AutoTheme::Detect),
    };
    // 输入线程拿走一份发送端（agent run 需要主线程这份，故 clone 后再 move）。
    let input_tx = tx.clone();
    // P7-6ae/S3：**r3 走原始字节路径**（input.rs → 键名映射），R1/R2 仍走 crossterm。
    // Windows 例外：控制台在 VT 输入模式下不把 `Ctrl+D`/`Ctrl+P` 变成可用字节
    // （真机反馈"ctrl+d 无法退出、ctrl+p 切换不了模型"），改用 crossterm 事件。
    #[cfg(windows)]
    spawn_crossterm_input_thread(input_tx);
    #[cfg(not(windows))]
    spawn_r3_input_thread(
        input_tx,
        std::sync::Arc::clone(&keymap),
        auto_theme_for_background,
    );

    let mut dirty = true;
    // 键盘/编辑等交互事件优先立即出首帧；只有流式增量仍按 16ms 合并，
    // 避免 TUI typing 平均等待到下一个合并窗口（输入反馈 P1）。
    let mut immediate_render = false;
    // P7-6ao/E：**渲染节流**——ref `tui.ts:477` `MIN_RENDER_INTERVAL_MS = 16` +
    // `scheduleRender()`（`:986-998`）把重绘合并到 ≤60fps。我们原来**每个流式增量都整帧重绘**
    // （97KB 回复按 5–20 字节分片 ⇒ 每轮数千帧），多轮后耗时线性叠加 ⇒ 真机"卡死"
    // （实测 turn20 击键延迟 10.0 s，TS 同场景 114 ms）。
    let min_render_interval = Duration::from_millis(16);
    let mut last_draw: Option<std::time::Instant> = None;
    // Ctrl+O 之后需要按新的展开态重跑扩展的 renderResult。
    let mut needs_expanded_rerender = false;
    // F38/K4：扩展 UI（页脚 / widget）的按需重渲染。`(width, digest)` 相同的状态不重复请求；
    // 请求在**后台线程**发出（渲染 RPC 有 200ms 上限，不得阻塞主循环），结果回到事件队列。
    let mut last_ui_render_key: Option<(usize, u64)> = None;
    let mut ui_render_pending = false;
    // F48/X3：工具行折叠的按需重渲染。键是 `(toolCallId, cols, digest)`——digest 涵盖
    // `isPartial/expanded/isError/args/result`，任一变化才重新跨进程请求；
    // 请求同样在**后台线程**发出（200ms 上限），结果经 `TuiEvent::ToolRowRender` 回填。
    let mut tool_row_keys: std::collections::BTreeMap<String, (usize, u64)> =
        std::collections::BTreeMap::new();
    let mut tool_row_pending: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();
    // 扩展对某个 `(id, digest)` 明确返回过 `None`（不接管）：同一状态不重复请求；
    // 但 transcript 重建后行本身已无 `collapsed_row`，需与“曾经折叠过”的行区分开。
    let mut tool_row_no_takeover: std::collections::BTreeMap<String, (usize, u64)> =
        std::collections::BTreeMap::new();
    // 一旦整批都返回 `None`（没有任何扩展接管工具行），本次会话不再请求。
    let mut tool_row_disabled = false;
    // F51/Z1：**首帧**等工具行批次（一次/几批 RPC）的硬上限。ref 的工具行是同步渲染的，
    // 首帧就是折叠行；我们先画原生块再回填折叠，等于把整段历史写两遍
    // （实测 826 KB + 157 KB vs TS 单帧 188 KB）。
    let mut tool_row_first_deadline: Option<std::time::Instant> = None;
    // F495：运行中/新到的工具行先短暂等扩展结果再画，避免先画原生块再换成折叠行
    // （live 工具启动时会出现一帧 `$ cmd` 原生块，随后又折叠；上游同步渲染不会闪）。
    let mut tool_row_live_deadline: Option<std::time::Instant> = None;
    // F51/Z1(f)：首帧同样要等**扩展页脚**回来（上限 3.5 s），否则首帧画内置页脚、
    // 页脚到达后再整屏重绘一次（实测会多写一整帧）。
    let mut first_ui_deadline: Option<std::time::Instant> = None;
    // ref `interactive-mode.ts:4116-4124` `handleCtrlC()`：距上一次 Ctrl+C 不足 500 ms 时
    // 第二次 Ctrl+C 触发 `shutdown()`，否则只清编辑器并记录时刻。
    let mut last_ctrl_c: Option<std::time::Instant> = None;
    // 当前挂起的扩展 UI 询问（`ctx.ui.select/confirm/input`）。
    let mut ext_ask: Option<ExtAsk> = None;
    // P7-7a：`/model` 选择器的状态（`None` = 未打开）。
    let mut selector: Option<SelectorUi> = None;
    // `/settings` → 子菜单时保存父列表状态，Esc 时原样回去（ref `closeSubmenu` 恢复到原选中项）。
    let mut settings_parent: Option<(crate::settings_selector::SettingsSelector, usize)> = None;
    // `/tree` 选中条目要放回编辑器的文本（`Summarize branch?` 选完之后用；ref 的 `editorText`）。
    let mut pending_tree_restore: Option<String> = None;
    // 导航后的**新叶子 id**（ref `agent-session.ts:3713-3724` 的 `newLeafId`）：
    // 目标是用户消息时取它的 `parentId`（回到该消息之前），否则取目标本身。
    let mut pending_tree_restore_id: Option<String> = None;
    // `Summarize with custom prompt` 提交的指令文本（拼进摘要请求）。
    let mut pending_custom_instructions: Option<String> = None;
    // `/tree` 打标签时的目标条目 id（`label` 条目的 `targetId`）。
    let mut pending_label_target: Option<String> = None;
    // 保存 label 后要落回光标的目标条目 id。
    let mut pending_tree_label_target: Option<String> = None;
    // `/settings` 落盘需要配置目录；`parts` 为 `None`（无 agent 装配）时不写。
    let agent_dir = parts.as_ref().map(|parts| parts.agent_dir.clone());
    let agent_dir = agent_dir.as_deref();
    if let Some(totals) = resumed_usage {
        if let Some(parts_ref) = parts.as_ref() {
            let window = pi_tui::format_tokens(context_window_of(parts_ref));
            // ref `agent-session.ts:3858-3902` 的 `estimateContextTokens`：**有 assistant 的 usage 时**
            // 直接用 `calculateContextTokens(usage)`（≈ input，不含 output）当基数；
            // 只有在没有可用 usage 时才退化为逐条估算。
            let window_tokens = context_window_of(parts_ref);
            // **压缩之后没有新的助手 usage ⇒ 用量未知**（ref `agent-session.ts:3887-3889`，
            // 页脚显示 `?/<window>`）。判据用恢复的会话条目，而不是"估算出来是多少"：
            // 压缩前的 assistant usage 反映的是压缩前的上下文，压缩后必须等新的响应。
            let post_compaction_unknown =
                parts_ref.resumed_entries.as_deref().is_some_and(|entries| {
                    let Ok(projection) = pi_core::agent::projection::build_session_projection(
                        entries,
                        pi_core::agent::projection::LeafSelector::Unspecified,
                    ) else {
                        return false;
                    };
                    let usable_ids: std::collections::HashSet<String> = projection
                        .entries
                        .iter()
                        .filter(|entry| {
                            entry.messages.iter().any(|message| match message {
                                pi_ai::message::Message::Assistant(assistant) => {
                                    !matches!(
                                        assistant.stop_reason,
                                        pi_ai::StopReason::Aborted | pi_ai::StopReason::Error
                                    ) && pi_ai::calculate_context_tokens(&assistant.usage) > 0
                                }
                                _other => false,
                            })
                        })
                        .filter_map(|entry| entry.source_entry.id().map(str::to_string))
                        .collect();
                    let branch = pi_core::agent::projection::build_session_path(
                        entries,
                        pi_core::agent::projection::LeafSelector::Unspecified,
                    );
                    !pi_core::context_usage::has_post_compaction_usage(&branch, &usable_ids)
                });
            let percent = if window_tokens == 0 || post_compaction_unknown {
                None
            } else {
                let mut estimate_messages = vec![parts_ref.system_message.clone()];
                if let Ok(guard) = history.lock() {
                    estimate_messages.extend(guard.iter().cloned());
                }
                let projected =
                    pi_core::agent::compaction::estimate_context_tokens(&estimate_messages).tokens;
                Some(projected as f64 / window_tokens as f64 * 100.0)
            };
            let _ = last_assistant_input;
            // 把用量同步进扩展 ctx（`ctx.getContextUsage()`，ref `types.ts:294-300`）：
            // `tokens` 用百分比 × 窗口的估算（ref 在没有新响应时也是估算值）。
            match (percent, window.trim_end_matches('k').parse::<f64>()) {
                (Some(percent_value), Ok(window_tokens)) => {
                    let tokens = (percent_value / 100.0 * window_tokens * 1000.0).round() as u64;
                    crate::ext_tools::update_ctx_usage(
                        Some(tokens),
                        (window_tokens * 1000.0) as u64,
                        Some(percent_value),
                    );
                }
                // 未知 ⇒ 扩展侧也读到 `null`（与页脚 `?` 一致）。
                (_other, Ok(window_tokens)) => {
                    crate::ext_tools::update_ctx_usage(None, (window_tokens * 1000.0) as u64, None);
                }
                (_other, Err(_error)) => {}
            }
            let _ = apply(
                &mut state,
                TuiEvent::Usage {
                    input: totals.input,
                    output: totals.output,
                    percent,
                    window,
                    auto: true,
                    // ref `footer.ts:143-146`：`if (usageTotals.cost || usingSubscription)`
                    // ⇒ 累计费用为 0 时**不显示** `$0.000`（重放只有 usage、cost 为 0 的会话即此）。
                    cost: if totals.cost == 0.0 {
                        None
                    } else {
                        Some(totals.cost)
                    },
                    cache_read: totals.cache_read,
                    cache_write: totals.cache_write,
                    cache_hit_rate: totals.cache_hit_rate,
                },
            );
        }
    }
    // **当前回合的取消令牌**：Escape 用它中止正在跑的回合（ref 的 `session.abort()`）。
    // 槽位在提交线程启动回合时填入，回合结束后清空。
    // 手动压缩的中止令牌（ref `agent-session.ts:2412` 的 `_compactionAbortController`）。
    // Esc 时取消它 ⇒ 摘要请求中断、`compaction` 条目不写。
    let compact_cancel: std::sync::Arc<
        std::sync::Mutex<Option<tokio_util::sync::CancellationToken>>,
    > = std::sync::Arc::new(std::sync::Mutex::new(None));
    let turn_cancel: std::sync::Arc<std::sync::Mutex<Option<tokio_util::sync::CancellationToken>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    // F31/S3：agent streaming 期间把 bash 结果排队，等本轮结束再落盘
    // （ref `agent-session.ts:3500-3504` 的 `_pendingBashMessages`，避免打乱 tool_use/tool_result 顺序）。
    let agent_busy = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pending_bash: std::sync::Arc<std::sync::Mutex<Vec<pi_ai::message::Message>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    // F31/S1c：`!` 命令的取消令牌（Esc 中止正在跑的 bash，ref `agent-session.ts:3517-3526`）。
    let bash_cancel: std::sync::Arc<std::sync::Mutex<Option<tokio_util::sync::CancellationToken>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    // V6 调试开关：`PI_TUI_CURSOR_DUMP=<路径>`（值为 `1` 时用系统临时目录下的
    // `pi-rs-cursor.log`）→ 每画一帧追加一行光标行列，供与 TS 侧同口径逐帧对比。
    // 未设置时**零开销**（不建文件、不格式化）。
    let mut cursor_dump = cursor_dump_file();
    let mut frame_index: u64 = 0;
    // 真正画出的帧数（与 `frame_index` 不同：后者只在开了光标转储时才自增）。
    // 测试钩子用它判断"首帧已稳定"并写进 `step-N.json`。
    let mut draw_count: u64 = 0;
    let frame_started = std::time::Instant::now();
    // F53/T2：测试钩子（`PI_TEST_KEYS`/`PI_TEST_DUMP`/`PI_TEST_TAIL`）。
    // 全部未设置时是 `None` ⇒ 下面每一处 `if let Some(hook)` 都不进入，
    // 行为与没有钩子逐字节相同（`crates/pi-cli/src/testhook.rs` 的 `hook_does_not_change_rendering`）。
    let mut test_hook = crate::testhook::TestHook::from_env();
    // 上一轮循环是否是"空闲轮询"（没有事件、没有待渲染）。钩子的静止判定用它。
    let mut test_previous_idle = false;
    let (llama_tx, llama_rx) = std::sync::mpsc::channel::<bool>();
    'main: loop {
        if sig_flag.load(Ordering::SeqCst) {
            break;
        }
        if let Ok(refreshed) = llama_rx.try_recv() {
            if refreshed {
                if let Some(build) = rebuild.as_ref() {
                    if let Some((built, model)) = build() {
                        state.login_providers = built.login_providers.clone();
                        parts = Some(built);
                        if !model.is_empty() {
                            state.model = model;
                        }
                    }
                }
            }
            dirty = true;
        }
        // `/resume` 的 `All` 作用域是**后台渐进扫描**（ref `session-selector.ts:940-1000`），
        // 每帧把新增量并进面板：不在这里轮询，面板就会停在打开那一刻的 `Loading ...`。
        // 运行期告警（扩展事件失败、会话写入失败…）：TUI 下这些**不能写 stderr**
        // ——stderr 与画面共用同一个 PTY，写在帧后就会落在输入框那一行
        // （真机反馈"错误信息出现在用户输入框里"）。这里逐帧取走，渲染成转录区提示。
        for message in crate::tui_notices::drain() {
            let _ = apply(&mut state, TuiEvent::AssistantNotice(message));
            dirty = true;
        }
        if let Some(SelectorUi::Resume(selector, cols)) = selector.as_mut() {
            let all_changed = selector.poll_all_scan();
            let current_changed = selector.poll_current_scan();
            if all_changed || current_changed {
                // **必须重开面板**：面板内容是 `open_panel` 时的快照（`state.panel`），
                // 只置 `dirty` 重画的是旧快照 ⇒ 屏幕一直停在 `Loading ...`，
                // 得按方向键（那条路径会重开面板）才刷新（真机反馈）。
                {
                    let palette =
                        pi_tui::theme::Palette::of(&pi_tui::theme::resolve(&state.theme_name));
                    open_resume_panel(&mut state, selector, *cols, &palette);
                }
                dirty = true;
            }
        }
        // 连续空闲轮询达到阈值 ⇒ 认为画面静止：写本步快照，再注入下一个按键。
        // 判定依据是**重绘计数不再增长**（`note_idle` 只在空闲轮询里推进，
        // 有帧/有事件就清零），不是固定延迟。
        // 首帧之前不产生快照：`PI_TEST_KEYS` 的语义是"首帧稳定后"才开始注入，
        // 否则初始态快照会落在空白屏上（`draw_count == 0`，实测）。
        if let Some(hook) = test_hook.as_mut() {
            // `hook.is_done()`：按键序列跑完后**不再写快照**（`note_idle` 会周期性返回 true，
            // 不挡住就会每 `QUIET_TICKS` 轮写一份，实测 116 MB 会话 80 份）。
            if test_previous_idle && draw_count > 0 && !hook.is_done() && hook.note_idle() {
                let screen = crate::testhook::visible_screen(&state, cols, rows);
                hook.write_step(&screen, &state, draw_count, cols, rows);
                if let Some(name) = hook.next_key() {
                    // 键名先翻成字节，再走与真实按键相同的 `bytes → TuiEvent` 路径
                    // （直接喂键名会命中 `parse_key` 的首字符分支：实测 `ctrl+o` → `Char('c')`）。
                    // `char:<c>`：单字符文本（`type:` 展开的结果），走同一 `bytes → TuiEvent` 路径。
                    let owned;
                    let bytes = match name.strip_prefix("char:") {
                        Some(text) => {
                            owned = text.to_string();
                            owned.as_str()
                        }
                        None => crate::testhook::key_bytes_for_name(&name).unwrap_or(name.as_str()),
                    };
                    let mapped = keymap
                        .lock()
                        .ok()
                        .and_then(|guard| map_key_sequence_with(&guard, bytes));
                    if let Some(event) = mapped {
                        let _ = tx.send(event);
                    }
                    hook.advance();
                } else {
                    // 按键序列已跑完：本轮快照已写（上方 `write_step`），只置收尾标记，
                    // 之后不再产出快照。**不要再多写一次**——多写会让 step 内容与 TS 错位
                    // （实测：转录区最后一行只剩 `ctrl+t_ctrl+t` 碎片 vs `c`）。
                    hook.finish();
                }
            }
        }
        test_previous_idle = false;
        // 合并重绘：距上一帧不足 `min_render_interval` 时**不画、也不睡眠**——
        // 直接让下面的 `recv_timeout` 等剩余时间，到点后由本循环再画一帧。
        // （真机反馈"快速输入会卡"的成因之一就是这里原来用 `sleep` 补齐间隔：
        //  每次击键都被强行拖满 16 ms，连打时延迟线性叠加。）
        // Ctrl+O 切换展开态后，按新状态**重新请求**扩展的 renderResult
        // （ref `tool-execution.ts:352`：`expanded` 是渲染时传进去的）。
        if needs_expanded_rerender {
            needs_expanded_rerender = false;
            let expanded = state.tools_expanded;
            for item in state.transcript.iter_mut() {
                let pi_tui::TranscriptItem::ToolCall {
                    name,
                    result_payload: Some(payload),
                    result_render_lines,
                    ..
                } = item
                else {
                    continue;
                };
                let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
                    continue;
                };
                *result_render_lines = crate::ext_tools::render_tool_block(
                    name,
                    "result",
                    serde_json::json!({
                        "result": value,
                        "options": { "expanded": expanded, "isPartial": false },
                    }),
                    4096,
                );
            }
            dirty = true;
        }
        // F38/K4：状态变化时按需让扩展重渲染页脚/widget（缓存键 `(width, digest)`）。
        // 只在**已经有**扩展接管的场景请求，没装渲染类扩展时行为与之前完全一致。
        let has_ext_ui = state.footer_override.is_some() || !state.extension_widgets.is_empty();
        if has_ext_ui && !ui_render_pending {
            let digest = ext_ui_digest(&state);
            let key = (cols, digest);
            if last_ui_render_key != Some(key) {
                last_ui_render_key = Some(key);
                ui_render_pending = true;
                if last_draw.is_none() && first_ui_deadline.is_none() {
                    first_ui_deadline =
                        Some(std::time::Instant::now() + std::time::Duration::from_millis(3500));
                }
                let widget_keys: Vec<String> = state.extension_widgets.keys().cloned().collect();
                let has_footer = state.footer_override.is_some();
                // F51/Z1(f)：**首次**渲染页脚/widget 用更长的上限（3 s）。
                // ref 是在同一进程里同步渲染的；我们的 200 ms 是"每帧刷新"的上限，
                // 首帧用它会让大会话的扩展页脚（要遍历会话统计费用）超时回退成内置页脚
                // （真机现象：TS 显示 `¥954.32`，pi-rs 只有 `144.6%/197k (auto)`）。
                let first_ui_render = state.footer_override.is_none();
                let ui_timeout_ms = if first_ui_render { 3000 } else { 200 };
                std::thread::spawn(move || {
                    if has_footer {
                        if let Some(lines) = crate::ext_tools::render_ui_block(
                            "footer",
                            "",
                            cols,
                            &format!("{digest}"),
                            ui_timeout_ms,
                        ) {
                            crate::ext_tools::emit_ui_event(pi_tui::TuiEvent::FooterOverride(
                                Some(lines),
                            ));
                        }
                    }
                    for key in widget_keys {
                        if let Some(lines) = crate::ext_tools::render_ui_block(
                            "widget",
                            &key,
                            cols,
                            &format!("{digest}"),
                            ui_timeout_ms,
                        ) {
                            // 重渲染结果来自组件工厂 ⇒ 不加内边距（组件自带排版）。
                            crate::ext_tools::emit_ui_event(pi_tui::TuiEvent::ExtensionWidget {
                                key: key.clone(),
                                lines: Some(lines),
                                placement: "belowEditor".to_string(),
                                from_lines: false,
                            });
                        }
                    }
                    crate::ext_tools::emit_ui_event(pi_tui::TuiEvent::UiRenderDone);
                });
            }
        }
        // F48/X3：工具行的折叠渲染（扩展原型补丁）。只在**状态真的变了**时请求。
        //
        // 与 footer/widget 同一套模式：主循环只算 digest 与做差，跨进程请求丢到后台线程，
        // 结果通过事件队列回填 ⇒ 不阻塞任何一帧。
        // 扩展常在 `session_start` 里注册/改写工具行渲染原型（如 pi-ai-summary）。
        // 首批工具行若抢在 `session_start` 返回前渲染，会拿到全 None（非 RPC 失败），
        // 进而被记成 `no_takeover` 并把 `tool_row_disabled` 永久置真；后续 /tree 也再无法折叠。
        // 按 ref `interactive-mode.ts`：`rebindCurrentSession()`（session_start）在
        // `renderInitialMessages()` 之前完成；这里对齐为 `session_start` 完成后再发工具行请求。
        let startup_session_tools_ready = startup_flush_done
            .0
            .lock()
            .map(|done| *done)
            .unwrap_or(true);
        if crate::ext_tools::host_available() && startup_session_tools_ready {
            let bounds = state.transcript.len();
            let mut batch: Vec<(String, serde_json::Value, u64)> = Vec::new();
            for index in 0..bounds {
                let ToolRowRequest {
                    id,
                    payload,
                    digest,
                    collapsed,
                } = match tool_row_request(&state, index) {
                    Some(request) => request,
                    None => continue,
                };
                let key = (cols, digest);
                if tool_row_pending.contains(&id) {
                    continue;
                }
                if tool_row_keys.get(&id) == Some(&key)
                    && (collapsed || tool_row_no_takeover.get(&id) == Some(&key))
                {
                    continue;
                }
                // 同 key 但 `collapsed == false`（transcript 被 /tree、压缩、切换会话等
                // 重建）时必须重新请求，否则该行永远停在原生块。
                tool_row_keys.insert(id.clone(), key);
                tool_row_no_takeover.remove(&id);
                tool_row_pending.insert(id.clone());
                batch.push((id, payload, digest));
            }
            let batch: Vec<(String, serde_json::Value, u64)> = batch;
            if !batch.is_empty() && !tool_row_disabled {
                // F57/Q1：**少量待定行时不空等首帧**。
                //
                // 原来的做法是首帧最多等 1500 ms 让扩展把工具行渲染完，理由是"先画原生块
                // 再回填折叠会把整段历史写两遍（95 MB 会话 826 KB+157 KB vs TS 188 KB）"。
                // 但等待期间 pi-rs **一个字节都不输出**，而差分 harness 的"静止"判据是
                // "600 ms 内没有新字节"（`pty-helper.py` 的 `waitStable`）⇒ 它会把这段
                // 空等判成"画面已稳定"，把快照点钉在扩展结果到达**之前**；之后补画的那几帧
                // 会让视口上滚，快照最终比 TS 少若干行（实测 T116 少 11 行、并发下偶尔触发）。
                //
                // 阈值取 8：待定行少时"多写一遍"的成本可以忽略（3 行 ≈ 几百字节），
                // 而空等的代价是判稳口径失真；行数多时仍按原策略等（写两遍代价太大）。
                const FIRST_DRAW_WAIT_MAX_ROWS: usize = 8;
                const FIRST_DRAW_TOOL_WAIT_MS: u64 = 5000;
                if last_draw.is_none()
                    && tool_row_first_deadline.is_none()
                    && batch.len() > FIRST_DRAW_WAIT_MAX_ROWS
                {
                    tool_row_first_deadline = Some(
                        std::time::Instant::now()
                            + std::time::Duration::from_millis(FIRST_DRAW_TOOL_WAIT_MS),
                    );
                } else if last_draw.is_some() && tool_row_live_deadline.is_none() {
                    tool_row_live_deadline =
                        Some(std::time::Instant::now() + std::time::Duration::from_millis(200));
                }
                // **一批只回一条事件**（F50/Z1）：逐条回调会让"视口上方的行"每变一次就
                // 触发一次整屏重绘（ref `tui-main-screen.ts:455-459`），历史工具行越多
                // 重绘次数越多。这里在**一个**后台线程里串行发完全部请求，再一次性回填。
                std::thread::spawn(move || {
                    // 按行数 + 序列化字节双上限分块：单条 RPC 处理上千行或含多个
                    // 大 read 结果（单条可达 ~850 KB）会超过 1s 超时 ⇒ 整块回 None ⇒
                    // 这些行停在原生块（大历史会话实测"部分折叠"）。按字节分块后每块
                    // 远小于超时，同时单条超大结果仍可单独成块。
                    let payloads: Vec<(String, serde_json::Value)> = batch
                        .into_iter()
                        .map(|(id, payload, _digest)| (id, payload))
                        .collect();
                    let mut rows: Vec<(String, Option<Vec<String>>)> = Vec::new();
                    let mut failed: Vec<String> = Vec::new();
                    for chunk in tool_row_chunks(payloads) {
                        let (part, bad) = crate::ext_tools::render_tool_rows(chunk, cols);
                        if bad {
                            failed.extend(part.iter().map(|(id, _)| id.clone()));
                        }
                        rows.extend(part);
                    }
                    crate::ext_tools::emit_ui_event(pi_tui::TuiEvent::ToolRowsRendered {
                        rows,
                        failed,
                    });
                });
            }
        }
        let render_ready =
            immediate_render || last_draw.is_none_or(|last| last.elapsed() >= min_render_interval);
        let waiting_first_ui = last_draw.is_none()
            && ui_render_pending
            && first_ui_deadline.is_some_and(|deadline| std::time::Instant::now() < deadline);
        let waiting_first_tool_batch = last_draw.is_none()
            && !tool_row_pending.is_empty()
            && tool_row_first_deadline.is_some_and(|deadline| std::time::Instant::now() < deadline);
        let waiting_live_tool_rows = last_draw.is_some()
            && !tool_row_pending.is_empty()
            && tool_row_live_deadline.is_some_and(|deadline| std::time::Instant::now() < deadline);
        // F59/E3a：等待判定打点（只在首帧路径上记，避免刷屏）。
        if last_draw.is_none() && dirty {
            if waiting_first_tool_batch {
                crate::stages::mark("wait_tool_batch");
            } else if waiting_first_ui {
                crate::stages::mark("wait_first_ui");
            }
        }
        // 终端尺寸：扩展的 `ctx.ui.custom(..., {overlay})` 在**渲染前**要它算盒宽（F303）。
        crate::ext_tools::set_term_size(cols, rows);
        if dirty
            && render_ready
            && !waiting_first_tool_batch
            && !waiting_first_ui
            && !waiting_live_tool_rows
        {
            sync_fullscreen_settings(&mut alt, &state);
            if last_draw.is_none() {
                crate::stages::mark("first_draw_begin");
            }
            last_draw = Some(std::time::Instant::now());
            if fullscreen {
                draw_fullscreen(&state, cols, rows, &mut render_cache, &mut alt)?;
            } else {
                draw(
                    &state,
                    cols,
                    rows,
                    &mut previous,
                    &mut diff_state,
                    &mut render_cache,
                )?;
            }
            if let Some(file) = cursor_dump.as_mut() {
                frame_index += 1;
                let elapsed_ms = frame_started.elapsed().as_millis() as u64;
                write_cursor_dump(
                    file,
                    frame_index,
                    elapsed_ms,
                    cols,
                    rows,
                    &diff_state,
                    &state,
                );
            }
            if frame_index == 0 {
                crate::stages::mark("first_frame_written");
            }
            draw_count += 1;
            if let Some(hook) = test_hook.as_mut() {
                hook.note_frame();
            }
            dirty = false;
            immediate_render = false;
        }
        // P7-6ao/E：**合并同一批已排队的事件**（流式增量常一次到几十上百个）。
        // 若每个事件都画一帧，200 delta 的一轮回复就要画 200 帧，每帧 O(历史行数) ⇒ 多轮后数秒级延迟；
        // ref 用 `MIN_RENDER_INTERVAL_MS = 16` 的**定时器合并**（`tui.ts:477/986-998`）达到同样效果。
        let mut wait = if !startup_session_tools_ready {
            // 仅启动期的短暂窗口（session_start 完成前）缩短休眠，完成后此分支不再进入。
            Duration::from_millis(20)
        } else if dirty && !immediate_render {
            last_draw
                .map(|last| min_render_interval.saturating_sub(last.elapsed()))
                .unwrap_or(Duration::ZERO)
                .max(Duration::from_millis(1))
        } else if dirty {
            Duration::from_millis(1)
        } else {
            Duration::from_millis(200)
        };
        // `/resume` 正在后台扫会话时缩短空闲等待：ref 的 loader 每批都
        // `requestRender()`，面板能跟上进度（`Loading 100/900`）；这里若沿用 200ms
        // 空闲间隔，进度与新增行会以 5 帧/秒的粒度抖进去。
        if matches!(selector.as_ref(), Some(SelectorUi::Resume(sel, _)) if sel.all_loading || sel.current_loading)
        {
            wait = wait.min(Duration::from_millis(16));
        }
        // 运行中指示器要**动**：ref 是 `setInterval(80ms)` 轮换 `⠋⠙⠹…`（`loader.ts:13-14/79-86`）。
        // 这里把等待时间夹到 `SPINNER_INTERVAL`，超时即推进一帧并重绘。
        // 压缩 / 重试 / 分支摘要的指示器同样要**动**（ref 的 `StatusIndicator` 继承
        // `Loader`，`setInterval` 轮换帧）。此前只有 `state.working` 会缩短等待，
        // 于是压缩期间屏幕完全静止（真机现象："working 动画不显示，没有变化"）。
        if state.working || state.indicator.is_some() {
            wait = wait.min(pi_tui::SPINNER_INTERVAL);
        }
        let first_event = match rx.recv_timeout(wait) {
            Ok(event) => Some(event),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // 面板打开时（等用户作答）不推进 spinner：那里没有"正在工作"可展示，
                // 而 spinner 每 16ms 一帧会把静止画面刷成几百帧（实测 T89 偶发 250 KB、
                // 与 golden 假不同）。ref 的扩展选择器接管编辑器后也没有 spinner。
                if (state.working || state.indicator.is_some()) && ext_ask.is_none() {
                    state.tick_spinner();
                    dirty = true;
                }
                // 空闲轮询：没有事件、没有脏帧、没有等待中的扩展渲染 ⇒ 记一次空闲。
                if test_hook.is_some()
                    && !dirty
                    // 扩展的原型补丁常在 `session_start` 回调里安装；启动派发未完成前，
                    // 画面暂时静止并不代表扩展已就绪（慢机器上 TestHook 会抢先注入退出/导航键）。
                    && startup_flush_done
                        .0
                        .lock()
                        .map(|done| *done)
                        .unwrap_or(false)
                    && tool_row_pending.is_empty()
                    && !ui_render_pending
                    && ext_ask.is_none()
                    && !state.working
                    && state.indicator.is_none()
                {
                    test_previous_idle = true;
                }
                None
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let mut batch: Vec<TuiEvent> = first_event.into_iter().collect();
        // 启动期自动提交（ref `interactive-mode.ts:1164-1183`）：用 `Paste` + `Enter`
        // 复用现成的"插入编辑器 → 提交"路径，避免另写一条提交分支。
        if !auto_prompts.is_empty()
            && parts.is_some()
            && ext_ask.is_none()
            && state.input.is_empty()
        {
            let (prompt, images) = auto_prompts.pop_front().unwrap_or_default();
            pending_images = images;
            batch.insert(0, TuiEvent::Enter);
            batch.insert(0, TuiEvent::Paste(prompt));
        }
        // 扩展的阻塞式 UI 询问：最多挂一个（同一时刻只可能有一个面板）。
        if let Some(asks) = ui_asks.as_ref() {
            if let Ok(ask) = asks.try_recv() {
                // `signal` 中止：关掉**已打开**的对话框（回 null），不再新开面板。
                if ask.kind == "cancel" {
                    if let Some(open) = ext_ask.take() {
                        let mut open = open;
                        if open.title == ask.title || ask.title.is_empty() {
                            open.answer(serde_json::Value::Null);
                            crate::ext_tools::emit_ui_prompt(
                                &open.kind,
                                Some(open.title.as_str()),
                                false,
                            );
                            state.close_panel();
                            // 让 cancelAsk 的应答完成（否则 runner 那边要等超时）。
                            let _ = ask.reply.send(serde_json::Value::Null);
                            dirty = true;
                        } else {
                            // 标题不匹配：原样放回，不动它。
                            ext_ask = Some(open);
                            let _ = ask.reply.send(serde_json::Value::Null);
                        }
                    } else {
                        let _ = ask.reply.send(serde_json::Value::Null);
                    }
                    continue;
                }
                let pending = ExtAsk {
                    kind: ask.kind,
                    title: ask.title,
                    options: ask.options,
                    selected: 0,
                    // `editor` 带 prefill（ref `types.ts:228`）；其它类型为空。
                    buffer: ask.prefill,
                    reply: Some(ask.reply),
                    // `confirm` 的正文（ref `types.ts:142` 的 `message`）。
                    message: ask.message,
                };
                state.open_panel(pi_tui::PanelPlacement::BelowEditor, pending.lines());
                // ref `runner.ts:541-544` 的 `withUIPrompt`：最外层询问开始时派发。
                crate::ext_tools::emit_ui_prompt(&pending.kind, Some(pending.title.as_str()), true);
                ext_ask = Some(pending);
                // 面板是新画的：必须请求一次重绘（本循环按 `dirty` 决定是否输出）。
                dirty = true;
            }
        }
        // 扩展 UI 上行（notify / setStatus）：与输入事件同批处理。
        if let Some(ui_rx) = ui_events.as_ref() {
            while let Ok(extra) = ui_rx.try_recv() {
                batch.push(extra);
            }
        }
        while let Ok(extra) = rx.try_recv() {
            batch.push(extra);
        }
        for mut event in batch {
            // 旧回合迟到的 Working 事件（尤其是尾部工作结束后的第二条 Working(false)）
            // 不得影响当前回合的 busy/排队状态；当前 epoch 转成普通 Working 走既有路径。
            if let TuiEvent::RunWorking { active, epoch } = &event {
                if *epoch != run_epoch {
                    continue;
                }
                event = TuiEvent::Working(*active);
            }
            if !is_stream_render_merge_event(&event) {
                immediate_render = true;
            }
            // **fullscreen 视口**（`tui.altScreen.*` + 搜索输入）。
            // 只在 fullscreen 生效；regular 模式下这些事件不存在（键位不产生它们）。
            if fullscreen {
                // 搜索打开时，按键先进搜索框（ref `alt-screen-search.ts` 的搜索态）。
                if alt.search.is_some() {
                    let mut consumed = true;
                    match &event {
                        TuiEvent::Char(ch) if !ch.is_ascii_control() => {
                            alt.search_push(*ch, &alt.search_document.clone());
                        }
                        TuiEvent::Backspace => {
                            alt.search_pop(&alt.search_document.clone());
                        }
                        TuiEvent::Escape => alt.close_search(),
                        TuiEvent::Enter => alt.search_step(true),
                        // `shift+enter` 在输入层是 `Newline`；搜索里当"上一个"。
                        TuiEvent::Newline => alt.search_step(false),
                        TuiEvent::AltScroll {
                            kind: pi_tui::AltScrollKind::SearchNext,
                        } => alt.search_step(true),
                        TuiEvent::AltScroll {
                            kind: pi_tui::AltScrollKind::SearchPrevious,
                        } => alt.search_step(false),
                        TuiEvent::AltScroll {
                            kind: pi_tui::AltScrollKind::SearchClose,
                        } => alt.close_search(),
                        TuiEvent::AltScroll {
                            kind: pi_tui::AltScrollKind::Search,
                        } => alt.close_search(),
                        _other => consumed = false,
                    }
                    if consumed {
                        dirty = true;
                        continue;
                    }
                }
                // 鼠标：滚轮滚动、左键按下/拖动/抬起做文本选择（ref `copyOnSelect`）。
                if let TuiEvent::Mouse { kind, x, y } = event {
                    use pi_tui::MouseKind;
                    // 滚动条拖动状态（`Some(grab_offset)` = 正在拖滑块）。
                    // ref `tui-alt-screen.ts:1092-1117`：按下点在最后一列且滚动条可见时
                    // 进入拖动；不在滑块上时先按"点哪跳哪"滚过去，再以半高为抓取偏移。
                    let mut dragging_scrollbar = scrollbar_drag.active;
                    match kind {
                        // ref `onRightClickPaste`：右键把剪贴板文本粘到编辑器光标处。
                        MouseKind::Right => {
                            let env = |key: &str| std::env::var(key).ok();
                            if let Some(text) = crate::clipboard::clipboard_paste_text(&env) {
                                let mut chars: Vec<char> = state.input.chars().collect();
                                let at = state.cursor.min(chars.len());
                                for (offset, ch) in text.chars().enumerate() {
                                    chars.insert(at + offset, ch);
                                }
                                state.cursor = at + text.chars().count();
                                state.input = chars.into_iter().collect();
                            }
                        }
                        MouseKind::WheelUp => alt.scroll_by(-5),
                        MouseKind::WheelDown => alt.scroll_by(5),
                        MouseKind::Down => {
                            if handle_scroll_to_end_click(&mut alt, x, y) {
                                dirty = true;
                                continue;
                            }
                            let viewport = alt.viewport_height;
                            let geometry = pi_tui::alt_screen::scrollbar_geometry(
                                alt.effective_top(),
                                alt.document_len,
                                viewport,
                            );
                            if alt.scrollbar_visible(alt.document_len, alt.viewport_height)
                                && cols > 0
                                && x + 1 >= cols
                            {
                                if let Some((thumb_top, thumb)) = geometry {
                                    let on_thumb = y >= thumb_top && y < thumb_top + thumb;
                                    let grab = if on_thumb { y - thumb_top } else { thumb / 2 };
                                    if !on_thumb {
                                        alt.scrollbar_drag_to(y, grab, viewport);
                                    }
                                    scrollbar_drag.active = true;
                                    scrollbar_drag.grab = grab;
                                    dragging_scrollbar = true;
                                }
                            }
                            if !dragging_scrollbar {
                                let top = alt.effective_top();
                                alt.press_selection(top + y, x);
                                // ref `:1374-1379`：只在字符级按下时记录链接（双击/三击
                                // 是选词/选行，不触发打开）。
                                pressed_url = if alt.granularity
                                    == pi_tui::alt_screen::SelectionGranularity::Character
                                {
                                    alt.document.get(top + y).and_then(|line| {
                                        pi_tui::alt_screen::osc8_link_at_column(line, x)
                                    })
                                } else {
                                    None
                                };
                            }
                        }
                        MouseKind::Drag => {
                            if dragging_scrollbar {
                                alt.scrollbar_drag_to(y, scrollbar_drag.grab, alt.viewport_height);
                            } else {
                                pressed_url = None;
                                let top = alt.effective_top();
                                let line = top + y;
                                let _ = alt.drag_selection_at(line, x);
                                // 指针越过视口上下边界 ⇒ 自动滚动一行并重算焦点
                                // （ref `updateSelectionAutoScroll` 的 50ms 定时器；这里靠
                                // 拖拽事件本身重入，等效且不需要额外线程）。
                                let viewport_top = alt.effective_top();
                                let direction = alt.autoscroll_direction(y, 0, alt.viewport_height);
                                if direction != 0 {
                                    alt.scroll_by(direction as isize);
                                    let new_top = alt.effective_top();
                                    let _ = alt.drag_selection_at(new_top + y, x);
                                }
                                let _ = viewport_top;
                            }
                        }
                        MouseKind::Up => {
                            if scrollbar_drag.active {
                                scrollbar_drag.active = false;
                            } else if let Some(url) = pressed_url.take() {
                                // ref `:1319-1332`：命中链接的单击 ⇒ 打开浏览器并清掉选择。
                                alt.selection = None;
                                // 打开方式与 ref `openBrowser` 同口径：`$BROWSER` 优先，
                                // 否则 `xdg-open`（Linux）。起不来只是打不开，不影响 TUI。
                                let bin = std::env::var("BROWSER")
                                    .ok()
                                    .filter(|value| !value.trim().is_empty())
                                    .unwrap_or_else(|| "xdg-open".to_string());
                                {
                                    let _ = std::process::Command::new(bin)
                                        .arg(&url)
                                        .stdin(std::process::Stdio::null())
                                        .stdout(std::process::Stdio::null())
                                        .stderr(std::process::Stdio::null())
                                        .spawn();
                                }
                                let _ =
                                    apply(&mut state, TuiEvent::Status(format!("Opened {url}")));
                            } else if alt.finish_selection() {
                                if let Some(text) = alt.selection_text() {
                                    match crate::clipboard::write_to_clipboard(&text) {
                                        Ok(()) => {
                                            alt.flash_message = Some(format!(
                                                "Copied {} lines",
                                                text.lines().count().max(1)
                                            ));
                                            alt.flash_frames = 300;
                                        }
                                        Err(error) => {
                                            alt.flash_message =
                                                Some(format!("Copy failed: {error}"));
                                            alt.flash_frames = 300;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    dirty = true;
                    continue;
                }
                if let TuiEvent::AltScroll { kind } = event {
                    match kind {
                        pi_tui::AltScrollKind::LineUp => alt.scroll_by(-1),
                        pi_tui::AltScrollKind::LineDown => alt.scroll_by(1),
                        pi_tui::AltScrollKind::HalfPageUp => alt.half_page(false),
                        pi_tui::AltScrollKind::HalfPageDown => alt.half_page(true),
                        pi_tui::AltScrollKind::PageUp => alt.page(false),
                        pi_tui::AltScrollKind::PageDown => alt.page(true),
                        pi_tui::AltScrollKind::Top => alt.scroll_to_top(),
                        pi_tui::AltScrollKind::Bottom => alt.scroll_to_bottom(),
                        pi_tui::AltScrollKind::PreviousPrompt => alt.scroll_to_prompt(false),
                        pi_tui::AltScrollKind::NextPrompt => alt.scroll_to_prompt(true),
                        pi_tui::AltScrollKind::Search => alt.toggle_search(),
                        pi_tui::AltScrollKind::SearchNext => alt.search_step(true),
                        pi_tui::AltScrollKind::SearchPrevious => alt.search_step(false),
                        pi_tui::AltScrollKind::SearchClose => alt.close_search(),
                    }
                    dirty = true;
                    continue;
                }
            }
            // **"跳转到字符"模式的第二个按键**（ref `editor.ts:694-715`）：
            // 进入该模式后，下一次可打印按键是**目标字符**；控制字符取消模式并照常处理。
            if state.jump_direction.is_some() {
                match event {
                    // 再按一次 jump 键 ⇒ 取消（ref `:696-700`）。
                    TuiEvent::JumpForward | TuiEvent::JumpBackward => {
                        state.jump_direction = None;
                        dirty = true;
                        continue;
                    }
                    TuiEvent::Char(target) => {
                        let _ = apply(&mut state, TuiEvent::JumpTo(target));
                        dirty = true;
                        continue;
                    }
                    // 控制字符：取消模式，落到下面正常处理（ref `:713-715`）。
                    ref _other => {
                        state.jump_direction = None;
                        dirty = true;
                    }
                }
            }
            // **会话动作（扩展触发）在批次最前面处理**：它们要回执（`complete_session_action`）
            // 并重放整个会话区。放在下面任何"只 apply + continue"的分组之后都会不可达
            // （F279 实测：`ctx.fork` 一直超时并被报成 "no interactive UI in this mode"）。
            // **`NewSession` 不并进这里**：它有自己的处理分支（下面 `if let
            // TuiEvent::NewSession`），并进来会让会话切换走成"先建会话再回执"的另一条
            // 时序（实测 `t_f278_ctx_new_session` 会挂到 10s 超时）。要改请改那一处。
            if matches!(
                event,
                TuiEvent::Fork { .. }
                    | TuiEvent::SwitchSession { .. }
                    | TuiEvent::NavigateTree { .. }
            ) {
                // 扩展请求分叉会话（`ctx.fork(entryId, {position})`，
                // ref `extensions/types.ts:374-378` → `agent-session-runtime.ts:262-288`）。
                //
                // 回执必须区分三种结果（ref 的语义）：
                // - 成功 ⇒ `{cancelled:false}`；
                // - 被 `session_before_fork` 取消 ⇒ `{cancelled:true}`；
                // - 目标非法（例如 `before` 但目标不是用户消息）⇒ **带 `error`**
                //   （ref 是 `throw new Error("Invalid entry ID for forking")`）。
                if let TuiEvent::Fork {
                    entry_id,
                    position,
                    request_id,
                } = event.clone()
                {
                    if selector.is_none() {
                        // **不派发 `session_before_fork`**：这次 `fork` 本身就是扩展通过
                        // `ctx.fork()` 发起的（同步 RPC，扩展线程正阻塞等回执）。
                        // 再同步派发 `session_before_fork` 会让扩展的 runner 处理**嵌套
                        // RPC**——它此刻正阻塞在同一个调用栈上 ⇒ 宿主等扩展、扩展等宿主，
                        // 直到超时（F279 实测：回执总比 10s 超时更晚到）。
                        //
                        // ref 里 `ctx.fork` → `runtimeHost.fork` → `emitBeforeFork` 同样会
                        // 派发，但 ref 的 extension runner 把 `emit` 排进**事件队列**、
                        // 不阻塞当前调用栈；本项目的 host RPC 是同步的，语义上做不到，
                        // 因此这里跳过钩子（已登记到 LIMITATIONS）。
                        let previous_path = parts.as_ref().and_then(|parts| {
                            parts.writer.as_ref().and_then(|writer| {
                                writer.lock().ok().map(|g| g.path().to_path_buf())
                            })
                        });
                        let previous_leaf = crate::ext_tools::session_chain()
                            .lock()
                            .ok()
                            .and_then(|guard| guard.clone());
                        let cancelled = false;
                        let outcome = if cancelled {
                            Ok(None)
                        } else {
                            parts.as_ref().map_or_else(
                                || Err("Cannot fork session in this mode.".to_string()),
                                |parts| {
                                    let Some(writer) = parts.writer.as_ref() else {
                                        return Err("Cannot fork session in this mode.".to_string());
                                    };
                                    match writer.lock() {
                                        Ok(mut guard) => guard.fork_at(&entry_id, &position),
                                        Err(_) => {
                                            Err("Cannot fork session in this mode.".to_string())
                                        }
                                    }
                                },
                            )
                        };
                        let reply = match outcome {
                            Ok(Some((path, text))) => {
                                finish_fork_lifecycle(
                                    previous_path.as_deref(),
                                    previous_leaf.clone(),
                                    &path,
                                );
                                if let Ok(file) = pi_core::session_io::SessionFile::read(&path) {
                                    state.transcript = transcript_from_messages_compact(
                                        &file.projected_messages(),
                                    );
                                }
                                if !text.is_empty() {
                                    state.input = text;
                                    state.cursor = state.input.chars().count();
                                }
                                let _ = apply(
                                    &mut state,
                                    TuiEvent::Status("Forked to new session".to_string()),
                                );
                                serde_json::json!({ "cancelled": false })
                            }
                            // `Ok(None)` = 被 `session_before_fork` 取消。
                            Ok(None) => serde_json::json!({ "cancelled": true }),
                            Err(error) => {
                                let _ = apply(
                                    &mut state,
                                    TuiEvent::Status(format!("Cannot fork session: {error}")),
                                );
                                serde_json::json!({ "cancelled": true, "error": error })
                            }
                        };
                        crate::ext_tools::complete_session_action(request_id, reply);
                    } else {
                        // 面板打开时不做会话切换，但**必须回执**，否则扩展死等。
                        crate::ext_tools::complete_session_action(
                            request_id,
                            serde_json::json!({ "cancelled": true }),
                        );
                    }
                    dirty = true;
                    continue;
                }
                // 扩展请求切换会话（`ctx.switchSession(sessionPath)`，
                // ref `extensions/types.ts:386-390`；与 `/resume` 选中会话同一条实现）。
                if let TuiEvent::SwitchSession {
                    session_path,
                    request_id,
                } = event.clone()
                {
                    if selector.is_none() {
                        let path = std::path::PathBuf::from(&session_path);
                        let outcome = switch_to_session_outcome_with_hook(
                            &mut state,
                            parts.as_ref(),
                            &path,
                            false,
                        );
                        if outcome == SwitchSessionOutcome::Failed {
                            let _ = apply(
                                &mut state,
                                TuiEvent::Status(format!(
                                    "Failed to resume session: {session_path}"
                                )),
                            );
                        }
                        crate::ext_tools::complete_session_action(
                            request_id,
                            match outcome {
                                SwitchSessionOutcome::Switched => {
                                    serde_json::json!({ "cancelled": false })
                                }
                                SwitchSessionOutcome::Cancelled => {
                                    serde_json::json!({ "cancelled": true })
                                }
                                SwitchSessionOutcome::Failed => serde_json::json!({
                                    "cancelled": true,
                                    "error": format!("Failed to read session: {session_path}"),
                                }),
                            },
                        );
                        dirty = true;
                        continue;
                    }
                    // 面板打开时同样要回执，否则扩展死等。
                    crate::ext_tools::complete_session_action(
                        request_id,
                        serde_json::json!({ "cancelled": true }),
                    );
                    dirty = true;
                    continue;
                }
                // 扩展请求新建会话（`ctx.newSession()`，ref `extensions/types.ts:368-372`）。
                if let TuiEvent::NewSession { request_id } = event.clone() {
                    if selector.is_none() {
                        run_new_session(&mut state, parts.as_ref());
                        selector = None;
                        state.close_panel();
                        crate::ext_tools::complete_session_action(
                            request_id,
                            serde_json::json!({ "cancelled": false }),
                        );
                    } else {
                        crate::ext_tools::complete_session_action(
                            request_id,
                            serde_json::json!({ "cancelled": true }),
                        );
                    }
                    dirty = true;
                    continue;
                }
                // 扩展请求导航会话树（`ctx.navigateTree`，ref `extensions/types.ts:380-385`
                // → `interactive-mode.ts:1941-1959`）。规则照 `agent-session.ts:3711-3726`：
                // - 目标是 **user 消息** ⇒ 新叶子是它的 parent，正文回填编辑器；
                // - 目标是 **custom_message** ⇒ 同上；
                // - 其它（assistant/toolResult/…）⇒ 新叶子就是目标本身。
                //
                // 不带摘要时（`summarize=false`，或扩展没给 `summary`）走 `/tree` 的
                // "No summary" 同一条路径：切叶子 + 派发 `session_tree` + 一行状态。
                if matches!(event, TuiEvent::NavigateTree { .. }) && selector.is_none() {
                    if let TuiEvent::NavigateTree {
                        target_id,
                        summarize,
                        request_id,
                    } = event.clone()
                    {
                        let path = parts.as_ref().and_then(|parts| {
                            parts.writer.as_ref().and_then(|writer| {
                                writer.lock().ok().map(|guard| guard.path().to_path_buf())
                            })
                        });
                        let entry = path
                            .as_ref()
                            .and_then(|path| pi_core::session_io::SessionFile::read(path).ok())
                            .and_then(|file| {
                                file.entries.into_iter().find(|candidate| {
                                    candidate.id().is_some_and(|id| id == target_id)
                                })
                            });
                        let target_kind = entry.as_ref().map(|entry| match entry {
                            pi_core::session::SessionEntry::Message {
                                message: pi_ai::message::Message::User { content, .. },
                                ..
                            } => (true, user_content_text(content)),
                            // `custom_message` 的 `content` 是**原始 JSON**（可能是字符串、
                            // 也可能是块数组），照 ref `contentText(content, "")` 两种都取文本。
                            pi_core::session::SessionEntry::CustomMessage { content, .. } => {
                                (true, json_content_text(content))
                            }
                            _other => (false, String::new()),
                        });
                        // 目标不存在 ⇒ ref 的 `cancelled` 语义（不导航）。
                        if let Some((is_prompt, text)) = target_kind {
                            let new_leaf = if is_prompt {
                                entry
                                    .as_ref()
                                    .and_then(|entry| entry.parent_id().map(str::to_string))
                                    .filter(|id| !id.is_empty())
                            } else {
                                Some(target_id.clone())
                            };
                            let old_leaf = crate::ext_tools::session_chain()
                                .lock()
                                .ok()
                                .and_then(|guard| guard.clone());
                            if let Some(parts_ref) = parts.as_ref() {
                                if let Some(writer) = parts_ref.writer.as_ref() {
                                    if let Ok(mut guard) = writer.lock() {
                                        guard.set_leaf_id(new_leaf.as_deref());
                                    }
                                }
                            }
                            crate::ext_tools::set_ctx_leaf_id(new_leaf.as_deref());
                            crate::ext_tools::emit_event(
                                "session_tree",
                                serde_json::json!({
                                    "type": "session_tree",
                                    "newLeafId": new_leaf,
                                    "oldLeafId": old_leaf,
                                    "summaryEntry": serde_json::Value::Null,
                                    "fromExtension": true,
                                }),
                            );
                            if is_prompt {
                                state.input = text;
                                state.cursor = state.input.chars().count();
                            }
                            // 会话区与模型历史都按**显式新叶子**重放（无摘要导航没有
                            // 新条目落盘，按文件末尾会读回旧分支）。
                            if let Some(path) = path.as_ref() {
                                let projected =
                                    projected_messages_for_leaf(path, new_leaf.as_deref());
                                state.transcript = transcript_from_messages_compact(&projected);
                                if let Ok(mut guard) = history.lock() {
                                    *guard = projected;
                                }
                            }
                            let _ = apply(
                                &mut state,
                                TuiEvent::Status("Navigated to selected point".to_string()),
                            );
                            let _ = summarize;
                            crate::ext_tools::complete_session_action(
                                request_id,
                                serde_json::json!({ "cancelled": false }),
                            );
                        } else {
                            // 目标不存在：ref 的 `cancelled:true`（不导航、不改会话）。
                            crate::ext_tools::complete_session_action(
                                request_id,
                                serde_json::json!({ "cancelled": true }),
                            );
                        }
                    }
                    dirty = true;
                    continue;
                }
                continue;
            }
            // 回合边界上丢弃扩展 UI 的渲染缓存键，逼一次重渲染（理由见
            // `TuiEvent::ExtensionUiInvalidate` 的注释）。
            if matches!(event, TuiEvent::ExtensionUiInvalidate) {
                last_ui_render_key = None;
                dirty = true;
                continue;
            }
            // `Working(true)` 必须**立刻可见**：TS 在回合开始时就点亮指示器，
            // 而我们的批量合并只在 16ms 间隔到点才画，快回合会整段跳过该帧
            // （T05 录制里连 `Working` 行都没有）。这里把上一帧时间清掉，
            // 让循环顶部立刻满足 `render_ready`、先画一帧再继续处理本批事件。
            if matches!(event, TuiEvent::Working(true)) {
                last_draw = None;
            }
            if matches!(event, TuiEvent::CtrlO) {
                needs_expanded_rerender = true;
                // ctrl+o 改变 `expanded` ⇒ 所有工具行都要重新按新展开态请求
                // （ref `interactive-mode.ts:4401-4417` 对每个子组件 `setExpanded`）。
                tool_row_keys.clear();
                tool_row_no_takeover.clear();
                // 展开/回折会改变"扩展是否接管"的答案，之前"整批无人接管"的结论作废：
                // 补丁型扩展在 `expanded === true` 时回落原生（`tool-render.ts:186-196`），
                // 展开态那一批必然整批返回 null；若据此永久停用请求，回折时就再也要不到
                // 折叠行（F52b 实测：ctrl+o 两次后只剩原生块）。
                tool_row_disabled = false;
            }
            if let TuiEvent::ToolRowRender { id, .. } = &event {
                tool_row_pending.remove(id);
            }
            if let TuiEvent::ToolRowsRendered { rows, failed } = &event {
                // 整批失败的 id 要从去重表里移除，下一轮重试。
                let mut failed_ids: std::collections::BTreeSet<&str> =
                    std::collections::BTreeSet::new();
                for id in failed {
                    failed_ids.insert(id.as_str());
                    tool_row_keys.remove(id);
                    tool_row_no_takeover.remove(id);
                }
                let had_current = rows.iter().any(|(id, _)| tool_row_keys.contains_key(id));
                let mut any = false;
                for (id, lines) in rows {
                    tool_row_pending.remove(id);
                    if lines.is_some() {
                        any = true;
                        tool_row_no_takeover.remove(id);
                    } else if !failed_ids.contains(id.as_str()) {
                        if let Some(key) = tool_row_keys.get(id).copied() {
                            tool_row_no_takeover.insert(id.clone(), key);
                        }
                    }
                }
                // 整批都没人接管 ⇒ 关掉本会话的工具行请求（与"没有扩展"逐字节一致）。
                // **展开态除外**：补丁型扩展在展开态一律回落原生（`tool-render.ts:186-196`
                // 的 `if (this.expanded === true) return undefined`），那是预期行为，
                // 不能据此认定"没有扩展接管"——否则回折后再也要不到折叠行（F52b 实测）。
                // 超时/协议失败（failed 非空）也不能永久停用：否则一次瞬时失败后，
                // 后续所有工具行都永远停在原生块（只折了前面几行）。
                if !any
                    && failed_ids.is_empty()
                    && had_current
                    && !rows.is_empty()
                    && !state.tools_expanded
                {
                    tool_row_disabled = true;
                }
                if tool_row_pending.is_empty() {
                    tool_row_live_deadline = None;
                }
            }
            // **overlay 组件**（`ctx.ui.custom(..., {overlay:true})`）同样吃键盘：
            // ref 的 overlay 默认捕获焦点（除非 `nonCapturing`），按键转给组件、
            // 不进编辑器。此前 overlay 只画不管输入 ⇒ 对话框类组件收不到任何键。
            if state.overlay_captures_input() {
                if let Some(key) = custom_component_input(&event) {
                    // 渲染宽度用**解析后的盒宽**（与打开/重排一致；ref 每帧按盒宽渲染）。
                    let overlay_width = state.overlay_lines.as_ref().map_or(cols, |lines| {
                        resolve_overlay_layout(
                            state.overlay_options.as_ref(),
                            lines.len(),
                            cols,
                            rows,
                        )
                        .width
                    });
                    if let Some(response) = crate::ext_tools::custom_input(&key, overlay_width) {
                        let closed = response
                            .get("closed")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false);
                        if closed {
                            state.overlay_lines = None;
                            state.overlay_options = None;
                        } else if let Some(lines) = response.get("lines").and_then(|v| v.as_array())
                        {
                            let lines: Vec<String> = lines
                                .iter()
                                .map(|line| line.as_str().unwrap_or_default().to_string())
                                .collect();
                            state.overlay_lines = Some(lines);
                        }
                        dirty = true;
                        continue;
                    }
                    // 组件已结束（例如异步 done 已清理 activeCustom，或宿主调用超时）：
                    // 不能继续把面板留在屏幕上吞键。清掉后让本次按键继续走编辑器。
                    state.overlay_lines = None;
                    state.overlay_options = None;
                    dirty = true;
                }
            }
            // 扩展 UI 询问挂起时，按键只服务于面板（ref `extension-selector.ts:96-112`）。
            // 扩展自定义面板（`ctx.ui.custom`）：按键原样转发给扩展组件，
            // 由组件决定重绘/关闭（ref `types.ts:201-215`、`interactive-mode.ts:2858-2900`）。
            if state.custom_lines.is_some() {
                if let Some(key) = custom_component_input(&event) {
                    if let Some(response) = crate::ext_tools::custom_input(&key, cols) {
                        if response
                            .get("closed")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false)
                        {
                            state.custom_lines = None;
                            state.close_panel();
                        } else if let Some(lines) = response.get("lines").and_then(|v| v.as_array())
                        {
                            let lines: Vec<String> = lines
                                .iter()
                                .map(|line| line.as_str().unwrap_or_default().to_string())
                                .collect();
                            state.custom_lines = Some(lines.clone());
                            state.open_panel(pi_tui::PanelPlacement::BelowEditor, lines);
                        }
                        dirty = true;
                        continue;
                    }
                    // 组件已结束（异步 done / 远端竞速胜出 / 宿主超时）：收起面板并让
                    // 当前按键继续走编辑器，否则 `custom_lines` 会永久吞掉后续输入。
                    state.custom_lines = None;
                    state.close_panel();
                    dirty = true;
                }
            }
            if let Some(ask) = ext_ask.as_mut() {
                let mut answered = false;
                let mut changed = false;
                let mut consumed = false;
                match &event {
                    TuiEvent::HistoryPrev | TuiEvent::Char('k') if ask.kind == "select" => {
                        ask.selected = ask.selected.saturating_sub(1);
                        changed = true;
                    }
                    TuiEvent::HistoryNext | TuiEvent::Char('j') if ask.kind == "select" => {
                        if ask.selected + 1 < ask.options.len() {
                            ask.selected += 1;
                        }
                        changed = true;
                    }
                    TuiEvent::Enter => {
                        let value = match ask.kind.as_str() {
                            "select" => ask
                                .options
                                .get(ask.selected)
                                .map(|option| serde_json::json!(option))
                                .unwrap_or(serde_json::Value::Null),
                            "confirm" => serde_json::json!(true),
                            _other => serde_json::json!(ask.buffer),
                        };
                        ask.answer(value);
                        answered = true;
                    }
                    TuiEvent::Escape | TuiEvent::Quit => {
                        let value = if ask.kind == "confirm" {
                            serde_json::json!(false)
                        } else {
                            serde_json::Value::Null
                        };
                        ask.answer(value);
                        answered = true;
                    }
                    TuiEvent::Char(ch) if ask.kind == "input" => {
                        ask.buffer.push(*ch);
                        changed = true;
                    }
                    TuiEvent::Backspace if ask.kind == "input" => {
                        ask.buffer.pop();
                        changed = true;
                    }
                    // 多行编辑：普通字符与退格；`alt+enter`/`ctrl+j` 插入换行
                    // （ref `tui.input.newLine` 的键位，`keybindings.ts`）。
                    TuiEvent::Char(ch) if ask.kind == "editor" => {
                        ask.buffer.push(*ch);
                        changed = true;
                    }
                    TuiEvent::Backspace if ask.kind == "editor" => {
                        ask.buffer.pop();
                        changed = true;
                    }
                    TuiEvent::Paste(text) => {
                        consumed = true;
                        match ask.kind.as_str() {
                            "input" => {
                                let clean = text
                                    .replace("\r\n", "")
                                    .replace(['\r', '\n'], "")
                                    .replace('\t', "    ");
                                ask.buffer.push_str(&clean);
                                changed = true;
                            }
                            "editor" => {
                                let clean = text
                                    .replace("\r\n", "\n")
                                    .replace('\r', "\n")
                                    .replace('\t', "    ");
                                ask.buffer.push_str(&clean);
                                changed = true;
                            }
                            _other => {}
                        }
                    }
                    TuiEvent::Newline if ask.kind == "editor" => {
                        ask.buffer.push('\n');
                        changed = true;
                    }
                    // `ctrl+g` 外部编辑器（ref `extension-editor.ts:124-128` 的
                    // `app.editor.external` → `handleOpenExternalEditor`）：与主编辑器同一条
                    // "交还终端 → 起编辑器 → 回来重画"的路径，改的是面板里的多行缓冲。
                    TuiEvent::ExternalEditor if ask.kind == "editor" => {
                        let command = std::fs::read_to_string(parts.as_ref().map_or_else(
                            || state.agent_dir.join("settings.json"),
                            |parts| parts.agent_dir.join("settings.json"),
                        ))
                        .ok()
                        .and_then(|text| crate::settings::parse(&text).ok())
                        .map_or_else(
                            || crate::settings::Settings::default().external_editor_command(),
                            |settings| settings.external_editor_command(),
                        );
                        {
                            use std::io::Write as _;
                            let stop = pi_tui::diff::before_terminal_stop(&diff_state);
                            let mut stdout = std::io::stdout();
                            let _ = stdout.write_all(stop.as_bytes());
                            let _ = stdout.flush();
                        }
                        guard.restore();
                        let edited =
                            crate::external_editor::edit_in_external_editor(&command, &ask.buffer);
                        guard = TerminalGuard::new()?;
                        diff_state.force_clear = true;
                        if let Ok(Some(text)) = edited {
                            ask.buffer = text;
                        }
                        changed = true;
                    }
                    _other => {}
                }
                let ask_consumed = answered || changed || consumed;
                // **其余事件不能吞掉**：例如 `Working(false)` 若在这里被 `continue` 掉，
                // `state.working` 会一直为真、spinner 永久空转（实测 T89 偶发 128 KB 假不同）。
                if answered {
                    // ref `:547-560`：最外层询问结束时派发 `ui_prompt_end`，
                    // `kind`/`title` 取 start 时记下的那个。
                    crate::ext_tools::emit_ui_prompt(&ask.kind, Some(ask.title.as_str()), false);
                    ext_ask = None;
                    state.close_panel();
                    dirty = true;
                } else if changed {
                    // 只有面板内容变化才重绘：无关事件也重绘会造成"输出风暴"
                    // （实测：同场景某次跑了 249 KB、末帧被截断 ⇒ 与 golden 假不同）。
                    let lines = ask.lines();
                    state.open_panel(pi_tui::PanelPlacement::BelowEditor, lines);
                    dirty = true;
                }
                if ask_consumed {
                    continue;
                }
            }
            // `/thinking` 选择器里的 `ctrl+s` = "设为默认"（ref 选择器提示行
            // `Enter to select · Ctrl+S to set as default`；`interactive-mode.ts:5012-5030`
            // 的 `onSelectAsDefault` → `selectThinkingLevel(level, true)` → 状态行
            // `Default thinking level: <level>`）。
            if matches!(event, TuiEvent::CtrlS) {
                if let Some(SelectorUi::Thinking(sel)) = selector.as_ref() {
                    if let Some(level) = sel.selected_level() {
                        if let Some(parts_ref) = parts.as_ref() {
                            let _ = crate::settings::persist_setting(
                                &parts_ref.agent_dir,
                                "defaultThinkingLevel",
                                serde_json::Value::String(level.clone()),
                            );
                            if let Some(writer) = parts_ref.writer.as_ref() {
                                if let Ok(mut guard) = writer.lock() {
                                    let _ = guard.append_thinking_level_change(&level);
                                }
                            }
                        }
                        state.thinking_level.clone_from(&level);
                        let _ = apply(
                            &mut state,
                            TuiEvent::Status(format!("Default thinking level: {level}")),
                        );
                        selector = None;
                        state.close_panel();
                        dirty = true;
                        continue;
                    }
                }
            }
            // P7-7a：`/model` 选择器打开时，按键先交给选择器（ref `model-selector.ts:370-405`
            // 的 `handleInput`：先 Tab/上下/Enter/Esc/Ctrl+S，其余**全部**进搜索框）。
            if let Some(open_selector) = selector.as_mut() {
                // `/scoped-models` 面板的**专用按键**（ref `scoped-models-selector.ts:299-365`）：
                // 空格切换、ctrl+a 全开、ctrl+x 全关、alt+↑/↓ 重排、ctrl+s 落盘。
                //
                // 必须在通用 `match &event` **之前**拦：`ctrl+a` 在别处是 `LineStart`、
                // `ctrl+x` 是 `CtrlX`（复制最后一条助手消息）、`ctrl+s` 是选择器排序键。
                if let SelectorUi::ScopedModels(sel) = open_selector {
                    use pi_tui::TuiEvent as E;
                    let handled = match &event {
                        // **Enter 切换**（ref `:331-341` 用 `tui.select.confirm`，默认 `enter`）。
                        // 上一版把空格当切换键，与 TS 实测不符：空格会落进搜索框（`:406-408`）。
                        E::Enter => {
                            sel.toggle_selected();
                            true
                        }
                        // `ctrl+p` → `app.models.toggleProvider`（ref `:364-382`）。
                        // 输入层把它当 Ctrl+P（平时是模型循环）；面板打开时按面板语义用。
                        E::CtrlP => {
                            sel.toggle_provider();
                            true
                        }
                        // `ctrl+a` → `app.models.enableAll`（ref `keybindings.ts:190-193`）；
                        // 输入层把它当成 `LineStart`，这里按面板语义复用。
                        // 搜索框非空时只作用于过滤结果（ref `:345-352`）。
                        E::LineStart => {
                            sel.enable_all();
                            true
                        }
                        // `ctrl+x` → `app.models.clearAll`（`:355-362`）。
                        E::CtrlX => {
                            sel.clear_all();
                            true
                        }
                        // `alt+↑/↓` → `app.models.reorderUp/Down`（`:198-205`）。
                        // 输入层目前把 alt+方向键映射为 `CtrlLeft/CtrlRight`（见 `input.rs`），
                        // 这里按面板语义复用；若无映射则不会到达。
                        E::CtrlLeft => {
                            sel.reorder_selected(-1);
                            true
                        }
                        E::CtrlRight => {
                            sel.reorder_selected(1);
                            true
                        }
                        // `alt+↓` → `app.models.reorderDown`（ref `keybindings.ts:202-205`）。
                        // 这是 ref 的**默认键**；此前只有 `ctrl+left/right` 能重排，
                        // 按下 ref 的默认键会落到别处（`alt+up` 还是"取回排队消息"）。
                        E::ReorderDown => {
                            sel.reorder_selected(1);
                            true
                        }
                        // `ctrl+s` → `app.models.save`（`:186-189`）：**真的写进**
                        // settings.json 的 `enabledModels`（ref `showModelsSelector` 的
                        // `onPersist` 调 `settingsManager.setEnabledModels`）。
                        // `None`（全启用）⇒ 删除该键（不写"列出全部"的显式列表，
                        // 否则以后新增的模型不会自动进循环）。
                        E::CtrlS => {
                            if let Some(parts) = parts.as_ref() {
                                let value = match &sel.enabled {
                                    None => serde_json::Value::Null,
                                    Some(list) => serde_json::Value::Array(
                                        list.iter()
                                            .map(|id| serde_json::Value::String(id.clone()))
                                            .collect(),
                                    ),
                                };
                                let outcome = if value.is_null() {
                                    crate::settings::remove_setting(
                                        &parts.agent_dir,
                                        "enabledModels",
                                    )
                                } else {
                                    crate::settings::persist_setting(
                                        &parts.agent_dir,
                                        "enabledModels",
                                        value,
                                    )
                                };
                                sel.persisted = outcome.is_ok();
                            }
                            true
                        }
                        _other => false,
                    };
                    // 其余按键**全部进搜索框**（ref `:406-408` 的 fallthrough）。
                    // 只对 ScopedModels 生效：别的选择器（`/model`、`/resume`）有自己的
                    // 搜索/过滤路径，不能被这里抢走。
                    let handled = if handled {
                        true
                    } else {
                        match &event {
                            E::Char(ch) => {
                                sel.push_search(*ch);
                                true
                            }
                            E::Backspace => sel.pop_search(),
                            // 上下/翻页/重排之外的编辑键在面板里无意义，吞掉避免漏进编辑器。
                            E::CursorLeft
                            | E::CursorRight
                            | E::LineStart
                            | E::LineEnd
                            | E::Delete
                            | E::Tab => true,
                            _other => false,
                        }
                    };
                    if handled {
                        // **每次改动都同步到共享槽**（ref `scoped-models-selector.ts:250-270`
                        // 的 `onChange`：面板里的改动立刻影响 Ctrl+P，不必等 `ctrl+s` 落盘）。
                        // 少了这一步时，面板里勾选的模型只在写 settings 后、下次启动才生效——
                        // 真机上表现为"面板里改了、Ctrl+P 还是老样子"。
                        if let SelectorUi::ScopedModels(sel) = &*open_selector {
                            if let Some(parts) = parts.as_ref() {
                                if let Ok(mut guard) = parts.scoped_models.lock() {
                                    *guard = sel.enabled.clone();
                                }
                                let enabled = sel.enabled.clone().unwrap_or_default();
                                let available_json: Vec<serde_json::Value> = parts
                                    .all_available_models
                                    .iter()
                                    .map(|choice| {
                                        serde_json::json!({
                                            "id": choice.id,
                                            "provider": choice.provider,
                                            "name": choice.name,
                                            "reasoning": crate::list_models::model_is_reasoning(
                                                &state.agent_dir,
                                                &choice.provider,
                                                &choice.id,
                                            ),
                                        })
                                    })
                                    .collect();
                                let scoped_json: Vec<serde_json::Value> = if enabled.is_empty() {
                                    Vec::new()
                                } else {
                                    parts
                                        .all_available_models
                                        .iter()
                                        .filter(|choice| {
                                            enabled.iter().any(|id| {
                                                id == &format!(
                                                    "{}/{}",
                                                    choice.provider, choice.id
                                                )
                                            })
                                        })
                                        .map(|choice| {
                                            serde_json::json!({
                                                "model": {
                                                    "id": choice.id,
                                                    "provider": choice.provider,
                                                    "name": choice.name,
                                                    "reasoning": crate::list_models::model_is_reasoning(
                                                        &state.agent_dir,
                                                        &choice.provider,
                                                        &choice.id,
                                                    ),
                                                }
                                            })
                                        })
                                        .collect()
                                };
                                crate::ext_tools::set_ctx_models(&available_json, &scoped_json);
                            }
                        }
                        {
                            let palette = pi_tui::theme::Palette::of(&pi_tui::theme::resolve(
                                &state.theme_name,
                            ));
                            open_below_editor_panel(&mut state, open_selector.lines(), &palette);
                        }
                        dirty = true;
                        continue;
                    }
                }
                // `/trust` 面板（ref `trust-selector.ts:110-135`）：↑↓/`k`/`j` 导航、
                // Enter 保存、Esc 取消。**必须在通用 Enter/Esc 之前拦**：
                // 通用 Enter 是"确认并提交编辑器内容"，这里要落盘信任决定。
                if let SelectorUi::Trust(sel) = open_selector {
                    use pi_tui::TuiEvent as E;
                    let mut handled = true;
                    match &event {
                        E::Char('k') => sel.move_up(),
                        E::Char('j') => sel.move_down(),
                        // Enter 保存（ref `:124-129`）：把选项的 updates 写进 trust.json。
                        E::Enter => {
                            if let Some(option) = sel.selected_option() {
                                let outcome = if option.updates.is_empty() {
                                    // "this session only" 选项不落盘（ref `updates: []`）。
                                    Ok(())
                                } else {
                                    let agent_dir = state.agent_dir.clone();
                                    pi_core::trust::TrustStore::new(&agent_dir)
                                        .set_many(&option.updates)
                                };
                                match outcome {
                                    Ok(()) => {
                                        // ref 的状态行原文（`interactive-mode.ts:5170`）：
                                        // 明确说明"重启后生效"。
                                        let _ = apply(
                                            &mut state,
                                            TuiEvent::Status(format!(
                                                "Saved trust decision: {}. Restart pi for this to take effect.",
                                                if option.trusted { "trusted" } else { "untrusted" }
                                            )),
                                        );
                                        selector = None;
                                        state.close_panel();
                                        dirty = true;
                                        continue;
                                    }
                                    Err(error) => {
                                        let _ = apply(
                                            &mut state,
                                            TuiEvent::Status(format!(
                                                "Failed to save the trust decision: {error}"
                                            )),
                                        );
                                    }
                                }
                            }
                        }
                        _other => handled = false,
                    }
                    if handled {
                        {
                            let palette = pi_tui::theme::Palette::of(&pi_tui::theme::resolve(
                                &state.theme_name,
                            ));
                            open_below_editor_panel(&mut state, open_selector.lines(), &palette);
                        }
                        dirty = true;
                        continue;
                    }
                }
                match &event {
                    // 已在上面单独处理（清缓存、置脏），不会走到这里；列出来只为穷尽匹配。
                    TuiEvent::ExtensionUiInvalidate => continue,
                    // 选择器打开时也可能收到 provider 错误（后台回合还在跑）：
                    // 这类非按键事件**照常进会话区**，不参与选择器的按键分派。
                    TuiEvent::BackTab => {
                        // `/thinking` 选择器里 shift+tab 与 tab 同义（上下移动）；
                        // 其它选择器忽略这个键。
                        // 选择器内部的上下移动由  负责；这里只吞掉该键。
                        dirty = true;
                        continue;
                    }
                    TuiEvent::ExtensionNotice { .. }
                    | TuiEvent::ExtensionStatus { .. }
                    | TuiEvent::ToolsExpanded(_)
                    | TuiEvent::FollowUp
                    | TuiEvent::Dequeue
                    | TuiEvent::PasteImage
                    | TuiEvent::ExtensionLabels(_)
                    | TuiEvent::SkillLabels(_)
                    | TuiEvent::ExtensionPaths(_)
                    | TuiEvent::ExtensionCommands(_)
                    | TuiEvent::UiRenderDone
                    | TuiEvent::ExtensionIssues(_)
                    | TuiEvent::FooterOverride(_)
                    | TuiEvent::HeaderOverride(_)
                    | TuiEvent::Title(_)
                    | TuiEvent::CustomOpen(_)
                    | TuiEvent::CustomClose
                    | TuiEvent::OverlayOpen(..)
                    | TuiEvent::ExtensionWidget { .. }
                    | TuiEvent::ToolRowRender { .. }
                    | TuiEvent::ToolRowsRendered { .. }
                    | TuiEvent::AssistantNotice(_)
                    | TuiEvent::ThemeName(_)
                    | TuiEvent::ClearStatus
                    | TuiEvent::CtrlZ
                    | TuiEvent::ExternalEditor
                    | TuiEvent::JumpForward
                    | TuiEvent::JumpBackward
                    | TuiEvent::JumpTo(_)
                    | TuiEvent::AltScroll { .. }
                    | TuiEvent::Mouse { .. }
                    | TuiEvent::AltSearchInput(_)
                    | TuiEvent::AltSearchBackspace
                    | TuiEvent::ReorderDown
                    | TuiEvent::Reload
                    | TuiEvent::Invalidate
                    | TuiEvent::NewSession { .. }
                    // 已在批次开头处理（要回执 + 重放会话区），列出只为穷尽匹配。
                    | TuiEvent::Fork { .. }
                    | TuiEvent::SwitchSession { .. }
                    | TuiEvent::NavigateTree { .. }
                    | TuiEvent::ToolResult { .. }
                    | TuiEvent::RetryState(_)
                    | TuiEvent::AssistantDelta(_)
                    | TuiEvent::ThinkingDelta(_)
                    | TuiEvent::ThinkingLabels(_)
                    | TuiEvent::HiddenThinkingLabel(_)
                    | TuiEvent::WorkingMessage(_)
                    | TuiEvent::Indicator { .. }
                    | TuiEvent::ClearIndicator { .. }
                    | TuiEvent::ContextUsage(_)
                    | TuiEvent::WorkingVisible(_)
                    | TuiEvent::WorkingIndicator { .. }
                    | TuiEvent::SetModel { .. }
                    | TuiEvent::ToolCall { .. }
                    | TuiEvent::BashChunk(_)
                    | TuiEvent::BashDone { .. }
                    | TuiEvent::Usage { .. }
                    | TuiEvent::UsageTotals { .. }
                    | TuiEvent::Status(_)
                    | TuiEvent::BranchSummary(_)
                    | TuiEvent::CompactionSummary { .. }
                    | TuiEvent::CompactionFinished { .. }
                    | TuiEvent::CompactionFailed(_)
                    | TuiEvent::AbortTurn
                    | TuiEvent::Shutdown
                    | TuiEvent::TreeNavigated { .. }
                    | TuiEvent::Working(_)
                    | TuiEvent::RunWorking { .. } => {
                        let _ = apply(&mut state, event.clone());
                        dirty = true;
                        continue;
                    }
                    TuiEvent::PageUp | TuiEvent::PageDown => {
                        // `/resume`：整页跳（ref `session-selector.ts:621-626`，
                        // `tui.select.pageUp/pageDown` 默认键 = pageUp/pageDown）。
                        if let SelectorUi::Resume(sel, cols) = open_selector {
                            if matches!(event, TuiEvent::PageUp) {
                                sel.page_up(crate::settings_selector::ResumeSelector::MAX_VISIBLE);
                            } else {
                                sel.page_down(
                                    crate::settings_selector::ResumeSelector::MAX_VISIBLE,
                                );
                            }
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_resume_panel(&mut state, sel, *cols, &palette);
                            }
                        }
                        dirty = true;
                        continue;
                    }
                    TuiEvent::CursorLeft | TuiEvent::CursorRight
                        if matches!(open_selector, SelectorUi::Tree(_, _)) =>
                    {
                        // ref `:1026-1031`：`←/→` 是**翻页**（按终端行数步进，夹在两端）。
                        if let SelectorUi::Tree(sel, cols) = open_selector {
                            // T61 golden 实测：40 条条目时 40→25→10，步进 **15**（= rows/2），
                            // 即这里的翻页是**半页**（ref `:1026-1031` 用 maxVisibleLines，
                            // 而组件实际拿到的是可用高度的一半）。
                            let step = rows / 2;
                            if matches!(event, TuiEvent::CursorLeft) {
                                sel.page_up(step);
                            } else {
                                sel.page_down(step);
                            }
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_resume_panel(&mut state, sel, *cols, &palette);
                            }
                            dirty = true;
                        }
                        continue;
                    }
                    TuiEvent::CtrlLeft
                    | TuiEvent::CtrlRight
                    | TuiEvent::CursorWordLeft
                    | TuiEvent::CursorWordRight
                        if matches!(open_selector, SelectorUi::Tree(_, _)) =>
                    {
                        // ref `:1010-1025`：`ctrl+left/right` 与 `alt+left/right`
                        // 都是 foldOrUp/unfoldOrDown（默认键列表同时含两者）。
                        if let SelectorUi::Tree(sel, cols) = open_selector {
                            if matches!(event, TuiEvent::CtrlLeft | TuiEvent::CursorWordLeft) {
                                sel.fold_or_up();
                            } else {
                                sel.unfold_or_down();
                            }
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_resume_panel(&mut state, sel, *cols, &palette);
                            }
                            dirty = true;
                        }
                        continue;
                    }
                    TuiEvent::CtrlO
                    | TuiEvent::CtrlShiftO
                    | TuiEvent::CtrlShiftP
                    | TuiEvent::CtrlT
                    | TuiEvent::CtrlL
                    | TuiEvent::CtrlD
                    | TuiEvent::LineStart
                    | TuiEvent::DeleteToLineStart
                        if matches!(open_selector, SelectorUi::Tree(_, _)) =>
                    {
                        // `/tree` 的过滤键（ref `core/keybindings.ts:210-231`）：
                        // `ctrl+o` 循环、`ctrl+t` no-tools、`ctrl+u` user-only、
                        // `ctrl+l` labeled-only、`ctrl+a` all、`ctrl+d` 回默认。
                        if let SelectorUi::Tree(sel, cols) = open_selector {
                            match &event {
                                TuiEvent::CtrlO => sel.cycle_filter(),
                                TuiEvent::CtrlShiftO => sel.cycle_filter_back(),
                                TuiEvent::CtrlT => sel
                                    .set_filter(crate::settings_selector::TreeFilterMode::NoTools),
                                TuiEvent::DeleteToLineStart => sel
                                    .set_filter(crate::settings_selector::TreeFilterMode::UserOnly),
                                TuiEvent::CtrlL => sel.set_filter(
                                    crate::settings_selector::TreeFilterMode::LabeledOnly,
                                ),
                                TuiEvent::LineStart => {
                                    sel.set_filter(crate::settings_selector::TreeFilterMode::All)
                                }
                                TuiEvent::CtrlD => sel.reset_filter(),
                                TuiEvent::Char(_)
                                | TuiEvent::ThemeName(_)
                                | TuiEvent::ExtensionUiInvalidate
                                | TuiEvent::ToolRowRender { .. }
                                | TuiEvent::ToolRowsRendered { .. }
                                | TuiEvent::CtrlP
                                | TuiEvent::CtrlShiftP
                                | TuiEvent::CtrlS
                                | TuiEvent::CtrlN
                                | TuiEvent::CtrlR
                                | TuiEvent::CtrlLeft
                                | TuiEvent::CtrlRight
                                | TuiEvent::CtrlX
                                | TuiEvent::ExternalEditor
                                | TuiEvent::JumpForward
                                | TuiEvent::JumpBackward
                                | TuiEvent::JumpTo(_)
                                | TuiEvent::AltScroll { .. }
                                | TuiEvent::Mouse { .. }
                                | TuiEvent::AltSearchInput(_)
                                | TuiEvent::AltSearchBackspace
                                | TuiEvent::ReorderDown
                                | TuiEvent::Reload
                                | TuiEvent::Invalidate
                                | TuiEvent::NewSession { .. }
                                | TuiEvent::Fork { .. }
                                | TuiEvent::SwitchSession { .. }
                                | TuiEvent::NavigateTree { .. }
                                | TuiEvent::ThinkingLabels(_)
                                | TuiEvent::HiddenThinkingLabel(_)
                                | TuiEvent::SetEditorText { .. }
                                | TuiEvent::WorkingMessage(_)
                                | TuiEvent::Indicator { .. }
                                | TuiEvent::ClearIndicator { .. }
                                | TuiEvent::ContextUsage(_)
                                | TuiEvent::WorkingVisible(_)
                                | TuiEvent::WorkingIndicator { .. }
                                | TuiEvent::SetModel { .. }
                                | TuiEvent::Backspace
                                | TuiEvent::Enter
                                | TuiEvent::Escape
                                | TuiEvent::CursorLeft
                                | TuiEvent::CursorRight
                                | TuiEvent::LineEnd
                                | TuiEvent::Delete
                                | TuiEvent::DeleteToLineEnd
                                | TuiEvent::DeleteWordBackward
                                | TuiEvent::DeleteWordForward
                                | TuiEvent::Undo
                                | TuiEvent::Yank
                                | TuiEvent::YankPop
                                | TuiEvent::Tab
                                | TuiEvent::BackTab
                                | TuiEvent::Newline
                                | TuiEvent::HistoryPrev
                                | TuiEvent::HistoryNext
                                | TuiEvent::PageUp
                                | TuiEvent::PageDown
                                | TuiEvent::ExtensionNotice { .. }
                                | TuiEvent::ExtensionStatus { .. }
                                | TuiEvent::ToolsExpanded(_)
                                | TuiEvent::FollowUp
                                | TuiEvent::Dequeue
                                | TuiEvent::PasteImage
                                | TuiEvent::CtrlBackspace
                                | TuiEvent::ExtensionLabels(_)
                                | TuiEvent::SkillLabels(_)
                                | TuiEvent::ExtensionPaths(_)
                                | TuiEvent::ExtensionCommands(_)
                                | TuiEvent::UiRenderDone
                                | TuiEvent::ExtensionIssues(_)
                                | TuiEvent::FooterOverride(_)
                                | TuiEvent::HeaderOverride(_)
                                | TuiEvent::Title(_)
                                | TuiEvent::CustomOpen(_)
                                | TuiEvent::CustomClose
                                | TuiEvent::CompactionSummary { .. }
                                | TuiEvent::CompactionFinished { .. }
                                | TuiEvent::CompactionFailed(_)
                                | TuiEvent::AbortTurn
                                | TuiEvent::Shutdown
                                | TuiEvent::TreeNavigated { .. }
                                | TuiEvent::OverlayOpen(..)
                                | TuiEvent::ExtensionWidget { .. }
                                | TuiEvent::Clear
                                | TuiEvent::Paste(_)
                                | TuiEvent::Quit
                                | TuiEvent::AssistantNotice(_)
                                | TuiEvent::ClearStatus
                                | TuiEvent::CtrlZ
                                | TuiEvent::ToolResult { .. }
                                | TuiEvent::RetryState(_)
                                | TuiEvent::AssistantDelta(_)
                                | TuiEvent::ThinkingDelta(_)
                                | TuiEvent::CursorWordLeft
                                | TuiEvent::CursorWordRight
                                | TuiEvent::ToolCall { .. }
                                | TuiEvent::BashChunk(_)
                                | TuiEvent::BashDone { .. }
                                | TuiEvent::Usage { .. }
                                | TuiEvent::UsageTotals { .. }
                                | TuiEvent::Status(_)
                                | TuiEvent::BranchSummary(_)
                                | TuiEvent::Working(_)
                                | TuiEvent::RunWorking { .. } => {}
                            }
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_resume_panel(&mut state, sel, *cols, &palette);
                            }
                            dirty = true;
                        }
                        continue;
                    }
                    TuiEvent::Char('T') if matches!(open_selector, SelectorUi::Tree(_, _)) => {
                        // ref `:1098`：`shift+t` 切换"显示标签时间戳"。
                        if let SelectorUi::Tree(sel, cols) = open_selector {
                            sel.toggle_label_timestamps();
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_resume_panel(&mut state, sel, *cols, &palette);
                            }
                            dirty = true;
                        }
                        continue;
                    }
                    TuiEvent::Char('L') if matches!(open_selector, SelectorUi::Tree(_, _)) => {
                        // ref `tree-selector.ts:1279-1311`：`shift+l` 打开标签输入。
                        pending_label_target = if let SelectorUi::Tree(sel, _) = open_selector {
                            let visible = sel.visible_indices();
                            visible
                                .get(sel.selected)
                                .map(|index| sel.rows[*index].id.clone())
                        } else {
                            None
                        };
                        let input = crate::settings_selector::LabelInput::new();
                        state.open_panel(pi_tui::PanelPlacement::BelowEditor, input.lines(cols));
                        selector = Some(SelectorUi::Label(input, cols));
                        dirty = true;
                        continue;
                    }
                    // `/resume` 的**搜索框输入**（ref `session-selector.ts:292/333` 的
                    // `searchInput`，未识别的按键全部转给它）：字符追加、
                    // Backspace 删字符；`ctrl+backspace` 的删词见下面的删除分支。
                    TuiEvent::Char(ch)
                        if matches!(open_selector, SelectorUi::Resume(sel, _) if sel.rename.is_none() && !sel.confirming_delete)
                            && !ch.is_ascii_control() =>
                    {
                        if let SelectorUi::Resume(sel, cols) = open_selector {
                            sel.push_search(*ch);
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_resume_panel(&mut state, sel, *cols, &palette);
                            }
                            dirty = true;
                        }
                        continue;
                    }
                    TuiEvent::Backspace if matches!(open_selector, SelectorUi::Resume(sel, _) if sel.rename.is_none() && !sel.confirming_delete) =>
                    {
                        if let SelectorUi::Resume(sel, cols) = open_selector {
                            sel.pop_search();
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_resume_panel(&mut state, sel, *cols, &palette);
                            }
                            dirty = true;
                        }
                        continue;
                    }
                    // `ctrl+d`（`app.session.delete`）与 `ctrl+backspace`
                    // （`app.session.deleteNoninvasive`）在这里**同一条路径**：
                    // ref `session-selector.ts:599-608` 的差别只在"搜索框非空时
                    // deleteNoninvasive 转给输入框"，而 pi-rs 的 `/resume` 还没有搜索框
                    // （ref 有 `searchInput`，`:292`），前置条件恒成立 ⇒ 行为相同。
                    // 搜索框部分登记在 LIMITATIONS。
                    TuiEvent::CtrlD | TuiEvent::CtrlBackspace
                        if matches!(
                            open_selector,
                            SelectorUi::Resume(sel, _) if !sel.confirming_delete
                        ) =>
                    {
                        // ref `:543-557`：`ctrl+d` 先进入**确认态**（确认态里其它键一律忽略）。
                        if let SelectorUi::Resume(sel, cols) = open_selector {
                            // `ctrl+backspace` 在**搜索框非空**时转给输入框删一个词，
                            // 不进入删除确认（ref `session-selector.ts:599-608`）。
                            if matches!(event, TuiEvent::CtrlBackspace) && !sel.search.is_empty() {
                                sel.pop_search_word();
                                {
                                    let palette = pi_tui::theme::Palette::of(
                                        &pi_tui::theme::resolve(&state.theme_name),
                                    );
                                    open_resume_panel(&mut state, sel, *cols, &palette);
                                }
                                dirty = true;
                                continue;
                            }
                            sel.enter_delete_confirm();
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_resume_panel(&mut state, sel, *cols, &palette);
                            }
                            dirty = true;
                        }
                        continue;
                    }
                    // **重命名模式优先**（ref `session-selector.ts:885-900`）：进入后整块
                    // 替换成 `Rename Session` 面板，所有按键只服务输入框——
                    // 字符追加、Backspace 删除、Enter 保存、Esc 取消。
                    //
                    // 此前只实现了"进入模式"，没有输入/保存/取消：`ctrl+r` 之后敲字不进输入框、
                    // 回车也不落盘，等于一个死状态（渲染出来像个可用的输入框）。
                    TuiEvent::Char(_)
                    | TuiEvent::Backspace
                    | TuiEvent::Enter
                    | TuiEvent::Escape
                        if matches!(&open_selector, SelectorUi::Resume(sel, _) if sel.rename.is_some()) =>
                    {
                        let SelectorUi::Resume(sel, cols) = open_selector else {
                            dirty = true;
                            continue;
                        };
                        let mut saved: Option<(std::path::PathBuf, String)> = None;
                        match &event {
                            TuiEvent::Char(ch) => sel.rename_push(*ch),
                            TuiEvent::Backspace => sel.rename_pop(),
                            TuiEvent::Escape => sel.exit_rename(),
                            TuiEvent::Enter => {
                                // ref `:910-916`：`value.trim()`；空值**不保存**（直接返回，
                                // 留在重命名模式里——ref 的 `if (!next) return`）。
                                let next =
                                    sel.rename.clone().unwrap_or_default().trim().to_string();
                                if next.is_empty() {
                                    dirty = true;
                                    continue;
                                }
                                if let Some(path) = sel.selected_path() {
                                    saved = Some((path, next));
                                }
                            }
                            _other => {}
                        }
                        // 落盘：往目标会话文件追加一条 `session_info`（与 `/name` 同一机制）。
                        if let Some((path, requested)) = saved {
                            let outcome =
                                crate::session_writer::append_session_info_to(&path, &requested);
                            match outcome {
                                Ok(saved_name) => {
                                    let sessions_dir =
                                        parts.as_ref().map(|parts| parts.session_dir.clone());
                                    if let Some(dir) = sessions_dir {
                                        sel.sessions =
                                            crate::settings_selector::scan_sessions(&dir);
                                        sel.clamp_selection();
                                    }
                                    sel.exit_rename();
                                    let _ = apply(
                                        &mut state,
                                        TuiEvent::Status(format!(
                                            "Renamed session to: {saved_name}"
                                        )),
                                    );
                                }
                                Err(error) => {
                                    let _ = apply(
                                        &mut state,
                                        TuiEvent::Status(format!(
                                            "Failed to rename session: {error}"
                                        )),
                                    );
                                }
                            }
                        }
                        {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_resume_panel(&mut state, sel, *cols, &palette);
                            }
                        dirty = true;
                        continue;
                    }
                    // 无守卫的兜底：`CtrlBackspace`（`deleteNoninvasive`）在非 `/resume`
                    // 面板里没有绑定，吞掉即可。**必须无守卫**——带守卫的分支不计入
                    // 穷尽性检查（编译器提示原文："match arms with guards don't count
                    // towards exhaustivity"），少了它这个 match 报不完备。
                    TuiEvent::CtrlBackspace => {
                        dirty = true;
                        continue;
                    }
                    TuiEvent::CtrlR if matches!(open_selector, SelectorUi::Resume(_, _)) => {
                        // ref `session-selector.ts:885-896`：`ctrl+r` 进入重命名模式。
                        if let SelectorUi::Resume(sel, cols) = open_selector {
                            sel.enter_rename();
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_resume_panel(&mut state, sel, *cols, &palette);
                            }
                            dirty = true;
                        }
                        continue;
                    }
                    TuiEvent::CtrlP if matches!(open_selector, SelectorUi::Resume(_, _)) => {
                        // ref `app.session.togglePath`：`ctrl+p` 切换 `path (off|on)`。
                        if let SelectorUi::Resume(sel, cols) = open_selector {
                            sel.toggle_path();
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_resume_panel(&mut state, sel, *cols, &palette);
                            }
                            dirty = true;
                        }
                        continue;
                    }
                    TuiEvent::CtrlN if matches!(open_selector, SelectorUi::Resume(_, _)) => {
                        // ref `app.session.toggleNamedFilter`：`ctrl+n` 切换 `Name: All|Named`。
                        if let SelectorUi::Resume(sel, cols) = open_selector {
                            sel.toggle_named();
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_resume_panel(&mut state, sel, *cols, &palette);
                            }
                            dirty = true;
                        }
                        continue;
                    }
                    TuiEvent::CtrlS if matches!(open_selector, SelectorUi::Resume(_, _)) => {
                        // ref `app.session.toggleSort`：`Sort: Threaded ↔ Recent`。
                        if let SelectorUi::Resume(sel, cols) = open_selector {
                            sel.toggle_sort();
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_resume_panel(&mut state, sel, *cols, &palette);
                            }
                            dirty = true;
                        }
                        continue;
                    }
                    TuiEvent::Char(ch)
                        if matches!(
                            open_selector,
                            SelectorUi::Summarize(prompt) if prompt.custom.is_some()
                        ) =>
                    {
                        if let SelectorUi::Summarize(prompt) = open_selector {
                            prompt.custom_push(*ch);
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_below_editor_panel(&mut state, prompt.lines(), &palette);
                            }
                        }
                        dirty = true;
                        continue;
                    }
                    TuiEvent::Backspace
                        if matches!(
                            open_selector,
                            SelectorUi::Summarize(prompt) if prompt.custom.is_some()
                        ) =>
                    {
                        if let SelectorUi::Summarize(prompt) = open_selector {
                            prompt.custom_pop();
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_below_editor_panel(&mut state, prompt.lines(), &palette);
                            }
                        }
                        dirty = true;
                        continue;
                    }
                    TuiEvent::Newline
                        if matches!(
                            open_selector,
                            SelectorUi::Summarize(prompt) if prompt.custom.is_some()
                        ) =>
                    {
                        if let SelectorUi::Summarize(prompt) = open_selector {
                            prompt.custom_newline();
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_below_editor_panel(&mut state, prompt.lines(), &palette);
                            }
                        }
                        dirty = true;
                        continue;
                    }
                    TuiEvent::Escape
                        if matches!(
                            open_selector,
                            SelectorUi::Summarize(prompt) if prompt.custom.is_some()
                        ) =>
                    {
                        // Esc 退出自定义输入态、回到三项菜单（ref `:5439-5442` 重新显示选择器）。
                        if let SelectorUi::Summarize(prompt) = open_selector {
                            prompt.exit_custom();
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_below_editor_panel(&mut state, prompt.lines(), &palette);
                            }
                        }
                        dirty = true;
                        continue;
                    }
                    TuiEvent::Char(ch) => {
                        // ref `settings-list.ts:239-243`：搜索框为空时**空格**等于"激活当前条目"，
                        // 不当普通字符塞进搜索框。
                        if *ch == ' ' && matches!(open_selector, SelectorUi::Warnings(_)) {
                            if let SelectorUi::Warnings(submenu) = open_selector {
                                let value = submenu.toggle();
                                if let Some(agent_dir) = agent_dir {
                                    let _ = crate::settings::persist_nested_setting(
                                        agent_dir,
                                        "warnings",
                                        "anthropicExtraUsage",
                                        serde_json::Value::Bool(value),
                                    );
                                }
                                {
                                    let palette = pi_tui::theme::Palette::of(
                                        &pi_tui::theme::resolve(&state.theme_name),
                                    );
                                    open_below_editor_panel(&mut state, submenu.lines(), &palette);
                                }
                            }
                            dirty = true;
                            continue;
                        }
                        if *ch == ' '
                            && matches!(open_selector, SelectorUi::Settings(sel, _) if sel.query.is_empty())
                        {
                            let notice = apply_settings_change(
                                &mut state,
                                open_selector.activate(),
                                agent_dir,
                            );
                            if let Some(message) = notice {
                                let _ = apply(&mut state, TuiEvent::Status(message));
                            }
                            // Theme 是子菜单条目（ref `settings-selector.ts:718-724` 的 `submenu`）：
                            // 进子菜单前先存父列表状态。
                            if let SelectorUi::Settings(parent, cols) = open_selector {
                                match parent.pending_submenu.take() {
                                    Some("theme") => {
                                        let submenu = crate::settings_selector::ThemeSubmenu::new(
                                            // **列出全部可用主题**（内置 + `--theme` 载入的自定义）
                                            // ；此前硬编码两套 ⇒ 自定义主题在界面上看不到。
                                            pi_tui::theme::available_names(),
                                            parent.current_of_theme.clone(),
                                        );
                                        settings_parent = Some((parent.clone(), *cols));
                                        {
                                            let palette = pi_tui::theme::Palette::of(
                                                &pi_tui::theme::resolve(&state.theme_name),
                                            );
                                            open_below_editor_panel(&mut state, submenu.lines(), &palette);
                                        }
                                        selector = Some(SelectorUi::Theme(submenu));
                                        dirty = true;
                                        continue;
                                    }
                                    Some("warnings") => {
                                        let submenu =
                                            crate::settings_selector::WarningsSubmenu::new(true);
                                        settings_parent = Some((parent.clone(), *cols));
                                        {
                                            let palette = pi_tui::theme::Palette::of(
                                                &pi_tui::theme::resolve(&state.theme_name),
                                            );
                                            open_below_editor_panel(&mut state, submenu.lines(), &palette);
                                        }
                                        selector = Some(SelectorUi::Warnings(submenu));
                                        dirty = true;
                                        continue;
                                    }
                                    Some("model-thinking") => {
                                        let submenu =
                                            crate::settings_selector::ModelThinkingSubmenu::new(
                                                model_thinking_entries(
                                                    &state.agent_dir,
                                                    parent.last_provider_id
                                                        .as_deref()
                                                        .unwrap_or("openai-completions"),
                                                    parent.last_model_id
                                                        .as_deref()
                                                        .unwrap_or("mock-model"),
                                                ),
                                            );
                                        settings_parent = Some((parent.clone(), *cols));
                                        {
                                            let palette = pi_tui::theme::Palette::of(
                                                &pi_tui::theme::resolve(&state.theme_name),
                                            );
                                            open_below_editor_panel(&mut state, submenu.lines(), &palette);
                                        }
                                        selector = Some(SelectorUi::ModelThinking(submenu));
                                        dirty = true;
                                        continue;
                                    }
                                    Some(_) | None => {}
                                }
                            }
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_below_editor_panel(
                                    &mut state,
                                    open_selector.lines(),
                                    &palette,
                                );
                            }
                            dirty = true;
                            continue;
                        }
                        open_selector.push(*ch);
                        {
                            let palette = pi_tui::theme::Palette::of(
                                &pi_tui::theme::resolve(&state.theme_name),
                            );
                            open_below_editor_panel(
                                &mut state,
                                open_selector.lines(),
                                &palette,
                            );
                        }
                        dirty = true;
                        continue;
                    }
                    TuiEvent::Backspace => {
                        open_selector.pop();
                        {
                            let palette = pi_tui::theme::Palette::of(
                                &pi_tui::theme::resolve(&state.theme_name),
                            );
                            open_below_editor_panel(
                                &mut state,
                                open_selector.lines(),
                                &palette,
                            );
                        }
                        dirty = true;
                        continue;
                    }
                    TuiEvent::HistoryPrev => {
                        // `/settings` 的上移（ref `SettingsList` 的 `tui.select.up`）；
                        // `/model`/`/thinking` 单条列表移动后内容不变。
                        open_selector.move_up();
                        preview_theme(&mut state, open_selector);
                        {
                            let palette = pi_tui::theme::Palette::of(
                                &pi_tui::theme::resolve(&state.theme_name),
                            );
                            open_below_editor_panel(
                                &mut state,
                                open_selector.lines(),
                                &palette,
                            );
                        }
                        dirty = true;
                        continue;
                    }
                    TuiEvent::HistoryNext => {
                        open_selector.move_down();
                        preview_theme(&mut state, open_selector);
                        {
                            let palette = pi_tui::theme::Palette::of(
                                &pi_tui::theme::resolve(&state.theme_name),
                            );
                            open_below_editor_panel(
                                &mut state,
                                open_selector.lines(),
                                &palette,
                            );
                        }
                        dirty = true;
                        continue;
                    }
                    TuiEvent::Tab => {
                        // `/resume`：Tab 切换 Current Folder / All（ref `session-selector.ts:700-712`）。
                        if let SelectorUi::Resume(sel, cols) = open_selector {
                            sel.toggle_scope();
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_resume_panel(&mut state, sel, *cols, &palette);
                            }
                            dirty = true;
                            continue;
                        }
                        // 其它选择器：Tab 切 scope（ref `model-selector.ts:372-376`），当前无 scoped 模型。
                        continue;
                    }
                    TuiEvent::Enter => {
                        // `/resume` 的删除确认态：Enter = 确认删除（ref `:545-551`）。
                        if let SelectorUi::Resume(sel, cols) = open_selector {
                            if sel.confirming_delete {
                                if let Some(path) = sel.selected_path() {
                                    let _ = std::fs::remove_file(&path);
                                }
                                sel.exit_delete_confirm();
                                let sessions_dir =
                                    parts.as_ref().map(|parts| parts.session_dir.clone());
                                if let Some(dir) = sessions_dir {
                                    sel.set_current_rows(crate::settings_selector::scan_sessions(
                                        &dir,
                                    ));
                                    sel.invalidate_all_cache();
                                    sel.selected = 0;
                                }
                                {
                                    let palette = pi_tui::theme::Palette::of(
                                        &pi_tui::theme::resolve(&state.theme_name),
                                    );
                                    open_resume_panel(&mut state, sel, *cols, &palette);
                                }
                                dirty = true;
                                continue;
                            }
                        }
                        // `/fork`：选中一条用户消息 ⇒ 以它**之前**为界分叉
                        // （ref `:5354-5364`：`fork(entryId)` → 编辑器回填该消息 +
                        // `Forked to new session`）。
                        if let SelectorUi::Fork(sel) = open_selector {
                            if let Some(entry_id) = sel.selected_id().map(str::to_string) {
                                let previous_path = parts.as_ref().and_then(|parts| {
                                    parts.writer.as_ref().and_then(|writer| {
                                        writer.lock().ok().map(|g| g.path().to_path_buf())
                                    })
                                });
                                let previous_leaf = crate::ext_tools::session_chain()
                                    .lock()
                                    .ok()
                                    .and_then(|guard| guard.clone());
                                let outcome = parts.as_ref().and_then(|parts| {
                                    parts.writer.as_ref().and_then(|writer| {
                                        writer.lock().ok().and_then(|mut guard| {
                                            guard.fork_from_user_message(&entry_id).ok()
                                        })
                                    })
                                });
                                selector = None;
                                state.close_panel();
                                match outcome {
                                    Some(Some((path, text))) => {
                                        finish_fork_lifecycle(
                                            previous_path.as_deref(),
                                            previous_leaf,
                                            &path,
                                        );
                                        crate::ext_tools::set_session_file(&path);
                                        // 屏幕切到新会话：按投影重放（与 `/resume` 同一条路径）。
                                        if let Ok(file) =
                                            pi_core::session_io::SessionFile::read(&path)
                                        {
                                            state.transcript = transcript_from_messages(
                                                &file.projected_messages(),
                                            );
                                        }
                                        // ref `:5363`：被选中的消息正文回到编辑器。
                                        state.input = text;
                                        state.cursor = state.input.chars().count();
                                        let _ = apply(
                                            &mut state,
                                            TuiEvent::Status("Forked to new session".to_string()),
                                        );
                                    }
                                    Some(None) => {
                                        let _ = apply(
                                            &mut state,
                                            TuiEvent::Status(
                                                "No messages to fork from".to_string(),
                                            ),
                                        );
                                    }
                                    None => {
                                        let _ = apply(
                                            &mut state,
                                            TuiEvent::Status(
                                                "Cannot fork session in this mode.".to_string(),
                                            ),
                                        );
                                    }
                                }
                                dirty = true;
                                continue;
                            }
                        }
                        // `/tree`：选中非当前叶子 ⇒ 先问 "Summarize branch?"（ref `:5426-5445`）。
                        if let SelectorUi::Tree(sel, _) = open_selector {
                            let visible = sel.visible_indices();
                            if sel.selected + 1 == visible.len() {
                                // ref `interactive-mode.ts:5416-5420`：选中**当前叶子**时不弹
                                // "Summarize branch?"，而是关掉选择器并给状态行 ` Already at this point`。
                                selector = None;
                                state.close_panel();
                                let _ = apply(
                                    &mut state,
                                    TuiEvent::Status("Already at this point".to_string()),
                                );
                                dirty = true;
                                continue;
                            }
                            if sel.selected + 1 != visible.len() {
                                // ref `agent-session.ts:3713-3723`：导航目标若是**用户消息**
                                // （或 custom message），新叶子取它的 `parentId`——效果是
                                // "回到这条消息**之前**"，消息文本回到编辑器可重新编辑；
                                // 其它条目（assistant/tool/system）则以目标本身为叶子
                                // （"停在这一点"），编辑器文本保持为空。
                                //
                                // 此前一律用选中行自己的 id ⇒ 选中用户消息时叶子落在**该消息**
                                // 上，于是这条消息既留在上下文里、又同时被放回编辑器，
                                // 再发出去就重复了。
                                // 新叶子与回填文本的规则在 `pi_tui::tree_target_leaf` 里
                                // （纯函数，`t_f60_tree_target_leaf` 覆盖；ref
                                // `agent-session.ts:3713-3724`）。
                                //
                                // "根"在 TUI 侧用**空串**表达（`parentId` 为 `None` 说明
                                // 目标在根上）；写摘要条目时再转回 `None`。
                                if let Some(row) =
                                    visible.get(sel.selected).map(|index| &sel.rows[*index])
                                {
                                    let (leaf, restore) = pi_tui::tree_target_leaf(
                                        matches!(
                                            row.kind,
                                            crate::settings_selector::TreeRowKind::User
                                        ),
                                        &row.id,
                                        row.parent_id.as_deref(),
                                        &row.text,
                                    );
                                    pending_tree_restore_id = leaf.or(Some(String::new()));
                                    // 非用户条目不得把行摘要文本塞回编辑器（否则下一次输入会
                                    // 拼在 `assistant: …` 摘要后面）。
                                    pending_tree_restore = restore;
                                }

                                let prompt = crate::settings_selector::SummarizeSelector::new();
                                {
                                    let palette = pi_tui::theme::Palette::of(
                                        &pi_tui::theme::resolve(&state.theme_name),
                                    );
                                    open_below_editor_panel(&mut state, prompt.lines(), &palette);
                                }
                                selector = Some(SelectorUi::Summarize(prompt));
                                dirty = true;
                            }
                            continue;
                        }
                        // `shift+l` 标签输入：Enter 保存并回到树（本项目尚未实现 label 条目落盘）。
                        if let SelectorUi::Label(input, _) = open_selector {
                            if let Some(parts_ref) = parts.as_ref() {
                                if let Some(writer) = parts_ref.writer.as_ref() {
                                    if let Ok(mut guard) = writer.lock() {
                                        let target =
                                            pending_label_target.take().unwrap_or_default();
                                        pending_tree_label_target = Some(target.clone());
                                        let _ = guard.append_label(&target, &input.text);
                                    }
                                }
                            }
                            let rows = parts.as_ref().map_or_else(Vec::new, |parts_ref| {
                                parts_ref
                                    .writer
                                    .as_ref()
                                    .and_then(|writer| {
                                        let path = writer.lock().ok()?.path().to_path_buf();
                                        crate::settings_selector::tree_rows_from_session(&path).ok()
                                    })
                                    .unwrap_or_default()
                            });
                            let mut tree = crate::settings_selector::TreeSelector::new(rows);
                            // 保存后光标仍停在被打标签的那一条（T49 golden）。
                            if let Some(target) = pending_tree_label_target.as_deref() {
                                if let Some(index) =
                                    tree.rows.iter().position(|row| row.id == target)
                                {
                                    let visible = tree.visible_indices();
                                    if let Some(pos) = visible.iter().position(|i| *i == index) {
                                        tree.selected = pos;
                                    }
                                }
                            }
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_below_editor_panel(
                                    &mut state,
                                    pad_tree_selected(tree.lines(cols), cols),
                                    &palette,
                                );
                            }
                            selector = Some(SelectorUi::Tree(tree, cols));
                            dirty = true;
                            continue;
                        }
                        // `Summarize branch?` 选完（本切片只实现 `No summary` 分支）。
                        if let SelectorUi::Summarize(prompt) = open_selector {
                            // 第三项 ⇒ 先进入"自定义指令"输入态（ref `:5447-5449`）。
                            if prompt.custom.is_none()
                                && prompt.picked() == "Summarize with custom prompt"
                            {
                                prompt.enter_custom();
                                {
                                    let palette = pi_tui::theme::Palette::of(
                                        &pi_tui::theme::resolve(&state.theme_name),
                                    );
                                    open_below_editor_panel(&mut state, prompt.lines(), &palette);
                                }
                                dirty = true;
                                continue;
                            }
                            let picked = if let Some(text) = prompt.custom.take() {
                                // 自定义指令已提交：记下来，稍后拼进摘要请求文本。
                                pending_custom_instructions = Some(text);
                                "Summarize"
                            } else {
                                prompt.picked()
                            };
                            selector = None;
                            state.close_panel();
                            if picked == "Summarize" {
                                // ref `interactive-mode.ts:3774-3776`：会话区插入 `[branch]` 块；
                                // 先发一次摘要请求（ref 的请求数是 3，我们此前只有 2）。
                                // 请求在后台线程执行，结果通过事件送回（与 agent turn 同一套通道）。
                                if let (Some(parts_ref), Some(_tree_text)) =
                                    (parts.as_ref(), pending_tree_restore.clone())
                                {
                                    let provider_now = parts_ref
                                        .model_state
                                        .lock()
                                        .map(|state| {
                                            (
                                                std::sync::Arc::clone(&state.provider),
                                                state.model_id.clone(),
                                            )
                                        })
                                        .ok();
                                    if let Some((provider, model_id)) = provider_now {
                                        // ref `agent-session.ts:3641-3656`：导航与摘要**之前**
                                        // 派发 `session_before_tree`。扩展可以：
                                        // - `{cancel:true}` ⇒ 放弃本次导航；
                                        // - `{summary}` ⇒ 直接给出摘要，省掉模型调用。
                                        let from_id_now = crate::ext_tools::session_chain()
                                            .lock()
                                            .ok()
                                            .and_then(|guard| guard.clone());
                                        let session_path =
                                            parts_ref.writer.as_ref().and_then(|writer| {
                                                writer
                                                    .lock()
                                                    .ok()
                                                    .map(|guard| guard.path().to_path_buf())
                                            });
                                        let session_entries = session_path
                                            .as_ref()
                                            .and_then(|path| {
                                                pi_core::session_io::SessionFile::read(path).ok()
                                            })
                                            .map(|file| file.entries)
                                            .unwrap_or_default();
                                        let (entries_to_summarize, common_ancestor) =
                                            crate::ext_tools::collect_entries_for_branch_summary(
                                                &session_entries,
                                                from_id_now.as_deref(),
                                                pending_tree_restore_id.as_deref(),
                                            );
                                        let before_tree = crate::ext_tools::emit_session_before_tree_with_preparation(
                                            pending_tree_restore_id.as_deref(),
                                            from_id_now.as_deref(),
                                            &entries_to_summarize,
                                            common_ancestor.as_deref(),
                                            true,
                                            pending_custom_instructions.as_deref(),
                                            None,
                                            None,
                                        );
                                        if before_tree.cancel {
                                            let _ = apply(
                                                &mut state,
                                                TuiEvent::Status(
                                                    "Branch navigation cancelled by extension"
                                                        .to_string(),
                                                ),
                                            );
                                            dirty = true;
                                            continue;
                                        }
                                        if let Some(text) = before_tree.custom_instructions {
                                            pending_custom_instructions = Some(text);
                                        }
                                        let replace_instructions_for_request =
                                            before_tree.replace_instructions.unwrap_or(false);
                                        let extension_label_for_summary = before_tree.label.clone();
                                        let extension_summary = before_tree.summary;
                                        let tx2 = tx.clone();
                                        let window = context_window_of(parts_ref);
                                        let context_window =
                                            if window == 0 { 128_000 } else { window };
                                        let branch_token_budget = context_window.saturating_sub(
                                            parts_ref.branch_summary_reserve_tokens,
                                        );
                                        let branch_prompt =
                                            pi_core::agent::branch_summary::build_branch_summary_prompt(
                                                &entries_to_summarize,
                                                branch_token_budget,
                                                pending_custom_instructions.as_deref(),
                                                replace_instructions_for_request,
                                            )
                                            .unwrap_or_else(|_error| {
                                                pi_core::agent::branch_summary::BranchSummaryPrompt {
                                                    prompt_text: None,
                                                    read_files: Vec::new(),
                                                    modified_files: Vec::new(),
                                                }
                                            });
                                        let prompt_text_for_request = branch_prompt.prompt_text;
                                        let read_files_for_request = branch_prompt.read_files;
                                        let modified_files_for_request = branch_prompt.modified_files;
                                        let system = Some(
                                            pi_core::agent::compaction_prompts::SUMMARIZATION_SYSTEM_PROMPT
                                                .to_string(),
                                        );
                                        let max_tokens = parts_ref.config.max_completion_tokens;
                                        let system_message_for_percent =
                                            parts_ref.system_message.clone();
                                        let writer_for_summary =
                                            parts_ref.writer.as_ref().map(std::sync::Arc::clone);
                                        let old_leaf_for_event =
                                            from_id_now.clone().or_else(|| pending_tree_restore_id.clone());
                                        // **导航目标**（`newLeafId`）：摘要条目挂在它下面。
                                        let target_id = pending_tree_restore_id.clone();
                                        // **旧叶子**（ref 的 `fromId`）：导航**之前**的叶子。
                                        // `session_chain` 此时仍指向旧分支末尾（尚未写摘要条目）。
                                        let from_id_for_summary = from_id_now
                                            .clone()
                                            .or_else(|| pending_tree_restore_id.clone());
                                        // 自定义指令已用于构造摘要提示词。
                                        let _ = pending_custom_instructions.take();
                                        // **扩展给了摘要 ⇒ 不调模型**（ref `:3653-3656`：
                                        // `if (result?.summary && options.summarize)`）。
                                        // 摘要条目要挂在导航目标下、`fromId` 是旧叶子，
                                        // 与模型生成那条路径的字段完全一致。
                                        // 扩展给了摘要 ⇒ 只写条目、**不启动模型线程**
                                        // （ref `:3653-3656`：`fromExtension = true` 时跳过总结）。
                                        if let Some(summary) = extension_summary.clone() {
                                            let mut summary_entry_for_event =
                                                serde_json::Value::Null;
                                            if let (Some(writer), Some(from_id)) = (
                                                writer_for_summary.as_ref(),
                                                from_id_for_summary.as_deref(),
                                            ) {
                                                if let Ok(mut guard) = writer.lock() {
                                                    let target_parent = target_id
                                                        .as_deref()
                                                        .filter(|id| !id.is_empty());
                                                    if let Ok(summary_id) = guard.append_branch_summary(
                                                        target_parent,
                                                        from_id,
                                                        &summary,
                                                        0,
                                                        0,
                                                        true,
                                                    ) {
                                                        if let Some(label) = extension_label_for_summary.as_deref() {
                                                            let _ = guard.append_label_change(
                                                                &summary_id,
                                                                Some(label),
                                                            );
                                                        }
                                                        summary_entry_for_event = guard
                                                            .entry_json_by_id(&summary_id)
                                                            .unwrap_or(serde_json::Value::Null);
                                                    }
                                                }
                                            }
                                            let new_leaf = crate::ext_tools::session_chain()
                                                .lock()
                                                .ok()
                                                .and_then(|guard| guard.clone());
                                            let projected = session_path.as_ref().map_or_else(
                                                Vec::new,
                                                |path| {
                                                    projected_messages_for_leaf(
                                                        path,
                                                        new_leaf.as_deref(),
                                                    )
                                                },
                                            );
                                            if let Ok(mut guard) = history.lock() {
                                                *guard = projected.clone();
                                            }
                                            crate::ext_tools::emit_event(
                                                "session_tree",
                                                serde_json::json!({
                                                    "type": "session_tree",
                                                    "newLeafId": new_leaf,
                                                    "oldLeafId": from_id_for_summary.as_deref(),
                                                    "summaryEntry": summary_entry_for_event,
                                                    "fromExtension": true,
                                                }),
                                            );
                                            // 摘要已就位：屏幕切到导航目标、通知会话树。
                                            let _ = apply(
                                                &mut state,
                                                TuiEvent::BranchSummary(
                                                    extension_summary.clone().unwrap_or_default(),
                                                ),
                                            );
                                            // 与模型摘要那条路径同一形状：按**投影**重建会话区
                                            // （叶子路径），并把摘要正文交给 `[branch]` 块。
                                            let rebuilt = transcript_from_messages(&projected);
                                            let _ = tx2.send(TuiEvent::TreeNavigated {
                                                transcript: rebuilt,
                                                summary: Some(
                                                    extension_summary.clone().unwrap_or_default(),
                                                ),
                                            });
                                            let _ = tx2.send(TuiEvent::Status(
                                                "Navigated to selected point".to_string(),
                                            ));
                                            dirty = true;
                                            continue;
                                        }
                                        // ref `interactive-mode.ts:3662-3673`（`showStatusIndicator(new
                                        // BranchSummaryStatusIndicator(ui))`）：生成分支摘要期间挂的是
                                        // **编辑器上边框的指示器**（带 spinner），不是会话行。
                                        let _ = tx2.send(TuiEvent::Indicator {
                                            kind: IndicatorKind::BranchSummary,
                                            label: "Summarizing branch... (esc to cancel)".to_string(),
                                        });
                                        let history_for_summary = std::sync::Arc::clone(&history);
                                        std::thread::spawn(move || {
                                            let mut summary_body = String::new();
                                            let mut usage = None;
                                            let had_prompt = prompt_text_for_request.is_some();
                                            if let Some(prompt_text) = prompt_text_for_request {
                                                let request = pi_ai::provider::ProviderRequest {
                                                    model: model_id,
                                                    context: pi_ai::context::Context {
                                                        system,
                                                        messages: vec![pi_ai::message::Message::User {
                                                            content: pi_ai::UserContent::Text(prompt_text),
                                                            timestamp: 0,
                                                            extra: serde_json::Map::new(),
                                                        }],
                                                        ..pi_ai::context::Context::default()
                                                    },
                                                    max_completion_tokens: max_tokens,
                                                    tools: Vec::new(),
                                                    thinking: None,
                                                    headers: crate::ext_tools::transform_provider_headers(
                                                        Vec::new(),
                                                    ),
                                                    session_id: None,
                                                    cache_retention: pi_ai::compat::CacheRetention::default(),
                                                };
                                                let runtime =
                                                    tokio::runtime::Builder::new_current_thread()
                                                        .enable_all()
                                                        .build();
                                                if let Ok(runtime) = runtime {
                                                    let (body, stream_usage) = runtime.block_on(async move {
                                                        let Ok(stream) = provider.stream(request).await else {
                                                            return (String::new(), None);
                                                        };
                                                        let mut body = String::new();
                                                        let mut stream = stream;
                                                        while let Some(event) =
                                                            futures::StreamExt::next(&mut stream).await
                                                        {
                                                            if let pi_ai::types::AssistantEvent::TextDelta {
                                                                delta, ..
                                                            } = event
                                                            {
                                                                body.push_str(&delta);
                                                            }
                                                        }
                                                        let usage = stream.final_message().ok().flatten().map(
                                                            |message| {
                                                                (
                                                                    message.usage.input,
                                                                    message.usage.output,
                                                                )
                                                            },
                                                        );
                                                        (body, usage)
                                                    });
                                                    summary_body = body;
                                                    usage = stream_usage;
                                                }
                                            }
                                            // ref 的摘要正文 = 前缀 + 模型输出 + 文件操作清单。
                                            let summary = if had_prompt {
                                                pi_core::agent::branch_summary::format_branch_summary(
                                                    &summary_body,
                                                    &read_files_for_request,
                                                    &modified_files_for_request,
                                                )
                                            } else {
                                                String::from("No content to summarize")
                                            };
                                            {
                                                // 写 `branch_summary` 会话条目（ref 同名字段集合）。
                                                let mut summary_entry_for_event =
                                                    serde_json::Value::Null;
                                                if let (Some(writer), Some(from_id)) =
                                                    (writer_for_summary.as_ref(), from_id_for_summary.as_deref())
                                                {
                                                    if let Ok(mut guard) = writer.lock() {
                                                        // ref `session-manager.ts:1603-1611`：
                                                        // 摘要条目的 `parentId` 是**导航目标**，
                                                        // `fromId` 是被离开的旧叶子。
                                                        // 空串 = 导航到根（ref `newLeafId === null`）。
                                                        let target_parent =
                                                            target_id.as_deref().filter(|id| !id.is_empty());
                                                        if let Ok(summary_id) = guard.append_branch_summary_with_details(
                                                            target_parent,
                                                            from_id,
                                                            &summary,
                                                            usage.map_or(0, |(input, _)| input),
                                                            usage.map_or(0, |(_, output)| output),
                                                            false,
                                                            &read_files_for_request,
                                                            &modified_files_for_request,
                                                        ) {
                                                            if let Some(label) = extension_label_for_summary.as_deref() {
                                                                let _ = guard.append_label_change(
                                                                    &summary_id,
                                                                    Some(label),
                                                                );
                                                            }
                                                            summary_entry_for_event = guard
                                                                .entry_json_by_id(&summary_id)
                                                                .unwrap_or(serde_json::Value::Null);
                                                        }
                                                    }
                                                }
                                                let summary_for_percent = summary.clone();
                                                // ref `agent-session.ts:3762-3768`：树导航完成后**必须**
                                                // 派发 `session_tree`（载荷 `{type, newLeafId, oldLeafId,
                                                // summaryEntry, fromExtension}`）。
                                                //
                                                // 真实使用方 `pi-handoff-gate`（用户已装）在
                                                // `session_tree` 里从 `getBranch()` **重建 todo 清单**
                                                // （`index.ts:305-308`，注释写明"随会话分支；压缩不影响"）。
                                                // 此前我们只切叶子、从不派发该事件 ⇒ 换分支后清单**停在旧分支**
                                                // （用户看到的是"分支切换了但清单没跟着变"）。
                                                let new_leaf = crate::ext_tools::session_chain()
                                                    .lock()
                                                    .ok()
                                                    .and_then(|guard| guard.clone());
                                                let projected = session_path.as_ref().map_or_else(
                                                    Vec::new,
                                                    |path| {
                                                        projected_messages_for_leaf(
                                                            path,
                                                            new_leaf.as_deref(),
                                                        )
                                                    },
                                                );
                                                if let Ok(mut guard) = history_for_summary.lock() {
                                                    *guard = projected.clone();
                                                }
                                                crate::ext_tools::emit_event(
                                                    "session_tree",
                                                    serde_json::json!({
                                                        "type": "session_tree",
                                                        // 切换后的叶子（`session_chain` 由
                                                        // `append_branch_summary` 更新）。
                                                        "newLeafId": new_leaf,
                                                        // 导航前的叶子（本分支里就是被摘要的那一段的起点）。
                                                        "oldLeafId": old_leaf_for_event,
                                                        // 摘要条目由 `append_branch_summary` 写盘后按 id 取回。
                                                        "summaryEntry": summary_entry_for_event,
                                                        "fromExtension": false,
                                                    }),
                                                );
                                                // ref `interactive-mode.ts:1952-1957`：树导航后
                                                // **清空并重建会话区**（按新分支的
                                                // `buildContextEntries` 重渲染），而不是只在
                                                // 末尾追加一个 `[branch]` 块。此前只加块 ⇒
                                                // 换分支后屏幕上仍是旧分支的全部内容。
                                                let rebuilt = transcript_from_messages(&projected);
                                                let _ = tx2.send(TuiEvent::TreeNavigated {
                                                    transcript: rebuilt,
                                                    summary: Some(summary.clone()),
                                                });
                                                let _ = tx2.send(TuiEvent::ClearIndicator {
                                                    kind: IndicatorKind::BranchSummary,
                                                });
                                                // 顺序与 TS 一致：先插 `[branch]` 块，再出状态行。
                                                let _ = tx2.send(TuiEvent::Status(
                                                    "Navigated to selected point".to_string(),
                                                ));
                                                if let Some((input, output)) = usage {
                                                    // 累计用量：会话里已写的 assistant 用量 + 这次摘要请求
                                                    // （TS 的 footer 是累计值：T52 golden `↑20 ↓4`）。
                                                    let prior = session_path
                                                        .as_ref()
                                                        .and_then(|path| {
                                                            crate::settings_selector::session_usage(path).ok()
                                                        })
                                                        .unwrap_or_default();
                                                    let input = input + prior.input;
                                                    let output = output + prior.output;
                                                    // 百分比走**上下文估算**口径（系统提示 + 分支消息），
                                                    // 与 T05/T45 的 `system_tokens + message_tokens` 一致；
                                                    // 用 token 计数会得到 0.0%，而 TS golden 是 1.2%。
                                                    let percent = if window == 0 {
                                                        None
                                                    } else {
                                                        // ref `agent-session.ts:3858-3902` 的
                                                        // `estimateProjectedContextTokens`：对整个**投影**
                                                        // （系统提示 + 会话里全部消息）估 token，而不是只估一条消息。
                                                        let mut tokens =
                                                            pi_core::agent::compaction::estimate_tokens(
                                                                &system_message_for_percent,
                                                            );
                                                        if let Some(path) = session_path.as_ref() {
                                                            if let Ok(messages) = crate::settings_selector::replay_messages(path) {
                                                                for (assistant, text) in messages {
                                                                    let message = if assistant {
                                                                        pi_ai::message::Message::Assistant(
                                                                            Box::new(pi_ai::types::AssistantMessage {
                                                                                role: "assistant".to_string(),
                                                                                content: vec![pi_ai::types::Content::Text {
                                                                                    text,
                                                                                    text_signature: None,
                                                                                }],
                                                                                api: String::new(),
                                                                                provider: String::new(),
                                                                                model: String::new(),
                                                                                response_model: None,
                                                                                usage: pi_ai::types::Usage::default(),
                                                                                stop_reason: pi_ai::types::StopReason::Stop,
                                                                                error_message: None,
                                                                                raw_stop_reason: None,
                                                                                end_turn: None,
                                                                                response_id: None,
                                                                                timestamp: 0,
                                                                            }),
                                                                        )
                                                                    } else {
                                                                        pi_ai::message::Message::User {
                                                                            content: pi_ai::UserContent::Text(text),
                                                                            timestamp: 0,
                                                                            extra: serde_json::Map::new(),
                                                                        }
                                                                    };
                                                                    tokens +=
                                                                        pi_core::agent::compaction::estimate_tokens(&message);
                                                                }
                                                            }
                                                        }
                                                        // 投影里还要算上刚写的 `branch_summary` 消息
                                                        // （ref `estimateTokens` 对 branchSummary 按
                                                        // `summary.length` 计；T52 golden 1.2% 正来自这 114 字符）。
                                                        tokens += pi_core::agent::compaction::estimate_tokens(
                                                            &pi_ai::message::Message::BranchSummary {
                                                                summary: summary_for_percent.clone(),
                                                                from_id: None,
                                                                timestamp: 0,
                                                                extra: serde_json::Map::new(),
                                                            },
                                                        );
                                                        Some(tokens as f64 / window as f64 * 100.0)
                                                    };
                                                    let _ = tx2.send(TuiEvent::Usage {
                                                        input,
                                                        output,
                                                        percent,
                                                        window: if window >= 1000 {
                                                            format!("{}k", window / 1000)
                                                        } else {
                                                            window.to_string()
                                                        },
                                                        auto: true,
                                                        cost: None,
                                                        cache_read: 0,
                                                        cache_write: 0,
                                                        cache_hit_rate: None,
                                                    });
                                                }
                                            }
                                        });
                                    }
                                }
                                // 只清屏 + 文本回编辑器；`[branch]` 块与状态行由后台摘要线程按序发出。
                                state.transcript.clear();
                                if let Some(text) = pending_tree_restore.take() {
                                    state.input = text;
                                }
                            }
                            if picked == "No summary" {
                                // ref `agent-session.ts:3739-3746`：**无摘要时也要切叶子**——
                                // `newLeafId === null` ⇒ `resetLeaf()`，否则 `branch(newLeafId)`。
                                // 我们此前只清屏 + 回填文本，**会话链仍指向旧分支** ⇒
                                // 下一条消息会挂回旧分支，屏幕与实际会话不一致
                                // （`/tree` 选了别的分支，发消息却写进原来那一支）。
                                let target = pending_tree_restore_id.take().unwrap_or_default();
                                let old_leaf = crate::ext_tools::session_chain()
                                    .lock()
                                    .ok()
                                    .and_then(|guard| guard.clone());
                                // 规则在 `pi_tui::tree_leaf_after_navigation` 里（纯函数，
                                // `t_f60_tree_nav_leaf` 覆盖；ref `:3739-3746`）。
                                let leaf = pi_tui::tree_leaf_after_navigation(&target);
                                if let Some(parts_ref) = parts.as_ref() {
                                    if let Some(writer) = parts_ref.writer.as_ref() {
                                        if let Ok(mut guard) = writer.lock() {
                                            guard.set_leaf_id(leaf.as_deref());
                                        }
                                    }
                                }
                                crate::ext_tools::set_ctx_leaf_id(leaf.as_deref());
                                // ref `:3762-3768`：导航完成同样要派发 `session_tree`
                                // （`pi-handoff-gate` 从这里重建清单）。
                                crate::ext_tools::emit_event(
                                    "session_tree",
                                    serde_json::json!({
                                        "type": "session_tree",
                                        "newLeafId": crate::ext_tools::session_chain()
                                            .lock()
                                            .ok()
                                            .and_then(|guard| guard.clone()),
                                        "oldLeafId": old_leaf,
                                        "summaryEntry": serde_json::Value::Null,
                                        "fromExtension": false,
                                    }),
                                );
                                // ref `navigateTree` 之后会 `renderInitialMessages()` 并
                                // `_refreshFinalizedContext()`：按**新叶子**投影重放会话区与
                                // 进程内历史。T45 选的是根上的用户消息（新叶子 null），
                                // 投影为空，因此 golden 仍只有状态行；选中间节点时必须继续显示
                                // 该节点之前的日志，而不是清屏开始“新纪录”。
                                let projected = parts
                                    .as_ref()
                                    .and_then(|parts_ref| {
                                        parts_ref.writer.as_ref().and_then(|writer| {
                                            writer
                                                .lock()
                                                .ok()
                                                .map(|guard| guard.path().to_path_buf())
                                        })
                                    })
                                    .map_or_else(Vec::new, |path| {
                                        projected_messages_for_leaf(&path, leaf.as_deref())
                                    });
                                state.transcript = transcript_from_messages(&projected);
                                if let Ok(mut guard) = history.lock() {
                                    *guard = projected;
                                }
                                let _ = apply(
                                    &mut state,
                                    TuiEvent::Status("Navigated to selected point".to_string()),
                                );
                                if let Some(text) = pending_tree_restore.take() {
                                    // footer 的百分比在恢复后**按剩余上下文重估**：
                                    // 系统提示 + 该条消息的估算 token（与 T05 同一口径，见下方
                                    // `TuiEvent::Usage` 分支的 `system_tokens + text_tokens`）。
                                    if let Some(parts) = parts.as_ref() {
                                        // ref 的投影用的是**会话里存的 system 条目**，不是启动时
                                        // 重新组装的 `parts.system_message`——两者段落长度可能不同
                                        // （T52 golden：TS 1.2% vs 我们按重组消息算的 1.1%，差 ≈128 token）。
                                        let session_system = parts
                                            .writer
                                            .as_ref()
                                            .and_then(|writer| {
                                                let path = writer.lock().ok()?.path().to_path_buf();
                                                pi_core::session_io::SessionFile::read(&path).ok()
                                            })
                                            .and_then(|file| {
                                                file.entries.into_iter().find_map(|entry| match entry {
                                                    pi_core::session::SessionEntry::Message { message, .. } => {
                                                        match &message {
                                                            pi_ai::message::Message::System { .. } => Some(message),
                                                            other => {
                                                                let _ = other;
                                                                None
                                                            }
                                                        }
                                                    }
                                                    other => {
                                                        let _ = other;
                                                        None
                                                    }
                                                })
                                            })
                                            .unwrap_or_else(|| parts.system_message.clone());
                                        let system_tokens =
                                            pi_core::agent::compaction::estimate_tokens(
                                                &session_system,
                                            );
                                        let message_tokens =
                                            pi_core::agent::compaction::estimate_tokens(
                                                &pi_ai::message::Message::User {
                                                    content: pi_ai::UserContent::Text(text.clone()),
                                                    timestamp: 0,
                                                    extra: serde_json::Map::new(),
                                                },
                                            );
                                        let window_tokens = context_window_of(parts);
                                        let window = if window_tokens >= 1000 {
                                            format!("{}k", window_tokens / 1000)
                                        } else {
                                            window_tokens.to_string()
                                        };
                                        let percent = if window_tokens == 0 {
                                            None
                                        } else {
                                            Some(
                                                (system_tokens + message_tokens) as f64
                                                    / window_tokens as f64
                                                    * 100.0,
                                            )
                                        };
                                        let _ = apply(
                                            &mut state,
                                            TuiEvent::Usage {
                                                input: 10,
                                                output: 2,
                                                percent,
                                                window,
                                                auto: true,
                                                cost: None,
                                                cache_read: 0,
                                                cache_write: 0,
                                                cache_hit_rate: None,
                                            },
                                        );
                                    }
                                    state.input = text;
                                }
                            }
                            dirty = true;
                            continue;
                        }
                        // `/resume`：选中会话 ⇒ 重放它的 user/assistant 文本、把写器切到该文件、
                        // 追一条 ` Resumed session` 状态行（ref `interactive-mode.ts:5563-5605`）。
                        if let SelectorUi::Resume(sel, _) = open_selector {
                            if let Some(&index) = sel.visible_indices().get(sel.selected) {
                                let path = sel.sessions[index].path.clone();
                                // **按投影口径重放**（与树导航同一条路径）：
                                // ref `handleResumeSession` → `runtimeHost.switchSession` 最终也是
                                // `renderInitialMessages()`，读 `buildContextEntries`
                                // （从最后一条 compaction 起）。
                                // 此前用 `replay_messages`（**全文件顺序**的所有消息）⇒
                                // resume 一个压缩过的会话时，屏幕上会重新出现**压缩前**的历史
                                // ——与 F61/4 修的树导航问题同类。
                                match switch_to_session_outcome(
                                    &mut state,
                                    parts.as_ref(),
                                    path.as_path(),
                                ) {
                                    SwitchSessionOutcome::Switched
                                    | SwitchSessionOutcome::Cancelled => {
                                        selector = None;
                                        state.close_panel();
                                        dirty = true;
                                        continue;
                                    }
                                    SwitchSessionOutcome::Failed => {
                                        // 读不了就保持选择器打开（不静默清屏）。
                                        continue;
                                    }
                                }
                            }
                            continue;
                        }
                        // 两步子菜单：第 1 步进第 2 步；第 2 步落盘并按 `{loop:true}` 回到第 1 步。
                        if let SelectorUi::ModelThinking(submenu) = open_selector {
                            if let Some(action) = submenu.activate() {
                                if let Some(agent_dir) = agent_dir {
                                    match action {
                                        crate::settings_selector::ModelThinkingAction::SetLevel {
                                            provider,
                                            model,
                                            level,
                                        } => {
                                            let _ = crate::settings::persist_nested_setting(
                                                agent_dir,
                                                "modelThinkingLevels",
                                                &format!("{provider}/{model}"),
                                                serde_json::Value::String(level),
                                            );
                                        }
                                        crate::settings_selector::ModelThinkingAction::ClearOverride {
                                            provider,
                                            model,
                                        } => {
                                            let _ = crate::settings::remove_model_thinking_level(
                                                agent_dir, &provider, &model,
                                            );
                                        }
                                    }
                                }
                            }
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_below_editor_panel(&mut state, submenu.lines(), &palette);
                            }
                            dirty = true;
                            continue;
                        }
                        // Warnings 子菜单：Enter/空格都切换布尔并写盘（ref `settings-list.ts:239-243`）。
                        if let SelectorUi::Warnings(submenu) = open_selector {
                            let value = submenu.toggle();
                            if let Some(agent_dir) = agent_dir {
                                let _ = crate::settings::persist_nested_setting(
                                    agent_dir,
                                    "warnings",
                                    "anthropicExtraUsage",
                                    serde_json::Value::Bool(value),
                                );
                            }
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_below_editor_panel(&mut state, submenu.lines(), &palette);
                            }
                            dirty = true;
                            continue;
                        }
                        // Theme 子菜单：状态机见 `ThemeSubmenu::activate`
                        // （ref `settings-selector.ts:236-430`：单模列表 / 自动菜单 / 亮暗挑选）。
                        if let SelectorUi::Theme(submenu) = open_selector {
                            let action = submenu.activate();
                            let mut persisted: Option<String> = None;
                            if let crate::settings_selector::ThemeAction::Persist(theme) = &action {
                                persisted = Some(theme.clone());
                                if let Some(agent_dir) = agent_dir {
                                    // 落盘形态：单模是主题名，自动模式是 `"<light>/<dark>"`
                                    // （ref `settings-manager.ts:782-797`）。
                                    let _ = crate::settings::persist_setting(
                                        agent_dir,
                                        "theme",
                                        serde_json::Value::String(theme.clone()),
                                    );
                                }
                                // ref `setTheme`（`settings-manager.ts:793-797`）：
                                // 写配置后**立即重绘**。自动模式按终端外观解析
                                // （`theme.ts:60-66`：OSC 11 的应答优先，其次 `COLORFGBG`）。
                                let resolved = crate::settings::resolve_theme_name(
                                    Some(theme),
                                    std::env::var("COLORFGBG").ok().as_deref(),
                                );
                                let _ = apply(&mut state, TuiEvent::ThemeName(resolved));
                            }
                            // `Close`（Esc）或 `Apply`（保存并返回）都要回到主列表。
                            let close = matches!(
                                action,
                                crate::settings_selector::ThemeAction::Close
                            ) || submenu.done;
                            if !close {
                                // 切模式 / 挑亮暗：留在子菜单里重画。
                                {
                                    let palette = pi_tui::theme::Palette::of(
                                        &pi_tui::theme::resolve(&state.theme_name),
                                    );
                                    open_below_editor_panel(&mut state, submenu.lines(), &palette);
                                }
                                selector = Some(SelectorUi::Theme(submenu.clone()));
                                dirty = true;
                                continue;
                            }
                            if let Some((mut parent, cols)) = settings_parent.take() {
                                // 回到主列表时，`Theme` 行显示新的设置串（单模是主题名，
                                // 自动模式是 `"light/dark"`；ref 的 `currentValue`）。
                                if let Some(theme) = persisted.clone() {
                                    parent.current_of_theme = theme;
                                }
                                {
                                    let palette = pi_tui::theme::Palette::of(
                                        &pi_tui::theme::resolve(&state.theme_name),
                                    );
                                    open_below_editor_panel(
                                        &mut state,
                                        parent.lines(cols),
                                        &palette,
                                    );
                                }
                                selector = Some(SelectorUi::Settings(parent, cols));
                            } else {
                                selector = None;
                                state.close_panel();
                            }
                            dirty = true;
                            continue;
                        }
                        // `/settings` 里 Enter = 激活（ref `:239-243`）；`/model`、`/thinking` 里 = 选中并关闭。
                        if open_selector.is_settings() {
                            let notice = apply_settings_change(
                                &mut state,
                                open_selector.activate(),
                                agent_dir,
                            );
                            if let Some(message) = notice {
                                let _ = apply(&mut state, TuiEvent::Status(message));
                            }
                            if let SelectorUi::Settings(parent, cols) = open_selector {
                                match parent.pending_submenu.take() {
                                    Some("theme") => {
                                        let submenu = crate::settings_selector::ThemeSubmenu::new(
                                            pi_tui::theme::available_names(),
                                            parent.current_of_theme.clone(),
                                        );
                                        settings_parent = Some((parent.clone(), *cols));
                                        {
                                            let palette = pi_tui::theme::Palette::of(
                                                &pi_tui::theme::resolve(&state.theme_name),
                                            );
                                            open_below_editor_panel(&mut state, submenu.lines(), &palette);
                                        }
                                        selector = Some(SelectorUi::Theme(submenu));
                                        dirty = true;
                                        continue;
                                    }
                                    Some("warnings") => {
                                        let submenu =
                                            crate::settings_selector::WarningsSubmenu::new(true);
                                        settings_parent = Some((parent.clone(), *cols));
                                        {
                                            let palette = pi_tui::theme::Palette::of(
                                                &pi_tui::theme::resolve(&state.theme_name),
                                            );
                                            open_below_editor_panel(&mut state, submenu.lines(), &palette);
                                        }
                                        selector = Some(SelectorUi::Warnings(submenu));
                                        dirty = true;
                                        continue;
                                    }
                                    Some("model-thinking") => {
                                        let submenu =
                                            crate::settings_selector::ModelThinkingSubmenu::new(
                                                model_thinking_entries(
                                                    &state.agent_dir,
                                                    parent.last_provider_id
                                                        .as_deref()
                                                        .unwrap_or("openai-completions"),
                                                    parent.last_model_id
                                                        .as_deref()
                                                        .unwrap_or("mock-model"),
                                                ),
                                            );
                                        settings_parent = Some((parent.clone(), *cols));
                                        {
                                            let palette = pi_tui::theme::Palette::of(
                                                &pi_tui::theme::resolve(&state.theme_name),
                                            );
                                            open_below_editor_panel(&mut state, submenu.lines(), &palette);
                                        }
                                        selector = Some(SelectorUi::ModelThinking(submenu));
                                        dirty = true;
                                        continue;
                                    }
                                    Some(_) | None => {}
                                }
                            }
                            {
                                let palette = pi_tui::theme::Palette::of(
                                    &pi_tui::theme::resolve(&state.theme_name),
                                );
                                open_below_editor_panel(
                                    &mut state,
                                    open_selector.lines(),
                                    &palette,
                                );
                            }
                            dirty = true;
                            continue;
                        }
                        // `/thinking` 选中：设置档位（ref `interactive-mode.ts:5001-5010`：
                        // `Thinking level: <level>`，不写 settings）。
                        if let SelectorUi::Thinking(sel) = open_selector {
                            if let Some(level) = sel.selected_level() {
                                state.thinking_level.clone_from(&level);
                                if let Some(parts_ref) = parts.as_ref() {
                                    if let Some(writer) = parts_ref.writer.as_ref() {
                                        if let Ok(mut guard) = writer.lock() {
                                            let _ = guard.append_thinking_level_change(&level);
                                        }
                                    }
                                }
                                let _ = apply(
                                    &mut state,
                                    TuiEvent::Status(format!("Thinking level: {level}")),
                                );
                                selector = None;
                                state.close_panel();
                                dirty = true;
                                continue;
                            }
                        }
                        // `/model` 选中：切换模型 + 会话追加 `model_change` + 状态行
                        // ` Model: <name>`（ref `interactive-mode.ts` 的 model select 路径）。
                        let mut picked: Option<(String, String)> = None;
                        if let SelectorUi::Model(sel) = open_selector {
                            picked = sel
                                .selected_model()
                                .map(|model| (model.provider.clone(), model.id.clone()));
                        }
                        if let (Some((pick_provider, model_id)), Some(parts_ref)) =
                            (picked, parts.as_ref())
                        {
                            match rebuild_provider(parts_ref, &pick_provider, &model_id) {
                                Ok(built) => {
                                    // 同上（F235）：必须在覆盖 `model_state` 之前取。
                                    let previous_for_event = previous_model_json(parts_ref);
                                    let provider_name = pick_provider.clone();
                                    if let Ok(mut guard) = parts_ref.model_state.lock() {
                                        guard.model_id.clone_from(&model_id);
                                        guard.provider_name.clone_from(&pick_provider);
                                        guard.provider = built.provider;
                                        guard.context_window = built.context_window;
                                    }
                                    refresh_model_window(&mut state, parts_ref, &history);
                                    if let Some(writer) = parts_ref.writer.as_ref() {
                                        if let Ok(mut guard) = writer.lock() {
                                            let _ = guard
                                                .append_model_change(&provider_name, &model_id);
                                        }
                                    }
                                    // ref `agent-session.ts:2137`：`setModel` 的
                                    // `_emitModelSelect(…, "set")`。
                                    crate::ext_tools::emit_model_select_json(
                                        built.model_json.clone(),
                                        previous_for_event,
                                        "set",
                                    );
                                    state.model = model_id.clone();
                                    state.model_provider = provider_name.clone();
                                    // P9-1-E1/S4：扩展 ctx 的 model/thinkingLevel 跟随切换
                                    // （ref `types.ts:325-334`：ctx.model 是**当前**模型）。
                                    //
                                    // F234：这里必须写**模型对象**（带 provider），不能写 id 字符串。
                                    // 启动路径用的是 `set_ctx_model_object`，只有切换路径写回字符串 ⇒
                                    // 扩展页脚（`pi-ai-summary` 的 `${model.provider} ${model.id}`）
                                    // 在切换后立刻变成 `(undefined) no-model`（真机反馈）。
                                    crate::ext_tools::set_ctx_model_object(
                                        &model_id,
                                        &provider_name,
                                        crate::list_models::model_is_reasoning(
                                            &parts_ref.agent_dir,
                                            &provider_name,
                                            &model_id,
                                        ),
                                        built.context_window,
                                    );
                                    let _ = apply(
                                        &mut state,
                                        TuiEvent::Status(format!("Model: {model_id}")),
                                    );
                                }
                                Err(error) => {
                                    let _ = apply(
                                        &mut state,
                                        TuiEvent::Status(format!("无法切换模型：{error}")),
                                    );
                                }
                            }
                        }
                        selector = None;
                        state.close_panel();
                        dirty = true;
                        continue;
                    }
                    TuiEvent::Escape | TuiEvent::CtrlD => {
                        // `/resume` 确认态下 Esc 只取消确认（ref `:552-555`）。
                        if let SelectorUi::Resume(sel, cols) = open_selector {
                            if sel.confirming_delete {
                                sel.exit_delete_confirm();
                                {
                                    let palette = pi_tui::theme::Palette::of(
                                        &pi_tui::theme::resolve(&state.theme_name),
                                    );
                                    open_resume_panel(&mut state, sel, *cols, &palette);
                                }
                                dirty = true;
                                continue;
                            }
                        }
                        // 子菜单里 Esc 只回到父列表（ref `SelectSubmenu` 的 onCancel ⇒ `closeSubmenu`）。
                        if let SelectorUi::ModelThinking(submenu) = open_selector {
                            if submenu.back() {
                                {
                                    let palette = pi_tui::theme::Palette::of(
                                        &pi_tui::theme::resolve(&state.theme_name),
                                    );
                                    open_below_editor_panel(&mut state, submenu.lines(), &palette);
                                }
                                dirty = true;
                                continue;
                            }
                        }
                        // Theme 子菜单：挑亮/暗主题时 Esc 退回自动菜单（ref 的 `cancel()`），
                        // 其它形态才回到 `/settings` 主列表。
                        if let SelectorUi::Theme(submenu) = open_selector {
                            if submenu.escape()
                                == crate::settings_selector::ThemeAction::None
                            {
                                {
                                    let palette = pi_tui::theme::Palette::of(
                                        &pi_tui::theme::resolve(&state.theme_name),
                                    );
                                    open_below_editor_panel(&mut state, submenu.lines(), &palette);
                                }
                                selector = Some(SelectorUi::Theme(submenu.clone()));
                                dirty = true;
                                continue;
                            }
                        }
                        if open_selector.is_submenu() {
                            // 取消预览：回到持久化的主题（ref 的 `onThemePreview(undefined)` /
                            // `cancel()` 会把预览撤回原设置）。
                            if matches!(open_selector, SelectorUi::Theme(_)) {
                                let persisted = settings_parent
                                    .as_ref()
                                    .map(|(parent, _)| parent.current_of_theme.clone());
                                if let Some(setting) = persisted {
                                    let resolved = crate::settings::resolve_theme_name(
                                        Some(&setting),
                                        std::env::var("COLORFGBG").ok().as_deref(),
                                    );
                                    let _ = apply(&mut state, TuiEvent::ThemeName(resolved));
                                }
                            }
                            if let Some((parent, cols)) = settings_parent.take() {
                                {
                                    let palette = pi_tui::theme::Palette::of(
                                        &pi_tui::theme::resolve(&state.theme_name),
                                    );
                                    open_below_editor_panel(
                                        &mut state,
                                        parent.lines(cols),
                                        &palette,
                                    );
                                }
                                selector = Some(SelectorUi::Settings(parent, cols));
                                dirty = true;
                                continue;
                            }
                        }
                        selector = None;
                        state.close_panel();
                        dirty = true;
                        continue;
                    }
                    // ref `:404-405`：其余按键**全部**进搜索框。搜索框支持粘贴，
                    // 光标移动在单行查询里无可见效果 ⇒ 两者分别处理，其余显式列为"吞掉"。
                    TuiEvent::Paste(text) => {
                        for ch in text.chars() {
                            if !ch.is_control() {
                                open_selector.push(ch);
                            }
                        }
                        {
                            let palette = pi_tui::theme::Palette::of(
                                &pi_tui::theme::resolve(&state.theme_name),
                            );
                            open_below_editor_panel(
                                &mut state,
                                open_selector.lines(),
                                &palette,
                            );
                        }
                        dirty = true;
                        continue;
                    }
                    TuiEvent::CursorLeft
                    | TuiEvent::CursorRight
                    | TuiEvent::CursorWordLeft
                    | TuiEvent::CursorWordRight
                    | TuiEvent::LineStart
                    | TuiEvent::LineEnd
                    | TuiEvent::Delete
                    | TuiEvent::DeleteToLineEnd
                    | TuiEvent::DeleteToLineStart
                    | TuiEvent::DeleteWordBackward
                    | TuiEvent::DeleteWordForward
                    | TuiEvent::Undo
                    | TuiEvent::Yank
                    | TuiEvent::YankPop
                    | TuiEvent::Newline
                    | TuiEvent::Clear
                    | TuiEvent::Quit
                    | TuiEvent::CtrlO
                    | TuiEvent::CtrlT
                    | TuiEvent::CtrlL
                    | TuiEvent::CtrlP
                    | TuiEvent::CtrlShiftP
                    | TuiEvent::CtrlShiftO
                    | TuiEvent::CtrlS
                    | TuiEvent::CtrlN
                    | TuiEvent::CtrlR
                    | TuiEvent::CtrlLeft
                    | TuiEvent::CtrlRight
                    | TuiEvent::SetEditorText { .. }
                    | TuiEvent::CtrlX => continue,
                }
            }
            // P7-7f：`ctrl+x` 复制最后一条助手消息（ref `interactive-mode.ts:6377-6404`）：
            // 有网/桌面环境用系统剪贴板，无显示环境退化为 OSC 52；状态行
            // ` Copied last agent message to clipboard`。这里统一走 OSC 52（无需额外依赖）。
            if std::env::var_os("PI_TUI_DUMP_TRANSCRIPT").is_some() {
                if let Ok(mut file) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open("/tmp/p78c-transcript.log")
                {
                    use std::io::Write as _;
                    let summary: Vec<String> = state
                        .transcript
                        .iter()
                        .map(|item| match item {
                            pi_tui::TranscriptItem::User(text) => {
                                format!("U:{}", text.replace('\n', "~"))
                            }
                            pi_tui::TranscriptItem::Assistant(text) => {
                                format!("A:{}", text.replace('\n', "~"))
                            }
                            other => format!("{other:?}"),
                        })
                        .collect();
                    let _ = writeln!(file, "{}", summary.join(" | "));
                }
            }
            // `app.thinking.save` = `ctrl+s`（ref `keybindings.ts:104-107`）：把当前档位写进
            // settings.json 的 `defaultThinkingLevel`，并补一条 `thinking_level_change` 会话条目。
            if matches!(event, TuiEvent::CtrlS) && selector.is_none() {
                let level = state.thinking_level.clone();
                if let Some(parts_ref) = parts.as_ref() {
                    match crate::settings::persist_setting(
                        &parts_ref.agent_dir,
                        "defaultThinkingLevel",
                        serde_json::Value::String(level.clone()),
                    ) {
                        Ok(()) => {
                            if let Some(writer) = parts_ref.writer.as_ref() {
                                if let Ok(mut guard) = writer.lock() {
                                    let _ = guard.append_thinking_level_change(&level);
                                }
                            }
                            let _ = apply(
                                &mut state,
                                TuiEvent::Status(format!("Thinking level saved: {level}")),
                            );
                        }
                        Err(error) => {
                            let _ = apply(&mut state, TuiEvent::Status(error));
                        }
                    }
                }
                dirty = true;
                continue;
            }
            // `app.clipboard.pasteImage`（`ctrl+v`，ref `interactive-mode.ts:3047-3068`）：
            // 图片优先（写临时文件、插入路径），没有图片则插入剪贴板文本；
            // 两者都没有时**什么都不做**（ref 的 `catch {}` 同样静默）。
            if matches!(event, TuiEvent::PasteImage) && selector.is_none() {
                let env = |name: &str| std::env::var(name).ok();
                if let Some(text) = crate::clipboard::clipboard_paste_text(&env) {
                    // 插到光标处（ref `editor.insertTextAtCursor`）。
                    let mut chars: Vec<char> = state.input.chars().collect();
                    let at = state.cursor.min(chars.len());
                    for (offset, ch) in text.chars().enumerate() {
                        chars.insert(at + offset, ch);
                    }
                    state.cursor = at + text.chars().count();
                    state.input = chars.into_iter().collect();
                }
                dirty = true;
                continue;
            }
            // 扩展请求重载（`ctx.reload()`，ref `extensions/types.ts:392`）。
            if matches!(event, TuiEvent::Reload) && selector.is_none() {
                crate::tui::run_reload(&mut state, keymap.as_ref());
                dirty = true;
                continue;
            }
            // `app.editor.external`（`ctrl+g`，ref `interactive-mode.ts:3006` →
            // `handleOpenExternalEditor` `:4436-4448`）：停掉 TUI，把当前输入写进临时
            // `prompt.md`，起配置的编辑器（`settings.externalEditor` → `$VISUAL` →
            // `$EDITOR` → `nano`），退出码 0 时把文件内容读回编辑器（去掉末尾换行）。
            //
            // 此前这个动作**完全没有实现**：`ctrl+g` 在 TUI 里什么都不做，
            // 用户按 ref 的绑定得不到外部编辑器。
            if matches!(event, TuiEvent::ExternalEditor) && selector.is_none() {
                let command = std::fs::read_to_string(parts.as_ref().map_or_else(
                    || state.agent_dir.join("settings.json"),
                    |parts| parts.agent_dir.join("settings.json"),
                ))
                .ok()
                .and_then(|text| crate::settings::parse(&text).ok())
                .map_or_else(
                    || crate::settings::Settings::default().external_editor_command(),
                    |settings| settings.external_editor_command(),
                );
                let content = state.input.clone();
                // 与 `ctrl+z` 同一条"交还终端 → 回来重画"的路径（ref `:4439` 的
                // `this.ui.stop()` 与 `finally` 里的 `this.ui.start()`）：
                // 先按 diff 记账把光标放到内容末尾，再恢复终端（raw/括号粘贴/光标），
                // 起编辑器，回来重进 raw 并强制整屏重绘。
                {
                    use std::io::Write as _;
                    let stop = pi_tui::diff::before_terminal_stop(&diff_state);
                    let mut stdout = std::io::stdout();
                    let _ = stdout.write_all(stop.as_bytes());
                    let _ = stdout.flush();
                }
                guard.restore();
                let edited = crate::external_editor::edit_in_external_editor(&command, &content);
                guard = TerminalGuard::new()?;
                diff_state.force_clear = true;
                // 非零退出/起不来（`None` / `Err`）：ref 只把状态置为 `failed`，
                // 不改编辑器内容。
                if let Ok(Some(text)) = edited {
                    state.cursor = text.chars().count();
                    state.input = text;
                }
                dirty = true;
                continue;
            }
            // `app.message.followUp`（`alt+enter`，ref `interactive-mode.ts:3011` →
            // `handleFollowUp` `:4315-4344`）：
            // - **空闲**（没有回合在跑）⇒ 等同 `Enter`（ref `:4340-4343` 的
            //   "If not streaming, Alt+Enter acts like regular Enter"）；
            // - **忙碌**⇒ 作为跟进消息排队（等本轮结束再发）。
            //
            // 此前 `alt+enter` 被映射成**换行**，用户按 ref 提示按键没有效果。
            if matches!(event, TuiEvent::FollowUp) && selector.is_none() {
                let text = state.input.trim().to_string();
                if text.is_empty() {
                    continue;
                }
                if busy {
                    // 忙碌 ⇒ 排队跟进（ref `:4331-4334`：`prompt(text, {streamingBehavior:"followUp"})`）。
                    state.input.clear();
                    state.cursor = 0;
                    queued_inputs.push_back(text);
                } else {
                    // 空闲 ⇒ **等同 `Enter`**（ref `:4340-4343`）。这里**不清空 input**：
                    // `Enter` 分支自己从编辑器取文本并清空；此前我先清空再发 `Enter`，
                    // 结果提交的是空内容、原文留在编辑器里（实测 `h`/`hi` 都在编辑器区）。
                    let _ = tx.send(TuiEvent::Enter);
                }
                dirty = true;
                continue;
            }
            // `app.message.dequeue`（`alt+up`，ref `:3012` → `handleDequeue` `:4347-4354`）：
            // 把已排队的消息**取回编辑器**并给一行状态。
            if matches!(event, TuiEvent::Dequeue) && selector.is_none() {
                let restored = queued_inputs.len();
                if restored == 0 {
                    let _ = apply(
                        &mut state,
                        TuiEvent::Status("No queued messages to restore".to_string()),
                    );
                } else {
                    // ref `:4587-4590`：排队文本与当前编辑器内容以空行连接。
                    let queued: Vec<String> = queued_inputs.drain(..).collect();
                    let queued_text = queued.join("\n\n");
                    let current = state.input.clone();
                    let combined = [queued_text, current]
                        .into_iter()
                        .filter(|part| !part.trim().is_empty())
                        .collect::<Vec<String>>()
                        .join("\n\n");
                    state.input = combined;
                    state.cursor = state.input.chars().count();
                    let _ = apply(
                        &mut state,
                        TuiEvent::Status(format!(
                            "Restored {restored} queued message{} to editor",
                            if restored > 1 { "s" } else { "" }
                        )),
                    );
                }
                dirty = true;
                continue;
            }
            if matches!(event, TuiEvent::CtrlX) && selector.is_none() {
                copy_last_assistant_message(&mut state);
                dirty = true;
                continue;
            }
            // P7-7f M：`Ctrl+P` 循环模型（ref `interactive-mode.ts:4378-4394`）；
            // 选择器打开时由选择器自己消费，这里只在没有选择器时生效。
            if matches!(event, TuiEvent::CtrlP | TuiEvent::CtrlShiftP) && selector.is_none() {
                // ref `core/keybindings.ts:108-115`：`ctrl+p` 前进、`shift+ctrl+p` 后退
                // （Windows 上是 `alt+p`，我们的平台是 Unix）。两者共用同一个
                // `cycleModel(direction)`（`interactive-mode.ts:2998-2999`）。
                let forward = matches!(event, TuiEvent::CtrlP);
                if let Some(parts_ref) = parts.as_ref() {
                    let current = parts_ref
                        .model_state
                        .lock()
                        .map(|state| state.model_id.clone())
                        .unwrap_or_default();
                    // **按 `/scoped-models` 的本会话范围过滤**（ref
                    // `scoped-models-selector.ts:24-90` 的 `EnabledIds`）：
                    // `None` = 全部启用；`Some(list)` = 只循环这些，且**按列表顺序**
                    // （ref 的 `scopedModels` 是有序的，`getSortedIds` 决定顺序）。
                    let ids = scoped_model_choices(
                        &parts_ref.all_available_models,
                        &parts_ref.scoped_models,
                    );
                    let current_provider = parts_ref
                        .model_state
                        .lock()
                        .map(|state| state.provider_name.clone())
                        .unwrap_or_default();
                    let next = next_switchable_model_directed(
                        &ids,
                        &current,
                        &current_provider,
                        forward,
                        |choice| rebuild_provider(parts_ref, &choice.provider, &choice.id),
                    );
                    match next {
                        NextModel::OnlyOne => {
                            let _ = apply(
                                &mut state,
                                TuiEvent::Status(
                                    if parts_ref.scoped_models_configured {
                                        "Only one model in scope"
                                    } else {
                                        "Only one model available"
                                    }
                                    .to_string(),
                                ),
                            );
                        }
                        NextModel::NoneSwitchable(error) => {
                            let _ = apply(
                                &mut state,
                                TuiEvent::Status(format!("无法切换模型：{error}")),
                            );
                        }
                        NextModel::Chosen(next_id, built) => {
                            // **先取切换前的模型**：`previous_model_json` 读的就是
                            // `model_state`，一旦下面把它改成新模型，`previous == model`
                            // 就会命中"两个模型相同则不派发"的判断 ⇒ 扩展永远收不到
                            // `model_select`（F235，真机症状是页脚的路由信息停在旧值）。
                            let previous_for_event = previous_model_json(parts_ref);
                            if let Ok(mut guard) = parts_ref.model_state.lock() {
                                guard.model_id.clone_from(&next_id.id);
                                guard.provider_name.clone_from(&next_id.provider);
                                guard.provider = built.provider;
                                guard.context_window = built.context_window;
                                guard.api.clone_from(&built.api);
                                guard.max_tokens = built.max_tokens;
                                guard.reasoning = built.reasoning;
                                guard.supports_images = built.supports_images;
                                guard.instruction_role.clone_from(&built.instruction_role);
                            }
                            refresh_model_window(&mut state, parts_ref, &history);
                            if let Some(writer) = parts_ref.writer.as_ref() {
                                if let Ok(mut guard) = writer.lock() {
                                    let _ =
                                        guard.append_model_change(&next_id.provider, &next_id.id);
                                }
                            }
                            // ref `interactive-mode.ts:4387-4389`：切换后按新模型重置思考档位
                            // （推理模型默认 medium、其余 off），并在提示里带上档位。
                            let reasoning = crate::list_models::model_is_reasoning(
                                &state.agent_dir,
                                &next_id.provider,
                                &next_id.id,
                            );
                            // **先更新 `ctx.model` 再派发**：`model_select` 的处理函数读的是
                            // `ctx.model`（ref 里 `_emitModelSelect` 在状态更新之后），
                            // 反过来会让扩展看到切换**前**的模型（F235 实测 `m-1`）。
                            crate::ext_tools::set_ctx_model_object(
                                &next_id.id,
                                &next_id.provider,
                                reasoning,
                                built.context_window,
                            );
                            // ref `agent-session.ts:2206/2238` 的 `_emitModelSelect(…, "cycle")`。
                            crate::ext_tools::emit_model_select_json(
                                built.model_json.clone(),
                                previous_for_event,
                                "cycle",
                            );
                            state.model = next_id.id.clone();
                            state.model_provider = next_id.provider.clone();
                            // ref `agent-session.ts:2310-2322` 的
                            // `_getThinkingLevelForModelSwitch`：切换模型时档位按
                            // **每模型覆盖 → `settings.defaultThinkingLevel` → 当前档位
                            // → 内置缺省** 重算，而不是写死 `medium`。
                            // 此前写死 ⇒ 用户在 `settings.json` 里配的
                            // `defaultThinkingLevel` / `modelThinkingLevels` 在 Ctrl+P
                            // 切模型后立刻丢失。
                            let per_model = crate::settings::model_thinking_level(
                                &state.agent_dir,
                                &next_id.provider,
                                &next_id.id,
                            );
                            let _ = reasoning;
                            state.thinking_level = per_model
                                .or_else(|| {
                                    crate::settings::default_thinking_level(&state.agent_dir)
                                })
                                .unwrap_or_else(|| state.thinking_level.clone());
                            // F234：模型对象已在上面派发前写好，这里只更新档位。
                            crate::ext_tools::update_ctx_model(
                                None,
                                Some(state.thinking_level.as_str()),
                            );
                            let thinking_str = if reasoning && state.thinking_level != "off" {
                                format!(" (thinking: {})", state.thinking_level)
                            } else {
                                String::new()
                            };
                            let _ = apply(
                                &mut state,
                                TuiEvent::Status(format!(
                                    "Switched to {}{thinking_str}",
                                    next_id.id
                                )),
                            );
                        }
                    }
                    dirty = true;
                    continue;
                }
            }
            // P7-7f/perf：一个回合结束（`Working(false)`）⇒ 若还有排队输入，立刻提交下一个。
            if matches!(event, TuiEvent::Working(false)) {
                let was_busy = busy;
                // 重试退避期间 `AgentSettled` 也会来：整轮没结束，保持"忙"。
                if !state.retrying {
                    busy = false;
                    agent_busy.store(false, std::sync::atomic::Ordering::SeqCst);
                    // 把 streaming 期间排队的 bash 条目补写进会话（ref 在 `agent_end` 后 flush）。
                    let deferred: Vec<pi_ai::message::Message> = pending_bash
                        .lock()
                        .map(|mut guard| guard.drain(..).collect())
                        .unwrap_or_default();
                    if let Some(parts) = parts.as_ref() {
                        for message in deferred {
                            if let Some(writer) = parts.writer.as_ref() {
                                if let Ok(mut guard) = writer.lock() {
                                    let _ = guard.append_message(&message);
                                    let _ = guard.ensure_flushed();
                                }
                            }
                            if let Ok(mut guard) = history.lock() {
                                guard.push(message);
                            }
                        }
                    }
                }
                // 只有从"忙"转为"空闲"的那一次才取队列；否则 `AgentSettled` 与包装层
                // 各发一次 `Working(false)` 时第二次会把下一条排队消息也弹出来覆盖掉。
                // 取出的文本必须走事件循环的 Enter 提交路径：`apply(Enter)` 只会
                // 返回 `TuiAction::Submit` 并清空编辑器，丢弃返回值就等于把排队输入吃掉。
                if was_busy && !state.retrying {
                    if let Some(next) = queued_inputs.pop_front() {
                        // 草稿不能阻止排队消息提交；先把草稿（含粘贴标记/图片）暂存起来，
                        // 排队消息提交动作完成后再原样放回编辑器。
                        let has_draft = !state.input.is_empty()
                            || !state.pastes.is_empty()
                            || !pending_images.is_empty();
                        queued_draft_restore = has_draft.then(|| EditorDraftRestore {
                            input: std::mem::take(&mut state.input),
                            cursor: state.cursor,
                            pastes: std::mem::take(&mut state.pastes),
                            paste_counter: state.paste_counter,
                            pending_images: std::mem::take(&mut pending_images),
                        });
                        state.pastes.clear();
                        state.paste_counter = 0;
                        state.input = next;
                        state.cursor = state.input.chars().count();
                        queued_submit_pending = true;
                        let _ = tx.send(TuiEvent::Enter);
                    }
                }
                dirty = true;
            }
            // F31/S1c：Esc 先取消正在跑的 `!` 命令（ref `agent-session.ts:3517-3526` `abortBash()`）。
            if matches!(event, TuiEvent::Escape) {
                let token = bash_cancel.lock().ok().and_then(|slot| {
                    slot.as_ref()
                        .map(tokio_util::sync::CancellationToken::clone)
                });
                if let Some(token) = token {
                    token.cancel();
                    dirty = true;
                    continue;
                }
            }
            // 扩展请求换模型（`pi.setModel`，来自 `host.action.call` 的 `setModel`）。
            // ref `agent-session.ts:2126-2141`：先查凭据，再写 `model_change`、重算
            // thinking 档位、派发 `model_select{source:"set"}`；这里是 TUI 侧真正执行。
            if let TuiEvent::SetModel {
                provider,
                id,
                request_id,
            } = &event
            {
                match parts.as_ref() {
                    Some(parts_ref) => match rebuild_provider(parts_ref, provider, id) {
                        Ok(built) => {
                            let previous_for_event = previous_model_json(parts_ref);
                            if let Ok(mut guard) = parts_ref.model_state.lock() {
                                guard.model_id.clone_from(id);
                                guard.provider_name.clone_from(provider);
                                guard.provider = built.provider;
                                guard.context_window = built.context_window;
                                guard.api.clone_from(&built.api);
                                guard.max_tokens = built.max_tokens;
                                guard.reasoning = built.reasoning;
                                guard.supports_images = built.supports_images;
                                guard.instruction_role.clone_from(&built.instruction_role);
                            }
                            refresh_model_window(&mut state, parts_ref, &history);
                            if let Some(writer) = parts_ref.writer.as_ref() {
                                if let Ok(mut guard) = writer.lock() {
                                    let _ = guard.append_model_change(provider, id);
                                }
                            }
                            let reasoning = crate::list_models::model_is_reasoning(
                                &state.agent_dir,
                                provider,
                                id,
                            );
                            // 先回执再发宿主通知：扩展命令 handler 正在等这个回执，
                            // 而 `set_ctx_model_object`/`emit_model_select` 会拿宿主锁；
                            // 先通知会与 handler 互等（实测 5s 超时后命令收到 false）。
                            crate::ext_tools::complete_model_switch(*request_id, true);
                            crate::ext_tools::set_ctx_model_object(
                                id,
                                provider,
                                reasoning,
                                built.context_window,
                            );
                            crate::ext_tools::emit_model_select_json(
                                built.model_json.clone(),
                                previous_for_event,
                                "set",
                            );
                            state.model = id.clone();
                            state.model_provider = provider.clone();
                            let per_model = crate::settings::model_thinking_level(
                                &state.agent_dir,
                                provider,
                                id,
                            );
                            state.thinking_level = per_model
                                .or_else(|| {
                                    crate::settings::default_thinking_level(&state.agent_dir)
                                })
                                .unwrap_or_else(|| state.thinking_level.clone());
                            crate::ext_tools::update_ctx_model(
                                None,
                                Some(state.thinking_level.as_str()),
                            );
                            let thinking_str = if reasoning && state.thinking_level != "off" {
                                format!(" (thinking: {})", state.thinking_level)
                            } else {
                                String::new()
                            };
                            let _ = apply(
                                &mut state,
                                TuiEvent::Status(format!("Switched to {id}{thinking_str}")),
                            );
                            true
                        }
                        Err(error) => {
                            crate::ext_tools::complete_model_switch(*request_id, false);
                            let _ = apply(
                                &mut state,
                                TuiEvent::Status(format!("Failed to set model: {error}")),
                            );
                            false
                        }
                    },
                    None => false,
                };
                if parts.is_none() {
                    crate::ext_tools::complete_model_switch(*request_id, false);
                }
                dirty = true;
                continue;
            }
            // 扩展请求中止（ref `types.ts:342` 的 `ctx.abort()`，来自 `host.action.call`
            // 的 `abort` 动作）。与 Esc 走**同一条**取消路径，但不依赖 `busy`：
            // ref 的 `abort()` 语义就是"中止当前 agent 操作"，没在跑时是无操作
            // （`agent-session.ts` 的 `abort()` 在空闲时直接返回）。
            // 真实使用方 `pi-agent-resilience` 只会在流进行中调用（`index.ts:116/227`）。
            if matches!(event, TuiEvent::AbortTurn) {
                let mut cancelled = false;
                if let Some(token) = compact_cancel.lock().ok().and_then(|slot| slot.clone()) {
                    token.cancel();
                    cancelled = true;
                }
                if let Some(token) = turn_cancel
                    .lock()
                    .ok()
                    .and_then(|slot| slot.as_ref().cloned())
                {
                    token.cancel();
                    cancelled = true;
                }
                // 有东西被取消就重绘（`Working` 行会随后被 `AgentSettled` 撤掉）；
                // 什么都没在跑时保持界面不动（ref 的空闲 `abort()` 是无操作）。
                if cancelled {
                    dirty = true;
                }
                continue;
            }
            // Escape 中止**正在进行的压缩**（ref `interactive-mode.ts:3562-3566`：
            // 压缩期间 `onEscape` 被换成 `session.abortCompaction()`）。
            // 优先于下面那条"中止回合"的分支：压缩时 `busy` 可能为假，
            // 不先判压缩就会直接落到普通 Escape 分支里什么都不做。
            if matches!(event, TuiEvent::Escape) && selector.is_none() {
                let token = compact_cancel
                    .lock()
                    .ok()
                    .and_then(|slot| slot.clone())
                    .filter(|token| !token.is_cancelled());
                if let Some(token) = token {
                    token.cancel();
                    dirty = true;
                    continue;
                }
            }
            // Escape 中止正在执行的回合（ref `interactive-mode.ts:3607-3613`
            // `escape` → `session.abort()`；重试倒计时期间同样生效）。
            if matches!(event, TuiEvent::Escape) && busy && selector.is_none() {
                let token = turn_cancel.lock().ok().and_then(|slot| {
                    slot.as_ref()
                        .map(tokio_util::sync::CancellationToken::clone)
                });
                if let Some(token) = token {
                    token.cancel();
                    dirty = true;
                    continue;
                }
            }
            // `app.model.select`（ref `keybindings.ts:116`，默认 `ctrl+l`）：
            // 打开模型选择器并把按键**改写成"/model + Enter"**，交给同一套命令分发。
            // `Model catalogs refreshed.` 是**面板内部**的一行（`/model` 构造选择器时
            // 已放进 `refresh_status`），不能再往 transcript push（会整体下移 2 行）。
            // 扩展的 **Markdown 脱敏**（ref `types.ts:1473` 的
            // `registerMarkdownTransformer`）：`pi-secrets` 用它把密钥换成掩码，
            // 保证不进终端 scrollback（`src/index.ts:326`）。
            //
            // 位置：事件进 `apply` **之前**统一处理一次，覆盖所有后续路径
            // （主路径、选择器路径、Ctrl+L 改写之前）。
            // 为什么不在渲染层做：渲染是纯函数且每帧调用，跨进程 RPC 逐帧跑代价太大；
            // 而变换器做的是**逐次字面量替换**（`redactCounted`），对增量与整段等价，
            // 因此逐块做与 ref「整段渲染前做」结果一致（不会漏跨块的密钥）。
            let event = sanitize_event_markdown(event);
            let mut event = event;
            if matches!(event, TuiEvent::CtrlL)
                && selector.is_none()
                && !busy
                && state.input.is_empty()
            {
                state.input = "/model".to_string();
                state.cursor = "/model".chars().count();
                event = TuiEvent::Enter;
                dirty = true;
            }
            // `app.suspend`（ref `keybindings.ts:96-99`，非 Windows 默认 `ctrl+z`）：
            // 恢复终端 → 给自己发 SIGTSTP → 回到前台后重新进 raw 并按整屏重画。
            if matches!(event, TuiEvent::CtrlZ) && selector.is_none() && !busy {
                // ref `interactive-mode.ts:4274-4300` `handleCtrlZ()`：
                // 1) 先把光标移到**内容末尾下方**并换行（否则 shell 提示符会接在
                //    最后一行 UI 内容之后，真机表现为 `[1]+ 已停止  ────…` 粘在一起）；
                // 2) 再恢复终端模式（raw/括号粘贴/kitty/光标显示）；
                // 3) 才给自己发 SIGTSTP。
                {
                    use std::io::Write as _;
                    let stop = pi_tui::diff::before_terminal_stop(&diff_state);
                    let mut stdout = std::io::stdout();
                    let _ = stdout.write_all(stop.as_bytes());
                    let _ = stdout.flush();
                }
                guard.restore();
                let pid = std::process::id().to_string();
                // 不引 libc：用系统 `kill` 给自己发 SIGTSTP；`SIGCONT` 后继续执行下一行。
                let _ = std::process::Command::new("kill")
                    .args(["-TSTP", &pid])
                    .status();
                guard = TerminalGuard::new()?;
                // 回前台时终端可能被重绘过：整屏重画。
                // 恢复后屏幕可能被 shell 提示符等内容覆盖：保留记账，但**强制清屏重绘**。
                diff_state.force_clear = true;
                dirty = true;
                continue;
            }
            // `/login` 无参面板：方向键移动、Enter 选定、Esc 取消（ref
            // `interactive-mode.ts:356-402` 的选择器交互；这里复用转录区面板）。
            if let Some((options, index)) = login_panel.as_mut() {
                match &event {
                    pi_tui::TuiEvent::HistoryPrev => {
                        if *index > 0 {
                            *index -= 1;
                        }
                        login_render(&mut state, options, *index);
                        dirty = true;
                        continue;
                    }
                    pi_tui::TuiEvent::HistoryNext => {
                        if *index + 1 < options.len() {
                            *index += 1;
                        }
                        login_render(&mut state, options, *index);
                        dirty = true;
                        continue;
                    }
                    pi_tui::TuiEvent::Escape => {
                        login_panel = None;
                        state.close_panel();
                        dirty = true;
                        continue;
                    }
                    pi_tui::TuiEvent::Enter => {
                        let chosen = options.get(*index).cloned();
                        let providers = state.login_providers.clone();
                        match chosen {
                            // 认证方式层：进入对应类型的 provider 列表
                            Some(item) if item.id.is_none() => {
                                let items = login_provider_items(&providers, item.auth_type);
                                if items.is_empty() {
                                    login_panel = None;
                                    state.close_panel();
                                    // 只在没有内置目录时才会走到这里；同一条提示不重复刷屏
                                    let notice =
                                        "No providers available for that authentication method.";
                                    let already = matches!(
                                        state.transcript.last(),
                                        Some(pi_tui::TranscriptItem::Status(last)) if last == notice
                                    );
                                    if !already {
                                        state.transcript.push(pi_tui::TranscriptItem::Status(
                                            notice.to_string(),
                                        ));
                                    }
                                } else {
                                    *options = items;
                                    *index = 0;
                                    login_render(&mut state, options, 0);
                                }
                            }
                            Some(item) => {
                                login_panel = None;
                                state.close_panel();
                                let name = item
                                    .label
                                    .split(" (")
                                    .next()
                                    .unwrap_or(&item.label)
                                    .to_string();
                                if matches!(item.auth_type, crate::login_options::AuthType::ApiKey)
                                {
                                    let notice = format!("Logging in to {name} (api_key).");
                                    state.pending_login_provider = item.id;
                                    state.input.clear();
                                    state.cursor = 0;
                                    state
                                        .transcript
                                        .push(pi_tui::TranscriptItem::Status(notice));
                                } else {
                                    let notice =
                                        format!("OAuth login for {name} is not supported yet.");
                                    state
                                        .transcript
                                        .push(pi_tui::TranscriptItem::Status(notice));
                                }
                            }
                            None => {
                                login_panel = None;
                                state.close_panel();
                            }
                        }
                        dirty = true;
                        continue;
                    }
                    // 面板打开时，其它按键保持原样交给后续流程
                    _other => {}
                }
            }
            // F38/K4：一轮扩展 UI 重渲染结束 ⇒ 允许下一轮状态变化再触发。
            if matches!(event, TuiEvent::UiRenderDone) {
                ui_render_pending = false;
                dirty = true;
                continue;
            }
            // ref `interactive-mode.ts:4116-4124`：Ctrl+C 双击（500 ms 窗口）退出。
            // 首次 Ctrl+C 只清编辑器并记时刻；窗口内第二次即 shutdown。
            if matches!(event, TuiEvent::Clear) {
                let now = std::time::Instant::now();
                let within_window =
                    last_ctrl_c.is_some_and(|last| now.duration_since(last).as_millis() < 500);
                last_ctrl_c = Some(now);
                if within_window {
                    break 'main;
                }
                let _ = apply(&mut state, event);
                dirty = true;
                continue;
            }
            let was_queued_enter = queued_submit_pending && matches!(&event, TuiEvent::Enter);
            let action = apply(&mut state, event);
            if was_queued_enter {
                queued_submit_pending = false;
                if let Some(draft) = queued_draft_restore.take() {
                    state.input = draft.input;
                    state.cursor = draft.cursor;
                    state.pastes = draft.pastes;
                    state.paste_counter = draft.paste_counter;
                    if matches!(action, TuiAction::Submit(_)) {
                        queued_draft_images_restore = Some(draft.pending_images);
                    } else {
                        pending_images = draft.pending_images;
                    }
                }
            }
            match action {
                TuiAction::ToggleThinking(hidden) => {
                    // ref `interactive-mode.ts:4431`：`settingsManager.setHideThinkingBlock()`
                    // —— 把新值写回 `settings.json`（保留未知键），下次启动生效。
                    if !state.agent_dir.as_os_str().is_empty() {
                        if let Err(error) =
                            crate::settings::set_hide_thinking_block(&state.agent_dir, hidden)
                        {
                            let _ = error;
                        }
                    }
                    dirty = true;
                }
                TuiAction::Exit => break 'main,
                TuiAction::Submit(text) => {
                    // 新的一轮用户输入 ⇒ 复位"本回合已尝试溢出恢复"（ref 在 user message_start 复位）。
                    overflow_attempted.store(false, std::sync::atomic::Ordering::SeqCst);
                    // 本次提交要附带的图片（`@file` 的图片附件）：只对**第一条**消息生效。
                    let submit_images = std::mem::take(&mut pending_images);
                    if let Some(images) = queued_draft_images_restore.take() {
                        pending_images = images;
                    }
                    // 扩展的 Markdown 脱敏同样覆盖**用户消息**（ref 把变换器同时传给
                    // `UserMessageComponent` 与 `AssistantMessageComponent`，
                    // `interactive-mode.ts:2137-2139`）。`pi-secrets` 靠它避免用户把
                    // 密钥粘进编辑器后又被回显到 scrollback。
                    let text = crate::ext_tools::transform_markdown(&text, cols);
                    // `/login <provider>` 已选定 provider：这次提交的是 API key。
                    // ref `interactive-mode.ts:6003-6040`（api_key 型对话框）。
                    if let Some(provider) = state.pending_login_provider.take() {
                        let path = if state.agent_dir.as_os_str().is_empty() {
                            None
                        } else {
                            Some(state.agent_dir.join("auth.json"))
                        };
                        let key = text.trim().to_string();
                        let login_result = if provider == crate::llama::PROVIDER_ID {
                            match path {
                                Some(path) => {
                                    let server_url = std::env::var("LLAMA_BASE_URL")
                                        .unwrap_or_else(|_| {
                                            crate::llama::DEFAULT_SERVER_URL.to_string()
                                        });
                                    crate::llama::save_config(
                                        &path,
                                        &server_url,
                                        (!key.is_empty()).then_some(key.as_str()),
                                    )
                                    .map_err(|error| error.to_string())
                                }
                                None => Err("Cannot write auth.json in this mode.".to_string()),
                            }
                        } else if key.is_empty() {
                            Err("API key must not be empty.".to_string())
                        } else if let Some(path) = path {
                            crate::auth_store::set_api_key(&path, &provider, &key)
                                .map_err(|error| error.to_string())
                        } else {
                            Err("Cannot write auth.json in this mode.".to_string())
                        };
                        let message = match login_result {
                            Ok(()) => {
                                if let Some(model) = model_after_login(&state.agent_dir, &provider)
                                {
                                    state.model = model;
                                }
                                if let Some(build) = rebuild.as_ref() {
                                    if let Some((built, model)) = build() {
                                        state.login_providers = built.login_providers.clone();
                                        parts = Some(built);
                                        if !model.is_empty() {
                                            state.model = model;
                                        }
                                    }
                                }
                                format!("Logged in to {provider}.")
                            }
                            Err(error) => format!("Login failed: {error}"),
                        };
                        state
                            .transcript
                            .push(pi_tui::TranscriptItem::Status(message));
                        dirty = true;
                        continue;
                    }
                    // P7-7f/perf：**回合串行化**。此前每次提交都无条件起一个新线程，
                    // 快速连发时会并发跑 N 个 agent 回合（各自持有完整上下文），
                    // 实测 30 轮快速输入 RSS 冲到 396 MB 并被 OOM 杀（退出码 137），
                    // 且多个回合的增量会交错写进同一 transcript（表现为内容错乱）。
                    if let Some(args) = crate::llama::parse_command(&text) {
                        let args = args.to_string();
                        let agent_dir = state.agent_dir.clone();
                        let notice_tx = tx.clone();
                        let refresh_tx = llama_tx.clone();
                        std::thread::spawn(move || {
                            let result = (|| -> Result<String, String> {
                                let runtime = tokio::runtime::Builder::new_current_thread()
                                    .enable_all()
                                    .build()
                                    .map_err(|error| error.to_string())?;
                                runtime
                                    .block_on(crate::llama::run_command(&agent_dir, &args))
                                    .map_err(|error| error.to_string())
                            })();
                            let ok = result.is_ok();
                            let (message, kind) = match result {
                                Ok(message) => (message, Some("info".to_string())),
                                Err(error) => (error, Some("error".to_string())),
                            };
                            let _ = notice_tx.send(TuiEvent::ExtensionNotice { message, kind });
                            let _ = refresh_tx.send(ok);
                        });
                        dirty = true;
                        continue;
                    }
                    // P9 E3：扩展命令优先（ref `agent-session.ts:1615-1625`：先命令、后 `input` 钩子）。
                    // F60/2：**命令执行不能阻塞主循环**（见 `ext_tools::spawn_command` 的注释）。
                    // 这里只解析；真正执行丢到后台线程，主循环继续处理事件，
                    // 于是 `ctx.ui.notify`/`setWidget` 的效果能立刻可见。
                    if let Some((name, args)) = crate::ext_tools::parse_command(&text) {
                        crate::ext_tools::spawn_command(name, args);
                        state.input.clear();
                        dirty = true;
                        continue;
                    }
                    // F23/S1：`/skill:<name> args` 展开（ref `agent-session.ts:1797-1821`）：
                    // 命中就把整条消息替换成 SKILL.md 的内容 + 参数，再走后续流程。
                    // 同时记下技能名：ref 在会话区渲染 `[skill] <name>` 组件
                    // （`skill-invocation-message.ts:32-56`），而不是把展开正文当用户消息显示。
                    let mut skill_invocation: Option<(String, String, String)> = None;
                    let text = match parts
                        .as_ref()
                        .map(|parts| pi_core::skills::expand_skill_command(&text, &parts.skills))
                    {
                        Some(Ok(Some(expanded))) => {
                            let name = text
                                .trim_start_matches("/skill:")
                                .split_whitespace()
                                .next()
                                .unwrap_or_default()
                                .to_string();
                            // 参数部分单独作为用户消息显示（golden：`[skill] …` 之后另起一行参数）。
                            let args = text
                                .trim_start_matches("/skill:")
                                .split_once(' ')
                                .map(|(_, rest)| rest.trim().to_string())
                                .unwrap_or_default();
                            skill_invocation = Some((name, args, expanded.clone()));
                            expanded
                        }
                        Some(Err((path, message))) => {
                            // ref `:1812-1819`：读失败 ⇒ 报错并原样放行。
                            crate::tui_notices::warn(format!("Error: {message} ({path})"));
                            text
                        }
                        Some(Ok(None)) | None => text,
                    };
                    // P9 E2：`input` 钩子（ref `agent-session.ts:1553-1572`）。`handled`
                    // 表示扩展已接管 —— 不进会话区、不排队、不跑 agent。
                    let streaming_behavior = if busy { Some("steer") } else { None };
                    let text = match crate::ext_tools::run_input_hooks(
                        &text,
                        "interactive",
                        streaming_behavior,
                    ) {
                        crate::ext_tools::InputOutcome::Handled => {
                            dirty = true;
                            continue;
                        }
                        crate::ext_tools::InputOutcome::Transform(text) => text,
                        crate::ext_tools::InputOutcome::Continue => text,
                    };
                    // F31/S1a：`!` / `!!` 输入分流（ref `interactive-mode.ts:3225-3240`）。
                    // 空命令（只有一个 `!`）**不算** bash，按普通提示词放行（ref 的 `if (command)`）。
                    if let Some(rest) = text.strip_prefix('!') {
                        let exclude = rest.starts_with('!');
                        let command = if exclude {
                            rest[1..].trim().to_string()
                        } else {
                            rest.trim().to_string()
                        };
                        if !command.is_empty() {
                            // F31/B1a：执行前派发 `user_bash`（ref `interactive-mode.ts:6732-6744`）。
                            let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
                            match crate::ext_tools::emit_user_bash(&command, exclude, &cwd) {
                                // ref `:6741-6744`：处理器抛错 ⇒ **不回退本地执行**。
                                crate::ext_tools::UserBash::Failed => continue,
                                // ref `:6747-6773`：扩展给了完整结果 ⇒ 直接采用（渲染 + 落会话）。
                                crate::ext_tools::UserBash::Result(value) => {
                                    let output = value
                                        .get("output")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or_default()
                                        .to_string();
                                    let exit_code =
                                        value.get("exitCode").and_then(serde_json::Value::as_i64);
                                    let cancelled = value
                                        .get("cancelled")
                                        .and_then(serde_json::Value::as_bool)
                                        .unwrap_or(false);
                                    let truncated = value
                                        .get("truncated")
                                        .and_then(serde_json::Value::as_bool)
                                        .unwrap_or(false);
                                    let full_output_path = value
                                        .get("fullOutputPath")
                                        .and_then(|v| v.as_str())
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string);
                                    state.transcript.push(
                                        crate::tui::TranscriptItem::BashExecution {
                                            command: command.clone(),
                                            output: output.clone(),
                                            exit_code,
                                            cancelled,
                                            truncated,
                                            full_output_path: full_output_path.clone(),
                                            exclude_from_context: exclude,
                                            running: false,
                                        },
                                    );
                                    let message = pi_ai::message::Message::BashExecution {
                                        command: command.clone(),
                                        output,
                                        exit_code,
                                        truncated,
                                        full_output_path,
                                        cancelled,
                                        timestamp: pi_core::timefmt::now_unix_millis(),
                                        exclude_from_context: Some(exclude),
                                        extra: serde_json::Map::new(),
                                    };
                                    let deferred =
                                        agent_busy.load(std::sync::atomic::Ordering::SeqCst);
                                    if deferred {
                                        if let Ok(mut guard) = pending_bash.lock() {
                                            guard.push(message.clone());
                                        }
                                    } else if let Some(parts) = parts.as_ref() {
                                        if let Some(writer) = parts.writer.as_ref() {
                                            if let Ok(mut guard) = writer.lock() {
                                                if let Err(error) = guard.append_message(&message) {
                                                    crate::tui_notices::warn(format!(
                                                        "pi-rs: 写 bashExecution 失败：{error}"
                                                    ));
                                                }
                                                if let Err(error) = guard.ensure_flushed() {
                                                    crate::tui_notices::warn(format!(
                                                        "pi-rs: 刷会话文件失败：{error}"
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                    if !deferred {
                                        if let Ok(mut guard) = history.lock() {
                                            guard.push(message);
                                        }
                                    }
                                    dirty = true;
                                    continue;
                                }
                                crate::ext_tools::UserBash::Operations(_)
                                | crate::ext_tools::UserBash::None => {}
                            }
                            // F31/S1b：真实执行。**不能在 TUI 主线程 `block_on`**（bash 工具依赖
                            // tokio 运行时，实测会卡死）⇒ 起独立线程、线程内自建 current-thread runtime。
                            state
                                .transcript
                                .push(crate::tui::TranscriptItem::BashExecution {
                                    command: command.clone(),
                                    output: String::new(),
                                    exit_code: None,
                                    cancelled: false,
                                    truncated: false,
                                    full_output_path: None,
                                    exclude_from_context: exclude,
                                    running: true,
                                });
                            let bash_cmd = command.clone();
                            let bash_tx = tx.clone();
                            let bash_parts = parts.as_ref().map(std::sync::Arc::clone);
                            let bash_history = std::sync::Arc::clone(&history);
                            let bash_cancel_for_thread = std::sync::Arc::clone(&bash_cancel);
                            let bash_busy = std::sync::Arc::clone(&agent_busy);
                            let bash_pending = std::sync::Arc::clone(&pending_bash);
                            // footer 刷新需要：系统消息 + 上下文窗口（`!` 不触发 MessageEnd，
                            // 所以这里自己算一次投影，见 notes/p9-f31）。
                            let bash_system = parts.as_ref().map(|p| p.system_message.clone());
                            let bash_window_tokens =
                                parts.as_ref().map_or(0, |p| context_window_of(p));
                            let bash_thinking_level = state.thinking_level.clone();
                            std::thread::spawn(move || {
                                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                                    .enable_all()
                                    .build()
                                else {
                                    crate::tui_notices::warn("pi-rs: 无法创建 bash 运行时");
                                    return;
                                };
                                use pi_core::tools::tool::Tool as _;
                                let tool = pi_core::tools::bash::BashTool;
                                let (provider, model) = bash_parts
                                    .as_ref()
                                    .and_then(|parts| {
                                        parts.model_state.lock().ok().map(|guard| {
                                            (guard.provider_name.clone(), guard.model_id.clone())
                                        })
                                    })
                                    .unzip();
                                let context = pi_core::tools::tool::ToolContext {
                                    cwd: std::env::current_dir()
                                        .unwrap_or_else(|_| std::path::PathBuf::from(".")),
                                    session_id: Some(crate::ext_tools::provider_session_id()),
                                    session_file: crate::ext_tools::session_file_path(),
                                    provider,
                                    model,
                                    thinking_level: Some(bash_thinking_level.clone()),
                                };
                                let cancel = tokio_util::sync::CancellationToken::new();
                                let bash_cancel_slot =
                                    std::sync::Arc::clone(&bash_cancel_for_thread);
                                if let Ok(mut slot) = bash_cancel_slot.lock() {
                                    *slot = Some(cancel.clone());
                                }
                                // F31/S1d：`invoke_with_progress` 的 `on_update` 逐块把输出送回 UI
                                // （ref `interactive-mode.ts:6793-6800` 的 `appendOutput(chunk)`）。
                                let chunk_tx = bash_tx.clone();
                                let streamed =
                                    std::sync::Arc::new(std::sync::Mutex::new(String::new()));
                                let streamed_for_cb = std::sync::Arc::clone(&streamed);
                                let on_update =
                                    move |partial: &pi_core::tools::tool::ToolResult| {
                                        let text: String = partial
                                            .content
                                            .iter()
                                            .filter_map(|block| match block {
                                                pi_core::tools::tool::ToolResultBlock::Text {
                                                    text,
                                                } => Some(text.clone()),
                                                pi_core::tools::tool::ToolResultBlock::Image {
                                                    ..
                                                } => None,
                                            })
                                            .collect::<Vec<_>>()
                                            .join("\n");
                                        if !text.is_empty() {
                                            if let Ok(mut guard) = streamed_for_cb.lock() {
                                                guard.push_str(&text);
                                            }
                                            let _ =
                                                chunk_tx.send(pi_tui::TuiEvent::BashChunk(text));
                                        }
                                    };
                                let result = runtime.block_on(tool.invoke_with_progress(
                                    serde_json::json!({ "command": bash_cmd.clone() }),
                                    &context,
                                    &cancel,
                                    &on_update,
                                ));
                                let output: String = result
                                    .content
                                    .iter()
                                    .filter_map(|block| match block {
                                        pi_core::tools::tool::ToolResultBlock::Text { text } => {
                                            Some(text.clone())
                                        }
                                        pi_core::tools::tool::ToolResultBlock::Image { .. } => None,
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                let cancelled = cancel.is_cancelled();
                                // 取消时用**已流式收到的输出**（ref 里取消不会追加工具自己的中止文案）。
                                let output = if cancelled {
                                    streamed.lock().map(|g| g.clone()).unwrap_or_default()
                                } else {
                                    output
                                };
                                if let Ok(mut slot) = bash_cancel_slot.lock() {
                                    *slot = None;
                                }
                                let exit_code = Some(i64::from(result.is_error));
                                // F31：从工具 `details` 回填截断信息（ref `bash-execution.ts:123-126`）。
                                let truncated = result
                                    .details
                                    .as_ref()
                                    .and_then(|d| d.get("truncated"))
                                    .and_then(serde_json::Value::as_bool)
                                    .unwrap_or(false);
                                let full_output_path = result
                                    .details
                                    .as_ref()
                                    .and_then(|d| d.get("fullOutputPath"))
                                    .and_then(|v| v.as_str())
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string);
                                let message = pi_ai::message::Message::BashExecution {
                                    command: bash_cmd,
                                    output: output.clone(),
                                    exit_code,
                                    truncated,
                                    full_output_path: full_output_path.clone(),
                                    cancelled,
                                    timestamp: pi_core::timefmt::now_unix_millis(),
                                    exclude_from_context: Some(exclude),
                                    extra: serde_json::Map::new(),
                                };
                                let deferred = bash_busy.load(std::sync::atomic::Ordering::SeqCst);
                                if deferred {
                                    if let Ok(mut guard) = bash_pending.lock() {
                                        guard.push(message.clone());
                                    }
                                } else if let Some(parts) = bash_parts.as_ref() {
                                    if let Some(writer) = parts.writer.as_ref() {
                                        if let Ok(mut guard) = writer.lock() {
                                            if let Err(error) = guard.append_message(&message) {
                                                crate::tui_notices::warn(format!(
                                                    "pi-rs: 写 bashExecution 失败：{error}"
                                                ));
                                            }
                                            if let Err(error) = guard.ensure_flushed() {
                                                crate::tui_notices::warn(format!(
                                                    "pi-rs: 刷会话文件失败：{error}"
                                                ));
                                            }
                                        }
                                    }
                                }
                                if !deferred {
                                    if let Ok(mut guard) = bash_history.lock() {
                                        guard.push(message);
                                    }
                                }
                                // `!` 命令不产生 assistant 消息 ⇒ 不会走 `MessageEnd`，footer 需要单独刷新。
                                // ref `compaction.ts:218-246` `estimateContextTokens`：**有 assistant usage 时**
                                // = 该 usage 的 `calculateContextTokens` + 其后消息的估算（system 不含在内，
                                // 它已在 usage 里）；**没有 usage 时**才退回逐条估算。
                                if !deferred && bash_window_tokens > 0 {
                                    // 复用 `MessageEnd` 的口径：`estimate_context_tokens` 内部就是
                                    // ref `compaction.ts:218-246`——有 usage 时 `usage + 其后消息`，
                                    // 无 usage 时逐条估算（system 排在最前）。
                                    let mut estimate_messages: Vec<pi_ai::message::Message> =
                                        Vec::new();
                                    if let Some(system) = bash_system.as_ref() {
                                        estimate_messages.push(system.clone());
                                    }
                                    if let Ok(guard) = bash_history.lock() {
                                        estimate_messages.extend(guard.iter().cloned());
                                    }
                                    let projected =
                                        pi_core::agent::compaction::estimate_context_tokens(
                                            &estimate_messages,
                                        )
                                        .tokens;
                                    let percent =
                                        projected as f64 / bash_window_tokens as f64 * 100.0;
                                    let window = if bash_window_tokens >= 1000 {
                                        format!("{}k", bash_window_tokens / 1000)
                                    } else {
                                        bash_window_tokens.to_string()
                                    };
                                    let _ = bash_tx.send(pi_tui::TuiEvent::Usage {
                                        input: 0,
                                        output: 0,
                                        percent: Some(percent),
                                        window,
                                        auto: true,
                                        cost: None,
                                        cache_read: 0,
                                        cache_write: 0,
                                        cache_hit_rate: None,
                                    });
                                }
                                let _ = bash_tx.send(pi_tui::TuiEvent::BashDone {
                                    output,
                                    exit_code,
                                    cancelled,
                                });
                            });
                            dirty = true;
                            continue;
                        }
                    }
                    if busy {
                        queued_inputs.push_back(text);
                        dirty = true;
                        continue;
                    }
                    busy = true;
                    agent_busy.store(true, std::sync::atomic::Ordering::SeqCst);
                    run_epoch = run_epoch.wrapping_add(1);
                    let run_epoch_for_thread = run_epoch;
                    // W3-2：用户消息进会话区（golden 形如 ` say hi`）；随后起一轮 agent run，
                    // 助手增量/工具调用/Working 由 `TuiEventSink` 经同一个 `tx` 送回本循环。
                    match skill_invocation {
                        Some((name, args, content)) => {
                            state
                                .transcript
                                .push(TranscriptItem::SkillInvocation { name, content });
                            if !args.is_empty() {
                                state.transcript.push(TranscriptItem::User(args));
                            }
                        }
                        None => state.transcript.push(TranscriptItem::User(text.clone())),
                    }
                    if let Some(parts) = parts.as_ref() {
                        let parts = std::sync::Arc::clone(parts);
                        let tx = tx.clone();
                        let history = std::sync::Arc::clone(&history);
                        let level_snapshot = state.thinking_level.clone();
                        let turn_cancel_slot = std::sync::Arc::clone(&turn_cancel);
                        let overflow_attempted_turn = std::sync::Arc::clone(&overflow_attempted);
                        std::thread::spawn(move || {
                            let concrete_sink = std::sync::Arc::new(
                                TuiEventSink::new(
                                    tx.clone(),
                                    context_window_of(&parts),
                                    parts.system_message.clone(),
                                )
                                .with_writer(parts.writer.clone())
                                .with_epoch(run_epoch_for_thread),
                            );
                            let sink: std::sync::Arc<dyn pi_core::agent::EventSink> =
                                concrete_sink.clone();
                            // P7-7f M：每轮都用**当前生效**的模型（Ctrl+P / `/model` 切换后立即生效）。
                            let (provider_now, config_now) = parts
                                .model_state
                                .lock()
                                .map(|state| {
                                    let mut config = parts.config.clone();
                                    config.model.clone_from(&state.model_id);
                                    config.api.clone_from(&state.api);
                                    config.provider.clone_from(&state.provider_name);
                                    config.max_completion_tokens = state.max_tokens;
                                    config.supports_images = state.supports_images;
                                    config.instruction_role.clone_from(&state.instruction_role);
                                    config.reasoning_model = state.reasoning;
                                    // 当前思考等级下发（ref `openai-completions.ts:925-928` /
                                    // `openai-responses-shared.ts` 的 `reasoning.effort`）。
                                    config.reasoning_effort =
                                        if state.reasoning && level_snapshot != "off" {
                                            Some(level_snapshot.clone())
                                        } else {
                                            None
                                        };
                                    (std::sync::Arc::clone(&state.provider), config)
                                })
                                .unwrap_or_else(|_| {
                                    (std::sync::Arc::clone(&parts.provider), parts.config.clone())
                                });
                            let mut agent_loop = pi_core::agent::AgentLoop::new(
                                provider_now,
                                parts.tools.clone(),
                                sink,
                                config_now,
                            );
                            // `before_agent_start`（ref `agent-session.ts:1703`）：
                            // 此前 TUI **完全不派发**它（只有 print 有），扩展的该钩子
                            // 在交互模式下不工作。语义与 print/rpc 一致：`systemPrompt`
                            // 覆盖生效，返回的 `message` 以 `role:"custom"` 排在用户消息之后
                            // （ref `agent-session.ts:1724-1745`）。
                            let system_for_hooks = parts.config.system.clone().unwrap_or_default();
                            let before_start =
                                crate::ext_tools::emit_before_agent_start(&text, &system_for_hooks);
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
                            // 图片附件：正文 + 图片块（ref `agent-session.ts:1716-1723`）。
                            let (text, submit_images) =
                                crate::file_args::build_user_content(&text, &submit_images);
                            let content = if submit_images.is_empty() {
                                pi_ai::UserContent::Text(text)
                            } else {
                                let mut blocks = vec![pi_ai::Content::Text {
                                    text,
                                    text_signature: None,
                                }];
                                for (data, mime_type) in submit_images {
                                    blocks.push(pi_ai::Content::Image {
                                        data,
                                        mime_type,
                                        extra: serde_json::Map::new(),
                                    });
                                }
                                pi_ai::UserContent::Blocks(blocks)
                            };
                            let user = pi_ai::message::Message::User {
                                content,
                                // 真实时间戳（毫秒）：会话层对拍要求与 TS 一致（truncate 用 0 会被
                                // compare-tui-layers 判不同；print 路径同样用真实时间）。
                                timestamp: std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map(|d| d.as_millis() as i64)
                                    .unwrap_or(0),
                                extra: serde_json::Map::new(),
                            };
                            // **提示词之前的压缩检查**（ref `agent-session.ts:1693-1698`）：
                            // 被中止/失败的回合走不到回合后的检查，只能在这里接住；
                            // `skip_aborted_check = false` 正是为此（回合后那次传 `true`）。
                            // 与回合后共用同一份判定与执行，不另写一套。
                            {
                                let last_assistant = parts
                                    .initial_messages
                                    .iter()
                                    .chain(
                                        history
                                            .lock()
                                            .map(|guard| guard.clone())
                                            .unwrap_or_default()
                                            .iter(),
                                    )
                                    .rev()
                                    .find_map(|message| {
                                        if let pi_ai::message::Message::Assistant(assistant) =
                                            message
                                        {
                                            Some((**assistant).clone())
                                        } else {
                                            None
                                        }
                                    })
                                    .or_else(|| {
                                        // 历史里没有 assistant 时回落到会话文件里的最后一条
                                        // （`-c` 之后的第一轮就是这种情况）。
                                        let path = parts.writer.as_ref().and_then(|writer| {
                                            writer
                                                .lock()
                                                .ok()
                                                .map(|guard| guard.path().to_path_buf())
                                        })?;
                                        let file =
                                            pi_core::session_io::SessionFile::read(&path).ok()?;
                                        file.entries.iter().rev().find_map(|entry| {
                                            if let pi_core::session::SessionEntry::Message {
                                                message:
                                                    pi_ai::message::Message::Assistant(assistant),
                                                ..
                                            } = entry
                                            {
                                                Some((**assistant).clone())
                                            } else {
                                                None
                                            }
                                        })
                                    });
                                if let Some(assistant) = last_assistant {
                                    let plan = auto_compaction_plan_for(&parts, &assistant, false);
                                    let plan = match plan {
                                        Some(plan)
                                            if plan.reason == "overflow"
                                                && plan.will_retry
                                                && plan.failure.is_none()
                                                && overflow_attempted_turn
                                                    .load(std::sync::atomic::Ordering::SeqCst) =>
                                        {
                                            Some(crate::auto_compaction::AutoCompactionPlan {
                                                failure: Some(OVERFLOW_RECOVERY_EXHAUSTED),
                                                ..plan
                                            })
                                        }
                                        other => other,
                                    };
                                    if let Some(plan) = plan {
                                        if plan.reason == "overflow"
                                            && plan.will_retry
                                            && plan.failure.is_none()
                                        {
                                            overflow_attempted_turn
                                                .store(true, std::sync::atomic::Ordering::SeqCst);
                                        }
                                        let label = if plan.reason == "overflow" {
                                            "Context overflow detected, Auto-compacting... (escape to cancel)"
                                        } else {
                                            "Auto-compacting... (escape to cancel)"
                                        };
                                        // ref `interactive-mode.ts:3553-3561`：压缩期间挂的是
                                        // **编辑器上边框里的指示器**（`CompactionStatusIndicator`，
                                        // 带 spinner），不是会话区里的一行静态文本。
                                        let _ = tx.send(TuiEvent::Indicator {
                                            kind: IndicatorKind::Compaction,
                                            label: label.to_string(),
                                        });
                                        if let Some(outcome) = run_auto_compaction(
                                            &parts,
                                            &plan,
                                            concrete_sink.as_ref(),
                                        ) {
                                            let _ = tx.send(TuiEvent::CompactionFinished {
                                                summary: outcome.summary.clone(),
                                                tokens_before: outcome.tokens_before,
                                                transcript: outcome.transcript.clone(),
                                            });
                                            if let Ok(mut guard) = history.lock() {
                                                *guard = outcome.messages.clone();
                                            }
                                        } else if plan.failure.is_some() {
                                            let message = plan.failure.unwrap_or_default();
                                            let _ = tx.send(TuiEvent::CompactionFailed(
                                                message.to_string(),
                                            ));
                                        } else {
                                            // 压缩真的失败了：溢出路径给 ref 的可执行文案
                                            // （"…Try reducing context or switching to a
                                            // larger-context model."），而不是泛化的一句
                                            // "Auto-compaction failed" —— 后者让用户只能反复
                                            // 手动重试（真机实测每次重试再刷 4 条相同 400）。
                                            let message = if plan.reason == "overflow" {
                                                "Error: Context overflow recovery failed. Try reducing context or switching to a larger-context model."
                                            } else {
                                                "Error: Auto-compaction failed"
                                            };
                                            let _ = tx.send(TuiEvent::CompactionFailed(
                                                message.to_string(),
                                            ));
                                        }
                                    }
                                }
                            }
                            // 落盘要跳过的前缀长度（=落盘前的历史条数；本轮的 user 不跳）。
                            let mut history_size =
                                history.lock().map(|guard| guard.len()).unwrap_or(0);
                            // 本轮请求的上下文 = 历史（前几轮的 user/assistant）+ 本条 user。
                            let mut messages = history
                                .lock()
                                .map(|guard| guard.clone())
                                .unwrap_or_default();
                            messages.push(user);
                            // `before_agent_start` 返回的 custom 消息在 user 之后
                            // （ref `agent-session.ts:1736-1745`）。
                            messages.extend(crate::ext_tools::before_agent_start_custom_messages(
                                &before_start.messages,
                            ));
                            // footer 百分比的口径：ref `compaction.ts:218-246 estimateContextTokens`
                            // 在没有 usage 时按**整个投影**估算（系统提示 + 历史 + 本轮输入）。
                            // 只算最后一条 assistant 会偏小（T10：我们 1.1% vs TS 1.2%）。
                            {
                                let mut projected = pi_core::agent::compaction::estimate_tokens(
                                    &parts.system_message,
                                );
                                for message in &messages {
                                    projected +=
                                        pi_core::agent::compaction::estimate_tokens(message);
                                }
                                concrete_sink.set_context_tokens(projected);
                            }
                            // 取消令牌随线程结束丢弃：TUI 退出时不阻塞在已无人接收的事件上。
                            let cancel = tokio_util::sync::CancellationToken::new();
                            if let Ok(mut slot) = turn_cancel_slot.lock() {
                                *slot = Some(cancel.clone());
                            }
                            // **只宣告本轮新消息**（ref `agent-loop.ts:209-216` 只宣告 pending）；
                            // 默认 `announce_from = 0` 会在每轮把**整段历史**重新宣告一遍，
                            // TUI 侧对每条 assistant 的 `message_end` 都会渲染一次错误提示 ⇒
                            // 第 k 轮屏幕上出现 k 份 `Error:`（真机"错误累计拼接"）。
                            agent_loop.set_announce_from(history_size);
                            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                            else {
                                concrete_sink.emit_settled();
                                return;
                            };
                            // **会话级 auto-retry**（ref `agent-session.ts:978-990` 的
                            // `_willRetryAfterAgentEnd` + `:1503` 的 `_prepareRetry`）：
                            // 本回合以"可重试错误"收尾且未到上限时，退避后**重跑整轮**。
                            // 默认上限 3 次、基础退避 2s（`settings.retry`）。
                            // 次数/退避来自 `settings.retry`（ref `getRetrySettings()`）。
                            let retry_max: u32 = retry_settings.max_retries;
                            let mut attempt: u32 = 0;
                            // `agent_before_settle` 要求续跑时要**再跑一轮**（ref
                            // `agent-session.ts:1546-1549`）。为了能回到这里重跑，
                            // retry 循环不再用 break 值返回结果，而是写进 `produced`。
                            // 续跑上限：扩展自己一般也有熔断，这里兜一层防失控。
                            const SETTLE_CONTINUE_LIMIT: u32 = 8;
                            let mut settle_rounds: u32 = 0;
                            // `agent_before_settle` 要求续跑时再跑一轮（ref `agent-session.ts:1546-1549`）。
                            // 整段「run + settle」因此包在这个外层循环里；回合真正结束时 `break 'settle`。
                            // 溢出恢复只允许一次（ref `_overflowRecoveryAttempted`，在
                            // `message_start(user)` 与"成功响应"两处复位；一个回合内不复位）。
                            let mut overflow_recovered = false;
                            // 本回合的新消息是否已落盘不再由包装层记账：`TuiEventSink`
                            // 在 `message_end` 逐条写入（与 ref `agent-session.ts:921-942` 同口径）。
                            'settle: loop {
                                let mut produced: Vec<pi_ai::message::Message>;
                                'retry: loop {
                                    agent_loop.set_retry_attempt(if attempt == 0 {
                                        None
                                    } else {
                                        Some(attempt)
                                    });
                                    concrete_sink.set_retry_attempt(attempt);
                                    // **请求前的 `context` 变换**（ref `runner.ts:1190-1219` 的
                                    // `emitContext`）：`context-gateway`（用户已装）在这里做
                                    // 投影层老化（把重复发送过的工具结果全文换成视图，
                                    // `index.ts:320-`）。此前 pi-rs 完全不派发 ⇒ 老化从未生效。
                                    //
                                    // 位置：每次**尝试**前都跑一次（重试时上下文可能已被
                                    // 上一轮的产物改变），但不改 `messages` 本身——变换只作用于
                                    // 这一次请求，会话历史保持原样（ref 同样是"投影"，不改历史）。
                                    let request_messages =
                                        crate::ext_tools::transform_context(messages.clone());
                                    let result = runtime.block_on(pi_core::agent::run::run_loop(
                                        &agent_loop,
                                        request_messages,
                                        &cancel,
                                    ));
                                    let Ok(produced_now) = result else {
                                        // **必须结算**：`run_loop` 出错（含被 `ctx.abort()`
                                        // 取消导致的提前返回）时，这里原来的 `return` 会直接
                                        // 结束线程 ⇒ 屏幕永远停在 `Working` 行上；错误路径
                                        // 没有尾部工作，下面的 `emit_settled()` 会发出唯一的
                                        // `Working(false)`。
                                        // **取消时不要在这里再发中止文案**：abort 产生的
                                        // assistant 消息由 `assistant_notice` 渲染
                                        // （`StopReason::Aborted` ⇒ `Operation aborted`），
                                        // 这里再发一条会让屏幕上出现**两条**
                                        // （真机反馈"Operation aborted 出现了 2 次"）。
                                        // 失败/取消的收尾同样派发（ref 在会话收尾路径上，
                                        // 与回合成功与否无关）。已定稿的消息由 sink 逐条落盘。
                                        let outcome = if cancel.is_cancelled() {
                                            "aborted"
                                        } else {
                                            crate::ext_tools::boundary_outcome(&messages)
                                        };
                                        let _ =
                                            crate::ext_tools::emit_agent_before_settle_with_messages(
                                                outcome,
                                                &messages,
                                            );
                                        concrete_sink.emit_settled();
                                        return;
                                    };
                                    let last_error =
                                        produced_now.last().and_then(|message| match message {
                                            pi_ai::message::Message::Assistant(assistant) => {
                                                Some((
                                                    assistant.stop_reason,
                                                    assistant.error_message.clone(),
                                                ))
                                            }
                                            _other => None,
                                        });
                                    let retryable =
                                        last_error.as_ref().is_some_and(|(reason, error)| {
                                            pi_ai::ProviderError::is_retryable_message_text(
                                                reason,
                                                error.as_deref(),
                                            )
                                        });
                                    if !retryable || !retry_settings.enabled || attempt >= retry_max
                                    {
                                        // 只有"最后一次仍然可重试"才是真失败；重试成功后 `attempt>0`
                                        // 但 `retryable=false`，不能报 `Retry failed`（真机表现为成功
                                        // 之后仍显示重试失败）。
                                        let gave_up = attempt > 0 && retryable;
                                        if gave_up {
                                            // 退避指示器是**瞬时**的（ref `RetryStatusIndicator`）：
                                            // 先撤掉，再打最终失败文案，否则上边框会一直挂着
                                            // `Retrying (3/3) in 1s...`。
                                            let _ = tx.send(TuiEvent::ClearIndicator {
                                                kind: IndicatorKind::Retry,
                                            });
                                            // 最后一次仍失败：ref 的 `showError`
                                            // `Retry failed after N attempts: <err>`
                                            // （`interactive-mode.ts:3631`）。
                                            let detail = last_error
                                                .as_ref()
                                                .and_then(|(_reason, error)| error.clone())
                                                .unwrap_or_else(|| String::from("Unknown error"));
                                            // ref `interactive-mode.ts:3631` 走的是 `showError`：
                                            // 正文带 `Error: ` 前缀、按错误色渲染；
                                            // 不是 dim 的状态行。
                                            let _ = tx.send(TuiEvent::AssistantNotice(format!(
                                                "Error: Retry failed after {attempt} attempts: {detail}"
                                            )));
                                        }
                                        if !gave_up {
                                            // 成功/取消：退避指示器是瞬时的，撤掉。
                                            let _ = tx.send(TuiEvent::ClearIndicator {
                                                kind: IndicatorKind::Retry,
                                            });
                                        }
                                        // 同上：中止文案由 abort 的 assistant 消息渲染，
                                        // 这里不再重复发送。
                                        produced = produced_now;
                                        break 'retry;
                                    }
                                    // ref `agent-session.ts:3403-3404` 的 `_omitRecoveryAttempt`：
                                    // 失败尝试已经按 `message_end` 落盘，重试前用 `context_edit`
                                    // 把它从模型投影里移除（原始历史仍保留）。
                                    if let Some(entry_id) = concrete_sink.last_assistant_entry() {
                                        if let Some(writer) = parts.writer.as_ref() {
                                            if let Ok(mut guard) = writer.lock() {
                                                if let Err(error) =
                                                    guard.append_context_edit(&entry_id)
                                                {
                                                    crate::tui_notices::warn(format!(
                                                        "pi-rs: 写 context_edit 失败：{error}"
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                    attempt += 1;
                                    // **指数退避**：TS 实测第 1/2/3 次分别是 2s / 4s / 8s
                                    // （`agent-session.ts:1503` 的 `_prepareRetry` 每次翻倍）。
                                    // **指数退避**：ref `retryDelayMs` = `baseDelayMs * 2^(attempt-1)`
                                    // 再按 `maxAgentDelayMs` 封顶（默认 2s / 4s / 8s，上限 60s）。
                                    let delay_ms = retry_settings.delay_ms(attempt);
                                    // ref `status-indicator.ts:54-63` 的倒计时文案。
                                    // ref `status-indicator.ts:52-66`（`RetryStatusIndicator`）：
                                    // 退避挂在**编辑器上边框的指示器**里（带 spinner + 倒计时），
                                    // 不是会话区的一行静态文本。
                                    let _ = tx.send(TuiEvent::Indicator {
                                        kind: IndicatorKind::Retry,
                                        label: format!(
                                            "Retrying ({attempt}/{retry_max}) in {}s... (escape to cancel)",
                                            delay_ms / 1000
                                        ),
                                    });
                                    // 分片睡眠：Escape 取消（ref 重试期同样响应 interrupt），
                                    // 同时**每秒刷新**倒计时文案（ref `status-indicator.ts:54-63`：
                                    // `Retrying (n/3) in Xs... (escape to cancel)`，X 逐秒递减）。
                                    let mut waited = 0_u64;
                                    let mut shown_seconds = delay_ms / 1000;
                                    while waited < delay_ms {
                                        if cancel.is_cancelled() {
                                            break;
                                        }
                                        std::thread::sleep(std::time::Duration::from_millis(50));
                                        waited += 50;
                                        let left = delay_ms.saturating_sub(waited);
                                        // ref 的倒计时**到 1 就执行**（不出现 `in 0s`）。
                                        let seconds = left.div_ceil(1000).max(1);
                                        if seconds != shown_seconds {
                                            shown_seconds = seconds;
                                            let _ = tx.send(TuiEvent::Indicator {
                                                kind: IndicatorKind::Retry,
                                                label: format!(
                                                    "Retrying ({attempt}/{retry_max}) in {seconds}s... (escape to cancel)"
                                                ),
                                            });
                                        }
                                    }
                                    if cancel.is_cancelled() {
                                        // 取消重试：退避指示器同样是瞬时的。
                                        let _ = tx.send(TuiEvent::ClearIndicator {
                                            kind: IndicatorKind::Retry,
                                        });
                                        produced = produced_now;
                                        break 'retry;
                                    }
                                    // ref `turn_start` 会用 Working 指示器替换退避中的 Retry
                                    // 指示器（`interactive-mode.ts:3305-3311`）。这里在退避结束、
                                    // 下一轮尝试开始前先撤掉 Retry，否则 `state.indicator` 一直
                                    // 压过 `state.working`，整个重试回合都停在
                                    // `Retrying (n/N) in 1s...` 而不恢复成 Working。
                                    let _ = tx.send(TuiEvent::ClearIndicator {
                                        kind: IndicatorKind::Retry,
                                    });
                                }

                                // **回合结束后的自动压缩**（ref `agent-session.ts:2579-2598`
                                // 的 `_checkCompaction`，调用点在 `_handlePostAgentRun` `:1522`）。
                                // TUI 此前完全没有这一环：print/rpc 都有，只有交互模式在回合结束后
                                // 直接 settle ⇒ 上下文越过窗口后每个请求都 400，且重试还在往上加
                                // token（真机现象）。三种情形见 `run_auto_compaction` 的文档。
                                let last_assistant = produced.iter().rev().find_map(|message| {
                                    if let pi_ai::message::Message::Assistant(assistant) = message {
                                        Some((**assistant).clone())
                                    } else {
                                        None
                                    }
                                });
                                if let Some(assistant) = last_assistant {
                                    // 状态行必须在摘要请求**之前**出现（ref `:2769` 早于 `:2828`），
                                    // 文案照 `status-indicator.ts:85-99`。
                                    let plan_label =
                                        auto_compaction_plan_for(&parts, &assistant, true);
                                    // **同一回合只做一次溢出恢复**（ref `_overflowRecoveryAttempted`，
                                    // 用户新消息时复位）：第二次溢出不再发摘要请求，直接给可执行文案。
                                    let plan_label = match plan_label {
                                        Some(plan)
                                            if plan.reason == "overflow"
                                                && plan.will_retry
                                                && plan.failure.is_none()
                                                && overflow_attempted_turn
                                                    .load(std::sync::atomic::Ordering::SeqCst) =>
                                        {
                                            Some(crate::auto_compaction::AutoCompactionPlan {
                                                failure: Some(OVERFLOW_RECOVERY_EXHAUSTED),
                                                ..plan
                                            })
                                        }
                                        other => other,
                                    };
                                    // 只在**确实会压缩**时点状态行（ref 给不出方案时一个事件都不发）。
                                    let will_attempt = plan_label
                                        .as_ref()
                                        .is_some_and(|plan| plan.failure.is_none());
                                    if will_attempt {
                                        if plan_label.as_ref().is_some_and(|plan| {
                                            plan.reason == "overflow" && plan.will_retry
                                        }) {
                                            overflow_attempted_turn
                                                .store(true, std::sync::atomic::Ordering::SeqCst);
                                        }
                                        let label = if plan_label
                                            .as_ref()
                                            .is_some_and(|plan| plan.reason == "overflow")
                                        {
                                            "Context overflow detected, Auto-compacting... (escape to cancel)"
                                        } else {
                                            "Auto-compacting... (escape to cancel)"
                                        };
                                        let _ = tx.send(TuiEvent::Indicator {
                                            kind: IndicatorKind::Compaction,
                                            label: label.to_string(),
                                        });
                                    }
                                    let outcome = plan_label.as_ref().and_then(|plan| {
                                        run_auto_compaction(&parts, plan, concrete_sink.as_ref())
                                    });
                                    if let Some(outcome) = outcome {
                                        // 屏幕：先按 `buildContextEntries` 重建会话区、再追加压缩块
                                        // （ref `interactive-mode.ts:3577-3596`）。
                                        let _ = tx.send(TuiEvent::CompactionFinished {
                                            summary: outcome.summary.clone(),
                                            tokens_before: outcome.tokens_before,
                                            transcript: outcome.transcript.clone(),
                                        });
                                        // 进程内上下文换成压缩后的投影（下一轮请求体用它）。
                                        messages = outcome.messages.clone();
                                        if let Ok(mut guard) = history.lock() {
                                            *guard = outcome.messages.clone();
                                        }
                                        history_size = messages.len();
                                        if outcome.will_retry
                                            && !overflow_recovered
                                            && !cancel.is_cancelled()
                                        {
                                            // 重跑该回合一次（ref `:2694` 的
                                            // `_overflowRecoveryAttempted = true`）：不新增 user 消息，
                                            // 直接拿压缩后的上下文再请求一次。
                                            overflow_recovered = true;
                                            attempt = 0;
                                            concrete_sink.set_retry_attempt(0);
                                            continue 'settle;
                                        }
                                        // Case 2/3：压缩完不重跑，继续本轮收尾。
                                        produced = messages.clone();
                                        history_size = produced.len();
                                    } else if plan_label
                                        .as_ref()
                                        .is_some_and(|plan| plan.failure.is_some())
                                    {
                                        // 溢出恢复已试过一次：ref 只发一条失败 `compaction_end`。
                                        let message = plan_label
                                            .as_ref()
                                            .and_then(|plan| plan.failure)
                                            .unwrap_or_default();
                                        let _ = tx
                                            .send(TuiEvent::CompactionFailed(message.to_string()));
                                    } else if will_attempt {
                                        // 已点过状态行却没压成：溢出路径给 ref 的可执行文案
                                        // （与回合后那次同口径，见上方注释）。
                                        let message = if plan_label
                                            .as_ref()
                                            .is_some_and(|plan| plan.reason == "overflow")
                                        {
                                            "Error: Context overflow recovery failed. Try reducing context or switching to a larger-context model."
                                        } else {
                                            "Error: Auto-compaction failed"
                                        };
                                        let _ = tx
                                            .send(TuiEvent::CompactionFailed(message.to_string()));
                                    }
                                }

                                // ref `agent-session.ts:875-876`：`agent_settled` 是**整轮结束**
                                // （含所有重试尝试）之后的事件，由包装层发——print 路径也正是这样做的
                                // （`print_mode.rs:645`，在它自己的重试循环之后）。`run_loop` 只发
                                // `agent_start`/`agent_end`，所以这里必须补发，否则：
                                // ① 扩展（`pi-agent-resilience` 的预算记账/状态复位）永远收不到；
                                // ② 屏幕上 `Working` 行只能靠 `agent_end` 的路径撤掉，
                                //    abort 之后会一直挂着（用户看到"卡住"）。
                                // 直接复用 `TuiEventSink` 的映射：发一条 `AgentSettled`
                                // 走与 `run_loop` 内事件完全相同的路径（含扩展派发）。
                                // F77：`agent_before_settle`（ref `agent-session.ts:1531-1545`
                                // 在**会话层**派发，不区分运行模式）。此前只有 `--print` 有，
                                // TUI/rpc 从不派发 ⇒ `pi-handoff-gate` 的核心续跑机制在交互
                                // 模式下完全不工作。
                                //
                                // **本卡只做派发与条目落盘**：`should_continue` 要真的再跑
                                // 一轮需要在本事件循环外再套一层，改动面超出单卡范围，
                                // 已记入 LIMITATIONS。扩展追加的可见消息（熔断说明）
                                // 通过下面的 `entries` 落盘后由既有的消息事件渲染。
                                // **先撤 `Working` 再派发 settle**：ref 的顺序是
                                // `agent_end`（`interactive-mode.ts:3529` 的
                                // `clearStatusIndicator("working")`）→ `agent_before_settle`
                                // （`agent-session.ts:1531`）→ `agent_settled`。
                                // pi-rs 原来只在 `agent_settled` 撤，而它排在
                                // 会话落盘必须早于边界事件：扩展可能等待长退避，用户 Ctrl+D 强退时
                                // 本轮消息已经可恢复。
                                // `emit_agent_before_settle` 的**同步宿主往返**之后
                                // ⇒ 装了多个扩展时"按 Esc 后 Working 迟迟不消失"（真机反馈）。
                                // 放在 `AgentEnd` 映射里会让工具流中途就撤、与既有对拍冲突，
                                // 所以定位在这里（settle 之前、run 结束之后）。
                                // 若扩展要求续跑，下一轮 `run_loop` 会重新发 `AgentStart`
                                // ⇒ `Working(true)` 再点亮，顺序不受影响。
                                let settle =
                                    crate::ext_tools::emit_agent_before_settle_with_messages(
                                        crate::ext_tools::boundary_outcome(&produced),
                                        &produced,
                                    );
                                let settle_messages = if settle.entries.is_empty() {
                                    Vec::new()
                                } else {
                                    match crate::ext_tools::boundary_entries_to_messages(
                                        &settle.entries,
                                    ) {
                                        Some(messages) => messages,
                                        None => {
                                            crate::tui_notices::warn(
                                                "pi-rs: agent_before_settle 返回了无效的 boundary entries（整批忽略）",
                                            );
                                            Vec::new()
                                        }
                                    }
                                };
                                if !settle_messages.is_empty() {
                                    if let Some(writer) = parts.writer.as_ref() {
                                        if let Ok(mut handle) = writer.lock() {
                                            for message in &settle_messages {
                                                let _ = handle.append_message(message);
                                            }
                                        }
                                    }
                                }
                                // F78：**续跑**（ref `agent-session.ts:1546-1549`）。扩展要求
                                // 继续时，用它给的 entries 把上下文推进到"最后一条不是
                                // assistant"（那正是 ref `canContinue` 的条件），再跑一轮——
                                // 不带新的 user 消息（ref 同样如此）。
                                // **取消之后不再续跑**（ref `agent-session.ts:1543`：
                                // `if (this._abortDuringBeforeSettle) return false;`）。
                                // 此前 ESC 取消后 `agent_before_settle` 仍可能返回 continue，
                                // 于是再跑一轮，第二轮又看到 `cancel.is_cancelled()` 仍为真 ⇒
                                // 屏幕上出现**两条** `Operation aborted`（真机反馈）。
                                let entries_valid =
                                    settle.entries.is_empty() || !settle_messages.is_empty();
                                if settle.should_continue && settle_messages.is_empty() {
                                    crate::tui_notices::warn(
                                        "pi-rs: agent_before_settle requested continuation without runnable model context",
                                    );
                                }
                                if !cancel.is_cancelled()
                                    && settle.should_continue
                                    && settle_rounds < SETTLE_CONTINUE_LIMIT
                                    && entries_valid
                                    && !settle_messages.is_empty()
                                {
                                    settle_rounds += 1;
                                    messages = produced;
                                    messages.extend(settle_messages);
                                    history_size = messages.len();
                                    concrete_sink.set_retry_attempt(0);
                                    continue 'settle;
                                }
                                // 把本轮**新产出**并入历史（供下一轮请求体）。
                                // `produced` 是整段上下文（前 `history_size` 条是我们传进去的历史），
                                // 全量并入会让历史每轮**翻倍**：真机表现就是"越往后轮次 Working
                                // 等得越久"（离线实测请求体 5.8k→33MB、第 20 轮 21 秒）。
                                if let Ok(mut guard) = history.lock() {
                                    guard.extend(
                                        produced_tail(history_size, &produced).iter().cloned(),
                                    );
                                }
                                messages.extend(produced);
                                // footer 用量：percent 照 ref `agent-session.ts:3893-3895` 的口径
                                // （`estimateProjectedContextTokens(...).tokens / contextWindow × 100`）用
                                // `estimate_context_tokens` 近似；格式照 `footer.ts:150-155`。
                                let estimate =
                                    pi_core::agent::compaction::estimate_context_tokens_with_system(
                                        &parts.system_message,
                                        &messages,
                                    );
                                let (input, output) = messages
                                    .iter()
                                    .rev()
                                    .find_map(|message| {
                                        // 不用 match 的通配分支（lint-banned 禁止对核心枚举用 ）。
                                        if let pi_ai::message::Message::Assistant(assistant) =
                                            message
                                        {
                                            Some((assistant.usage.input, assistant.usage.output))
                                        } else {
                                            None
                                        }
                                    })
                                    .unwrap_or((0, 0));
                                let window_tokens = context_window_of(&parts);
                                let window = if window_tokens >= 1000 {
                                    format!("{}k", window_tokens / 1000)
                                } else {
                                    window_tokens.to_string()
                                };
                                let percent = if window_tokens == 0 {
                                    None
                                } else {
                                    Some(estimate.tokens as f64 / window_tokens as f64 * 100.0)
                                };
                                // 回合结束时只更新**百分比**（`estimate` 是整段上下文的投影口径，
                                // ref `footer.ts:150-155`）；累计用量已由本轮 `message_end` 累加，
                                // 这里再传一次会双计 ⇒ input/output 传 0。
                                let _ = input;
                                let _ = output;
                                // footer 的 `↑n ↓n $x` 取**整个会话条目**的求和（ref `footer.ts:86-105`）：
                                // 事件累加会在压缩/续写后与 TS 不一致，也会让数字"变小"。
                                let totals = match parts.writer.as_ref() {
                                    Some(writer) => writer.lock().map_or_else(
                                        |_| crate::session_writer::UsageTotals::default(),
                                        |guard| {
                                            crate::session_writer::session_usage_totals(
                                                guard.path(),
                                            )
                                        },
                                    ),
                                    None => crate::session_writer::UsageTotals::default(),
                                };
                                let _ = tx.send(TuiEvent::UsageTotals {
                                    input: totals.input,
                                    output: totals.output,
                                    cache_read: totals.cache_read,
                                    cache_write: totals.cache_write,
                                    cache_hit_rate: totals.cache_hit_rate,
                                    cost: totals.cost,
                                    percent,
                                    window,
                                });
                                // 全部尾部工作（历史合并、上下文估算、用量统计、UsageTotals）
                                // 完成之后才结算：`emit_settled()` 发出的唯一一条
                                // `RunWorking(false)` 才会把 busy 置空闲并触发排队输入。
                                concrete_sink.emit_settled();
                                // 回合真正结束：跳出外层续跑循环。**这一句不能少**——
                                // 少了它 `'settle: loop` 会原地空转，`agent_before_settle`
                                // 被反复派发（实测 13 次而不是 3 次）。
                                break 'settle;
                            }
                        });
                    }
                    dirty = true;
                }
                TuiAction::Command(name) => {
                    // 已知内建命令（P7-6/W2）：本批只实现 `/quit`、`/session`、`/hotkeys`、`/settings`、`/model`。
                    // 命令名只取首词，参数留在 `name` 里（ref `/login <provider>` :3172）
                    let command_word = name.split_whitespace().next().unwrap_or_default();
                    match command_word {
                        "quit" => break,
                        "session" => {
                            // `/session` 面板（golden-tui/T04 实测形状与字段顺序）：文件/ID/消息统计/token/Cache Warming。
                            let path = parts
                                .as_ref()
                                .and_then(|parts| parts.writer.as_ref())
                                .and_then(|writer| {
                                    writer
                                        .lock()
                                        .ok()
                                        .map(|handle| handle.path().display().to_string())
                                })
                                .unwrap_or_else(|| "(未写会话)".to_string());
                            let id = parts
                                .as_ref()
                                .and_then(|parts| parts.writer.as_ref())
                                .and_then(|writer| {
                                    writer.lock().ok().and_then(|handle| handle.header_id())
                                })
                                .unwrap_or_else(|| "(no-id)".to_string());
                            // **真实统计**（ref `interactive-mode.ts:6432-6470` 的
                            // `handleSessionCommand` 读 `session.getSessionStats()`）。
                            // 此前这里全是硬编码 0：面板永远显示 `Total: 0 / User: 0 / …`
                            // —— 用户打开它只会看到"会话是空的"，与真实状态无关。
                            let stats = parts
                                .as_ref()
                                .map(|parts| crate::session_writer::session_message_stats(parts));
                            let (total, user, assistant, tool_calls, tool_results) =
                                stats.unwrap_or((0, 0, 0, 0, 0));
                            let totals = parts
                                .as_ref()
                                .map(|parts| crate::session_writer::usage_totals_of_parts(parts));
                            let (token_input, token_output, token_total) = totals
                                .map(|totals| {
                                    // ref `:6458-6461`：`Input` 是**完整提示量**
                                    // （`input + cacheRead + cacheWrite`）。
                                    let prompt =
                                        totals.input + totals.cache_read + totals.cache_write;
                                    (prompt, totals.output, prompt + totals.output)
                                })
                                .unwrap_or((0, 0, 0));
                            let panel = vec![
                                " Session Info".to_string(),
                                String::new(),
                                format!(" File: {path}"),
                                format!(" ID: {id}"),
                                String::new(),
                                " Messages".to_string(),
                                format!(" Total: {total}"),
                                format!(" User: {user}"),
                                format!(" Assistant: {assistant}"),
                                format!(" Tools: {tool_calls} calls, {tool_results} results"),
                                String::new(),
                                " Tokens".to_string(),
                                format!(" Input: {token_input}"),
                                format!(" Output: {token_output}"),
                                format!(" Total: {token_total}"),
                                String::new(),
                                " Cache Warming".to_string(),
                                // ref `interactive-mode.ts:6474-6475`：Mode 读
                                // `settingsManager.getCacheWarmingMode()`；pi-rs 没有预热
                                // 运行时，Status 保持 ref 在不可用时的措辞
                                // （`:6475` 的 `Inactive (cache warming unavailable)`）。
                                format!(
                                    " Mode: {}",
                                    parts
                                        .as_ref()
                                        .map(|parts| {
                                            std::fs::read_to_string(
                                                parts.agent_dir.join("settings.json"),
                                            )
                                            .ok()
                                            .and_then(|text| crate::settings::parse(&text).ok())
                                            // `cache_warming_mode()` 返回借用，这里转成
                                            // 拥有所有权的字符串以免把临时 `settings` 带出作用域。
                                            .map(|settings| {
                                                settings.cache_warming_mode().to_string()
                                            })
                                            .unwrap_or_else(|| "streaming".to_string())
                                        })
                                        .unwrap_or_else(|| "streaming".to_string())
                                ),
                                // **保持 golden 的既有措辞**：T04 的 TS 录制是
                                // `Inactive (waiting for first request)`。
                                // ref `:6475` 在"有运行时但还没决策"时也用这一句；
                                // 改成 `unavailable` 会翻 golden（实测 T04 变 different）。
                                " Status: Inactive (waiting for first request)".to_string(),
                            ];
                            {
                                let palette = pi_tui::theme::Palette::of(&pi_tui::theme::resolve(
                                    &state.theme_name,
                                ));
                                let spans = panel_spans_for(&panel, &palette);
                                if spans.is_empty() {
                                    state.open_panel(pi_tui::PanelPlacement::Transcript, panel);
                                } else {
                                    state.open_panel_with_spans(
                                        pi_tui::PanelPlacement::Transcript,
                                        panel,
                                        spans,
                                    );
                                }
                            }
                        }
                        "hotkeys" => {
                            // `/hotkeys`：多段快捷键表格（数据来自 golden 的逐字转录；画在会话区）。
                            let lines: Vec<String> = pi_tui::HOTKEYS_LINES
                                .iter()
                                .map(|line| (*line).to_string())
                                .collect();
                            {
                                let palette = pi_tui::theme::Palette::of(&pi_tui::theme::resolve(
                                    &state.theme_name,
                                ));
                                let spans = panel_spans_for(&lines, &palette);
                                if spans.is_empty() {
                                    state.open_panel(pi_tui::PanelPlacement::Transcript, lines);
                                } else {
                                    state.open_panel_with_spans(
                                        pi_tui::PanelPlacement::Transcript,
                                        lines,
                                        spans,
                                    );
                                }
                            }
                        }
                        "login" => {
                            // ref `interactive-mode.ts:3171-3175`：`/login [provider]`。带
                            // providerRef 且命中唯一 api_key 型 provider 时直接进 key 输入态
                            // （ref `startProviderLogin` :5708-5716），否则弹 provider 面板。
                            let provider_ref = name
                                .split_once(' ')
                                .map(|(_, rest)| rest.trim().to_string())
                                .filter(|value| !value.is_empty());
                            let options =
                                crate::login_options::login_options(&state.login_providers);
                            let matched: Vec<_> = match provider_ref.as_ref() {
                                Some(provider_ref) => options
                                    .iter()
                                    .filter(|option| {
                                        option.id.eq_ignore_ascii_case(provider_ref)
                                            || option.name.eq_ignore_ascii_case(provider_ref)
                                    })
                                    .collect(),
                                None => Vec::new(),
                            };
                            // 同一 provider 同时有 oauth 与 api_key 时（如 anthropic），
                            // 优先走已实现的 api_key（ref 会先问认证方式；OAuth 尚未实现）。
                            let matched_api_key: Vec<_> = matched
                                .iter()
                                .copied()
                                .filter(|option| {
                                    matches!(
                                        option.auth_type,
                                        crate::login_options::AuthType::ApiKey
                                    )
                                })
                                .collect();
                            let matched = if matched_api_key.is_empty() {
                                matched
                            } else {
                                matched_api_key
                            };
                            match (provider_ref.as_deref(), matched.first()) {
                                (Some(_), Some(option))
                                    if matches!(
                                        option.auth_type,
                                        crate::login_options::AuthType::ApiKey
                                    ) =>
                                {
                                    let id = option.id.clone();
                                    let notice =
                                        format!("Logging in to {} (api_key).", option.name);
                                    state.pending_login_provider = Some(id);
                                    state.input.clear();
                                    state.cursor = 0;
                                    state
                                        .transcript
                                        .push(pi_tui::TranscriptItem::Status(notice));
                                }
                                (Some(_), Some(option)) => {
                                    // OAuth 型本版本不支持（LIMITATIONS.md）
                                    let notice = format!(
                                        "OAuth login for {} is not supported yet.",
                                        option.name
                                    );
                                    state
                                        .transcript
                                        .push(pi_tui::TranscriptItem::Status(notice));
                                }
                                (Some(provider_ref), None) => {
                                    let notice = format!("No provider matches \"{provider_ref}\".");
                                    state
                                        .transcript
                                        .push(pi_tui::TranscriptItem::Status(notice));
                                }
                                (None, _) => {
                                    {
                                        // ref 即使没有任何 provider 也先给认证方式选择
                                        let items = login_method_items();
                                        login_render(&mut state, &items, 0);
                                        login_panel = Some((items, 0));
                                    }
                                }
                            }
                        }
                        "logout" => {
                            // ref `interactive-mode.ts:3177-3179`：`/logout` 删已存凭据。
                            let path = parts
                                .as_ref()
                                .map(|parts| parts.agent_dir.join("auth.json"));
                            let mut removed = Vec::new();
                            if let Some(path) = path {
                                for provider in &state.login_providers {
                                    if crate::auth_store::remove_provider(&path, provider)
                                        .unwrap_or(false)
                                    {
                                        removed.push(provider.clone());
                                    }
                                }
                            }
                            let text = if removed.is_empty() {
                                // ref `interactive-mode.ts:5834` 的文案
                                "No stored credentials to remove. /logout only removes credentials saved by /login; environment variables and models.json are unaffected."
                                    .to_string()
                            } else {
                                format!("Logged out of {}.", removed.join(", "))
                            };
                            state.transcript.push(pi_tui::TranscriptItem::Status(text));
                        }
                        "settings" => {
                            // P7-7c1：`/settings` 主列表（条目顺序与两列渲染见 `settings_selector`）。
                            let mut sel = crate::settings_selector::SettingsSelector::new();
                            if let Some(parts) = parts.as_ref() {
                                sel.last_model_id = Some(parts.config.model.clone());
                                sel.last_provider_id = Some(parts.config.provider.clone());
                            }
                            // **当前值来自真实配置**：ref 的 `SettingsList` 每项都带
                            // `currentValue`（`settings-selector.ts:146-760`），此前这里只有
                            // 静态默认值 ⇒ 面板显示的永远像"全新默认配置"。
                            let settings_json =
                                std::fs::read_to_string(state.agent_dir.join("settings.json"))
                                    .ok()
                                    .and_then(|text| serde_json::from_str(&text).ok());
                            if let Some(root) = settings_json.as_ref() {
                                let seed: Vec<(&str, String)> =
                                    crate::settings_selector::SETTINGS_ITEMS
                                        .iter()
                                        .filter_map(|item| {
                                            crate::settings::current_ui_value(root, item.id)
                                                .map(|value| (item.id, value))
                                        })
                                        .collect();
                                sel.seed_current(seed);
                            }
                            // 主题单独一条（`current_of_theme` 来自 settings 的 `theme`）。
                            if let Some(theme) = settings_json
                                .as_ref()
                                .and_then(|root| root.get("theme"))
                                .and_then(serde_json::Value::as_str)
                            {
                                sel.current_of_theme = theme.to_string();
                            }
                            {
                                let palette = pi_tui::theme::Palette::of(&pi_tui::theme::resolve(
                                    &state.theme_name,
                                ));
                                open_below_editor_panel(&mut state, sel.lines(cols), &palette);
                            }
                            selector = Some(SelectorUi::Settings(sel, cols));
                        }
                        "model" => {
                            // `/model` 选择器（数据来自 golden 的可见行；画在编辑器下方）。
                            // P7-7a：真实选择器。列表来自装配时的模型（当前只有一个），
                            // 刷新状态文案按 ref `:210` 成功分支。
                            // 列表来自 `models.json` 里该 provider 的全部模型；
                            // 当前模型打 `✓`，其余可上下移动后回车切换（ref `model-selector.ts:316-330`）。
                            // 一条模型都没有（既没 `models.json` 也没可用的内置目录）：
                            // ref `core/model-resolver.ts:422-427` 只报错、不造条目；
                            // 早先这里塞了硬编码的 `mock-model`，真机上会显示成
                            // "✓ mock-model [openai-completions] · default"（假模型）。
                            if parts.is_none() {
                                state.transcript.push(pi_tui::TranscriptItem::Status(
                                    "No models available. Check your installation or add models to models.json."
                                        .to_string(),
                                ));
                                dirty = true;
                                continue;
                            }
                            let (choices, current_id, current_provider) =
                                parts.as_ref().map_or_else(
                                    || (Vec::new(), String::new(), String::new()),
                                    |parts| {
                                        (
                                            parts.available_models.clone(),
                                            parts
                                                .model_state
                                                .lock()
                                                .map(|state| state.model_id.clone())
                                                .unwrap_or_else(|_| parts.config.model.clone()),
                                            parts
                                                .model_state
                                                .lock()
                                                .map(|state| state.provider_name.clone())
                                                .unwrap_or_else(|_| parts.config.provider.clone()),
                                        )
                                    },
                                );
                            let entries: Vec<crate::model_selector::ModelEntry> = choices
                                .iter()
                                .map(|choice| crate::model_selector::ModelEntry {
                                    id: choice.id.clone(),
                                    provider: choice.provider.clone(),
                                    name: choice.id.clone(),
                                    current: choice.id == current_id
                                        && choice.provider == current_provider,
                                    default: choice.id == current_id
                                        && choice.provider == current_provider,
                                })
                                .collect();
                            let model_sel = crate::model_selector::ModelSelector::new(
                                entries,
                                Some("Model catalogs refreshed.".to_string()),
                            );
                            {
                                let palette = pi_tui::theme::Palette::of(&pi_tui::theme::resolve(
                                    &state.theme_name,
                                ));
                                open_below_editor_panel(&mut state, model_sel.lines(), &palette);
                            }
                            selector = Some(SelectorUi::Model(model_sel));
                        }
                        "tree" => {
                            // P7-7e1/e2：会话树（布局 ref `tree-selector.ts:669-770` + 头部帮助 `:1186-1220`）。
                            let tree_rows = parts.as_ref().map_or_else(Vec::new, |parts| {
                                parts
                                    .writer
                                    .as_ref()
                                    .and_then(|writer| {
                                        let path = writer.lock().ok()?.path().to_path_buf();
                                        crate::settings_selector::tree_rows_from_session(&path).ok()
                                    })
                                    .unwrap_or_default()
                            });
                            let mut sel = crate::settings_selector::TreeSelector::new(tree_rows);
                            // ref 的 `maxVisibleLines`（T61 实测 = rows/2 = 15）：既是窗口高度也是翻页步进。
                            sel.max_visible = (rows / 2).max(1);
                            {
                                let palette = pi_tui::theme::Palette::of(&pi_tui::theme::resolve(
                                    &state.theme_name,
                                ));
                                open_below_editor_panel(
                                    &mut state,
                                    pad_tree_selected(sel.lines(cols), cols),
                                    &palette,
                                );
                            }
                            selector = Some(SelectorUi::Tree(sel, cols));
                        }
                        "new" => {
                            wait_startup_session_start(
                                &startup_flush_done,
                                std::time::Duration::from_secs(30),
                            );
                            // ref：`/new`（`interactive-mode.ts:3182-3186`）→ `handleClearCommand`
                            // （`:6657-6670`）→ `runtimeHost.newSession()`。
                            // 与扩展的 `ctx.newSession()` 共用 `run_new_session`。
                            run_new_session(&mut state, parts.as_ref());
                            selector = None;
                            state.close_panel();
                            dirty = true;
                            continue;
                        }
                        "resume" => {
                            // P7-7d1/d3：会话选择器（布局 ref `session-selector.ts:742-755`）。
                            // 会话来自配置目录旁的 session 目录；`Current Folder` 按 cwd 过滤。
                            let mut sel = crate::settings_selector::ResumeSelector::new();
                            if let Some(parts) = parts.as_ref() {
                                // `Current Folder` 那份列表单独存（ref `currentSessions`），
                                // `All` 是另一份，切作用域时互换而不是互相污染。
                                sel.start_current_scan(&parts.session_dir);
                                sel.current_cwd = parts.cwd.clone();
                                // ref `session-manager.ts:1904-1906`：默认分区目录里**不**按
                                // header cwd 过滤（目录改名后旧会话仍要能选）；自定义目录才过滤。
                                sel.filter_cwd = crate::session_writer::should_filter_by_cwd(
                                    &parts.session_dir,
                                    std::path::Path::new(&parts.cwd),
                                    &parts.agent_dir,
                                );
                                // `All` 作用域要遍历会话根目录下的每个项目分区
                                // （ref `session-manager.ts:1935-1960` 的 `listAll`）。
                                // `All` 的扫描根。两种情形必须分开：
                                //
                                // - **默认分区**（`<agentDir>/sessions/--<cwd>--`）：
                                //   扫描根是**父目录** `<agentDir>/sessions`，那里放着
                                //   各个项目的分区；
                                // - **自定义目录**（`--session-dir` / `PI_CODING_AGENT_SESSION_DIR`）：
                                //   那个目录**本身**就是会话所在处（不再按项目分子目录），
                                //   取父目录会扫到完全无关的地方。
                                //
                                // 写死 `agent_dir/sessions` 或一律取 `.parent()` 都会出错：
                                // 前者在自定义目录下那个根根本不存在，后者会扫到用户目录，
                                // 两种情况都表现为"按 Tab 看不到全部"（真机反馈）。
                                let custom_dir = crate::session_writer::should_filter_by_cwd(
                                    &parts.session_dir,
                                    std::path::Path::new(&parts.cwd),
                                    &parts.agent_dir,
                                );
                                sel.sessions_root = if custom_dir {
                                    parts.session_dir.clone()
                                } else {
                                    parts
                                        .session_dir
                                        .parent()
                                        .map(std::path::Path::to_path_buf)
                                        .unwrap_or_else(|| parts.agent_dir.join("sessions"))
                                };
                            }
                            sel.home = crate::runtime::home_from(&|key| std::env::var(key).ok());
                            {
                                let palette = pi_tui::theme::Palette::of(&pi_tui::theme::resolve(
                                    &state.theme_name,
                                ));
                                open_resume_panel(&mut state, &sel, cols, &palette);
                            }
                            selector = Some(SelectorUi::Resume(sel, cols));
                        }
                        "thinking" => {
                            // P7-7b：`/thinking` 选择器（ref `thinking-selector.ts:74-104`）。
                            // 档位集合来自当前模型能力：非推理模型只有 `off`，推理模型是七档
                            // （ref `ai/src/models.ts:924-933`）；` · default` 标记来自
                            // settings 的 `defaultThinkingLevel`（ref `interactive-mode.ts:5012-5025`）。
                            let default_level = parts.as_ref().and_then(|parts_ref| {
                                std::fs::read_to_string(parts_ref.agent_dir.join("settings.json"))
                                    .ok()
                                    .and_then(|text| crate::settings::parse(&text).ok())
                                    .and_then(|settings| settings.default_thinking_level)
                            });
                            let levels = state.available_thinking_levels.clone();
                            let sel = crate::thinking_selector::ThinkingSelector::new(
                                levels
                                    .iter()
                                    .map(|level| crate::thinking_selector::ThinkingEntry {
                                        level: level.clone(),
                                        current: *level == state.thinking_level,
                                        default: default_level.as_deref() == Some(level.as_str()),
                                    })
                                    .collect(),
                            );
                            state.open_panel(pi_tui::PanelPlacement::BelowEditor, sel.lines());
                            selector = Some(SelectorUi::Thinking(sel));
                        }
                        "compact" => {
                            // 手动压缩（ref `interactive-mode.ts:3187-3192` →
                            // `handleCompactCommand` `:6822-6830` → `agent-session.ts:2406-2550`）。
                            //
                            // 行为链（与 ref 逐段对应）：
                            // ① 清编辑器（`:3189` 的 `this.editor.setText("")`）；
                            // ② `compaction_start{reason:"manual"}` → 状态行
                            //    `Compacting context... (esc to cancel)`（`:3558-3566` 的
                            //    `CompactionStatusIndicator`，`status-indicator.ts:85-99`）；
                            // ③ 生成摘要 → 写 `compaction` 条目 → 用投影重建上下文；
                            // ④ `compaction_end` 后：清会话区、按 `buildContextEntries` 重渲染、
                            //    末尾追加压缩块（`:3577-3596`）；
                            // ⑤ 失败时 `showError("Compaction failed: …")`（`:3604-3612`）。
                            //
                            // **必须在后台线程跑**：摘要是一次真实 provider 请求，
                            // 同步执行会让主循环在几秒到几十秒内不收事件（F60/2 的同一条教训）。
                            let custom = name
                                .split_once(' ')
                                .map(|(_word, rest)| rest.trim().to_string())
                                .filter(|value| !value.is_empty());
                            let Some(parts_ref) = parts.as_ref().map(std::sync::Arc::clone) else {
                                let _ = apply(
                                    &mut state,
                                    TuiEvent::Status(
                                        "No models available. Check your installation or add models to models.json."
                                            .to_string(),
                                    ),
                                );
                                dirty = true;
                                continue;
                            };
                            if parts_ref.writer.is_none() {
                                // `--no-session`：没有会话文件可压（ref 在 print 模式下也不会
                                // 走到这里；给出明确错误而不是静默什么都不做）。
                                let _ = apply(
                                    &mut state,
                                    TuiEvent::Status(
                                        "-compact: no session file to compact".to_string(),
                                    ),
                                );
                                dirty = true;
                                continue;
                            }
                            state.input.clear();
                            state.cursor = 0;
                            // ref `interactive-mode.ts:3553-3561`：挂上边框指示器（带 spinner）。
                            let _ = apply(
                                &mut state,
                                TuiEvent::Indicator {
                                    kind: IndicatorKind::Compaction,
                                    label: "Compacting context... (esc to cancel)".to_string(),
                                },
                            );
                            let tx_compact = tx.clone();
                            let parts_compact = std::sync::Arc::clone(&parts_ref);
                            let history_compact = std::sync::Arc::clone(&history);
                            let level_now = state.thinking_level.clone();
                            // 供 Esc 中止（ref `interactive-mode.ts:3562-3566` 把
                            // `onEscape` 换成 `session.abortCompaction()`）。
                            let cancel_compact = tokio_util::sync::CancellationToken::new();
                            if let Ok(mut slot) = compact_cancel.lock() {
                                *slot = Some(cancel_compact.clone());
                            }
                            let cancel_slot = std::sync::Arc::clone(&compact_cancel);
                            std::thread::spawn(move || {
                                let outcome =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        run_manual_compaction(
                                            &parts_compact,
                                            custom.as_deref(),
                                            &level_now,
                                            &cancel_compact,
                                        )
                                    }));
                                let message = match outcome {
                                    Ok(Ok(Some(run))) => {
                                        // 压缩后的上下文替换进程内历史：后续回合要用新投影
                                        // （否则请求体仍是压缩前的全部消息）。
                                        if let Ok(mut guard) = history_compact.lock() {
                                            *guard = run.messages.clone();
                                        }
                                        Some(TuiEvent::CompactionFinished {
                                            summary: run.summary.clone(),
                                            tokens_before: run.tokens_before,
                                            transcript: run.transcript,
                                        })
                                    }
                                    // ref `agent-session.ts:2432-2436`：给不出方案就**抛错**
                                    // （`Already compacted` / `Nothing to compact (session too
                                    // small)`），由 `interactive-mode.ts:3604-3612` 的
                                    // `showError` 打出来 ⇒ 这里是错误提示，不是状态行。
                                    Ok(Ok(None)) => Some(TuiEvent::CompactionFailed(
                                        "Error: Compaction failed: Nothing to compact (session too small)"
                                            .to_string(),
                                    )),
                                    // ref `:3604-3612`：失败走 `showError`（error 色、`Error: ` 前缀、
                                    // 前置 `Spacer(1)`）⇒ 用 `AssistantNotice`（渲染成 `Notice`，
                                    // 与 `showError` 同款）。
                                    Ok(Err(error)) => Some(TuiEvent::CompactionFailed(format!(
                                        "Error: Compaction failed: {error}"
                                    ))),
                                    Err(_) => Some(TuiEvent::CompactionFailed(
                                        "Error: Compaction failed: internal error".to_string(),
                                    )),
                                };
                                // 收尾：清掉令牌槽。否则下一次按 Esc 会先把一个**已结束**
                                // 的压缩再取消一遍（无副作用但会让按键被这次分支吞掉）。
                                if let Ok(mut slot) = cancel_slot.lock() {
                                    *slot = None;
                                }
                                if let Some(event) = message {
                                    let _ = tx_compact.send(event);
                                }
                            });
                        }
                        "scoped-models" => {
                            // ref `interactive-mode.ts:3088-3092` → `showModelsSelector()`
                            // （`scoped-models-selector.ts:97-220`）：管理 Ctrl+P 的循环范围。
                            let (rows, enabled) = parts.as_ref().map_or_else(
                                || (Vec::new(), Some(Vec::new())),
                                |parts| {
                                    // 面板列出**全部可用模型**（ref 的 `allModels`），
                                    // 不是被 scope 过滤后的 `available_models`。
                                    let all: Vec<crate::settings_selector::ScopedModelRow> = parts
                                        .all_available_models
                                        .iter()
                                        .map(|choice| crate::settings_selector::ScopedModelRow {
                                            full_id: format!("{}/{}", choice.provider, choice.id),
                                            id: choice.id.clone(),
                                            provider: choice.provider.clone(),
                                            name: choice.name.clone(),
                                            available: true,
                                        })
                                        .collect();
                                    // **以共享槽为准**（它保存着本会话里上次面板改动的
                                    // 结果；首次打开时它来自 settings 的 `enabledModels`）。
                                    let enabled = parts
                                        .scoped_models
                                        .lock()
                                        .ok()
                                        .and_then(|guard| guard.clone());
                                    (all, enabled)
                                },
                            );
                            if rows.is_empty() {
                                let _ = apply(
                                    &mut state,
                                    TuiEvent::Status(
                                        "No models available. Check your installation or add models to models.json."
                                            .to_string(),
                                    ),
                                );
                            } else {
                                let sel = crate::settings_selector::ScopedModelsSelector::new(
                                    rows, enabled,
                                );
                                state.open_panel(pi_tui::PanelPlacement::BelowEditor, sel.lines());
                                selector = Some(SelectorUi::ScopedModels(sel));
                            }
                        }
                        "export" => {
                            // ref `interactive-mode.ts:5593-5607` 的 `handleExportCommand`：
                            // 目标是 `.jsonl` ⇒ `exportToJsonl`（导出**当前分支**）；
                            // 否则导出 HTML。成功/失败各一行状态。
                            //
                            // **HTML 导出未实现**（ref 那套自包含模板与工具 HTML 渲染器
                            // 属独立子功能，已登记 LIMITATIONS）；这里对非 `.jsonl`
                            // 明确报错，不假装成功。
                            let argument = name
                                .strip_prefix("export")
                                .map(str::trim)
                                .unwrap_or_default()
                                .to_string();
                            // ref `interactive-mode.ts:6260-6275`：`.jsonl` 结尾 ⇒ JSONL，
                            // **否则一律 HTML**（含无参数：ref 给默认文件名）。
                            let target = if argument.is_empty() {
                                None
                            } else {
                                Some(std::path::PathBuf::from(&argument))
                            };
                            let wants_html = target
                                .as_ref()
                                .map(|path| {
                                    path.extension().and_then(|ext| ext.to_str()) != Some("jsonl")
                                })
                                .unwrap_or(true);
                            if wants_html {
                                let exported = parts
                                    .as_ref()
                                    .and_then(|parts| {
                                        parts.writer.as_ref().and_then(|writer| {
                                            writer.lock().ok().map(|mut guard| {
                                                // 会话文件惰性创建：先落盘再读（否则报 I/O 失败）。
                                                let _ = guard.flush_pending();
                                                let target = target.clone().unwrap_or_default();
                                                export_branch_to_html(guard.path(), &target)
                                            })
                                        })
                                    })
                                    .unwrap_or_else(|| Err("no session file".to_string()));
                                match exported {
                                    Ok(path) => {
                                        let _ = apply(
                                            &mut state,
                                            TuiEvent::Status(format!(
                                                "Session exported to: {}",
                                                path.display()
                                            )),
                                        );
                                    }
                                    Err(error) => {
                                        let _ = apply(
                                            &mut state,
                                            TuiEvent::ExtensionNotice {
                                                message: format!(
                                                    "Failed to export session: {error}"
                                                ),
                                                kind: Some("error".to_string()),
                                            },
                                        );
                                    }
                                }
                            } else {
                                let target = target.unwrap_or_default();
                                let exported = parts
                                    .as_ref()
                                    .and_then(|parts| {
                                        parts.writer.as_ref().and_then(|writer| {
                                            writer.lock().ok().map(|mut guard| {
                                                let _ = guard.flush_pending();
                                                export_branch_to_jsonl(guard.path(), &target)
                                            })
                                        })
                                    })
                                    .unwrap_or_else(|| Err("no session file".to_string()));
                                match exported {
                                    Ok(path) => {
                                        let _ = apply(
                                            &mut state,
                                            TuiEvent::Status(format!(
                                                "Session exported to: {}",
                                                path.display()
                                            )),
                                        );
                                    }
                                    Err(error) => {
                                        let _ = apply(
                                            &mut state,
                                            TuiEvent::ExtensionNotice {
                                                message: format!(
                                                    "Failed to export session: {error}"
                                                ),
                                                kind: Some("error".to_string()),
                                            },
                                        );
                                    }
                                }
                            }
                        }
                        "import" => {
                            // ref `interactive-mode.ts:5591-5640` 的 `handleImportCommand`：
                            // `/import <path.jsonl>` 把外部 JSONL 换成当前会话；
                            // 无参数 ⇒ `Error: Usage: /import <path.jsonl>`；
                            // 成功 ⇒ `Session imported from: <path>`，
                            // 文件不存在 ⇒ `Failed to import session: …`。
                            //
                            // 简化点（如实记录）：ref 会先弹确认框、并在会话缺少 cwd 时
                            // 追问目录；我们直接导入（TUI 没有确认框基础设施），
                            // 缺少 cwd 时沿用当前会话的 cwd。
                            let argument = name
                                .strip_prefix("import")
                                .map(str::trim)
                                .unwrap_or_default()
                                .to_string();
                            if argument.is_empty() {
                                let _ = apply(
                                    &mut state,
                                    TuiEvent::ExtensionNotice {
                                        message: "Usage: /import <path.jsonl>".to_string(),
                                        kind: Some("error".to_string()),
                                    },
                                );
                            } else {
                                let source = std::path::PathBuf::from(&argument);
                                let result = parts.as_ref().and_then(|parts| {
                                    parts.writer.as_ref().and_then(|writer| {
                                        writer.lock().ok().and_then(|guard| {
                                            import_session_into(
                                                &source,
                                                &parts.session_dir,
                                                guard.path(),
                                            )
                                            .ok()
                                        })
                                    })
                                });
                                match result {
                                    Some(path) => {
                                        crate::ext_tools::set_session_file(&path);
                                        if let Ok(file) =
                                            pi_core::session_io::SessionFile::read(&path)
                                        {
                                            state.transcript = transcript_from_messages(
                                                &file.projected_messages(),
                                            );
                                        }
                                        let _ = apply(
                                            &mut state,
                                            TuiEvent::Status(format!(
                                                "Session imported from: {argument}"
                                            )),
                                        );
                                    }
                                    None => {
                                        let _ = apply(
                                            &mut state,
                                            TuiEvent::ExtensionNotice {
                                                message: format!(
                                                    "Failed to import session: {argument}"
                                                ),
                                                kind: Some("error".to_string()),
                                            },
                                        );
                                    }
                                }
                            }
                        }
                        "debug" => {
                            // ref `interactive-mode.ts:6672-6701` 的 `handleDebugCommand`：
                            // 把**整屏渲染结果**（逐行带可见宽度与 JSON 转义）与当前
                            // agent 消息 JSONL 写进 `<agent_dir>/pi-debug.log`，
                            // 然后往会话区打两行确认（`✓ Debug log written` + 路径）。
                            //
                            // 为什么重要：用户报"屏幕错位/换行不对"时，这是唯一能拿到
                            // **真实渲染行**的途径（截图无法逐格比对）。此前 pi-rs
                            // 完全没有这个命令（落到 `push_unimplemented`）。
                            let path = state.agent_dir.join("pi-debug.log");
                            let mut render_cache_for_debug = pi_tui::RenderCache::new();
                            let frame = pi_tui::render_all_marker_cached_styled(
                                &state,
                                cols,
                                rows,
                                &mut render_cache_for_debug,
                            );
                            let mut body = String::new();
                            body.push_str(&format!(
                                "Debug output at {}\nTerminal: {cols}x{rows}\nTotal lines: {}\n\n\
                                 === All rendered lines with visible widths ===\n",
                                pi_core::timefmt::unix_millis_to_iso8601(
                                    pi_core::timefmt::now_unix_millis()
                                ),
                                frame.lines.len()
                            ));
                            for (index, line) in frame.lines.iter().enumerate() {
                                body.push_str(&format!(
                                    "[{index}] (w={}) {}\n",
                                    pi_tui::display_width_ansi(line),
                                    serde_json::Value::String(line.clone())
                                ));
                            }
                            body.push_str("\n=== Agent messages (JSONL) ===\n");
                            if let Ok(guard) = history.lock() {
                                for message in guard.iter() {
                                    if let Ok(value) = serde_json::to_string(message) {
                                        body.push_str(&value);
                                        body.push('\n');
                                    }
                                }
                            }
                            body.push('\n');
                            let written = std::fs::create_dir_all(&state.agent_dir).is_ok()
                                && std::fs::write(&path, body).is_ok();
                            let message = if written {
                                format!("✓ Debug log written\n{}", path.display())
                            } else {
                                format!("Error: failed to write debug log to {}", path.display())
                            };
                            state.transcript.push(TranscriptItem::Notice(message));
                        }
                        // ref `interactive-mode.ts:3203-3211` 的两条彩蛋命令
                        // （`ArminComponent` / `EarendilAnnouncementComponent` 是一段
                        // ASCII 动画，不是功能）。这里不做动画，但**必须不让它们
                        // 变成提示词**：`builtin_command` 已把它们纳入内建表，
                        // 落到 `push_unimplemented` 之外的分支就不会发给模型。
                        "arminsayshi" | "dementedelves" => {
                            push_unimplemented(&mut state, command_word);
                        }
                        "share" => push_unimplemented(&mut state, "share"),
                        "bug" => push_unimplemented(&mut state, "bug"),
                        "copy" => {
                            // ref `interactive-mode.ts:3126-3129` 的 `/copy` →
                            // `handleCopyCommand()`；与 `ctrl+x` 同一语义，共用实现。
                            //
                            // fullscreen 下**优先复制当前选择**（ref 的
                            // `handleCopyCommand({preferSelection:true})`：有活动选择就复制它，
                            // 没有才回落到"最后一条助手消息"）。
                            let selected = fullscreen
                                .then(|| alt.selection_text())
                                .flatten()
                                .filter(|text| !text.is_empty());
                            if let Some(text) = selected {
                                match crate::clipboard::write_to_clipboard(&text) {
                                    Ok(()) => {
                                        alt.flash_message = Some(format!(
                                            "Copied {} lines",
                                            text.lines().count().max(1)
                                        ));
                                        alt.flash_frames = 300;
                                    }
                                    Err(error) => {
                                        alt.flash_message = Some(format!("Copy failed: {error}"));
                                        alt.flash_frames = 300;
                                    }
                                }
                                let _ = apply(
                                    &mut state,
                                    TuiEvent::Status("Copied selection".to_string()),
                                );
                            } else {
                                copy_last_assistant_message(&mut state);
                            }
                        }
                        "name" => {
                            // ref `interactive-mode.ts:6408-6430` 的 `handleNameCommand`：
                            // `/name`（无参数）⇒ 有名字就显示 `Session name: X`（dim），
                            // 没有则 `Warning: Usage: /name <name>`；
                            // `/name <值>` ⇒ 写 `session_info` 条目并显示
                            // `Session name set: X`；名字被归一过（换行/首尾空白）时
                            // 额外给一条 `Warning: Session name was normalized from … to …`。
                            let requested = name
                                .strip_prefix("name")
                                .map(str::trim)
                                .unwrap_or_default()
                                .to_string();
                            let current = parts.as_ref().and_then(|parts| {
                                parts.writer.as_ref().and_then(|writer| {
                                    writer.lock().ok().and_then(|guard| guard.session_name())
                                })
                            });
                            if requested.is_empty() {
                                match current {
                                    Some(value) => {
                                        let _ = apply(
                                            &mut state,
                                            TuiEvent::Status(format!("Session name: {value}")),
                                        );
                                    }
                                    None => {
                                        let _ = apply(
                                            &mut state,
                                            TuiEvent::ExtensionNotice {
                                                message: "Usage: /name <name>".to_string(),
                                                kind: Some("warning".to_string()),
                                            },
                                        );
                                    }
                                }
                            } else {
                                let written = parts.as_ref().and_then(|parts| {
                                    parts.writer.as_ref().and_then(|writer| {
                                        writer.lock().ok().and_then(|mut guard| {
                                            guard.append_session_info(&requested).ok()
                                        })
                                    })
                                });
                                match written {
                                    Some(sanitized) => {
                                        if sanitized != requested {
                                            let _ = apply(
                                                &mut state,
                                                TuiEvent::ExtensionNotice {
                                                    message: format!(
                                                        "Session name was normalized from {requested:?} to {sanitized:?}"
                                                    ),
                                                    kind: Some("warning".to_string()),
                                                },
                                            );
                                        }
                                        let _ = apply(
                                            &mut state,
                                            TuiEvent::Status(format!(
                                                "Session name set: {sanitized}"
                                            )),
                                        );
                                    }
                                    None => {
                                        let _ = apply(
                                            &mut state,
                                            TuiEvent::Status(
                                                "Cannot set session name in this mode.".to_string(),
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                        "changelog" => {
                            // ref `interactive-mode.ts:3193-3197` → `handleChangelogCommand()`
                            // （`:6505-6524`）：读**随包** `CHANGELOG.md`，把全部条目
                            // 按旧→新拼起来（相对链接改写成固定 tag 的 GitHub URL），
                            // 画在会话区，标题 `What's New`；没有条目时显示
                            // `No changelog entries found.`（不是报错）。
                            //
                            // 数据来源与 ref 同源：`<packageDir>/CHANGELOG.md`
                            // （`config.ts:455-457`）。pi-rs 自身不带这份文件——
                            // 它属于 TS 包，所以按 `PI_PACKAGE_DIR` 找；找不到就
                            // 走 ref 的"没有条目"分支。
                            let package_dir = std::env::var("PI_PACKAGE_DIR").unwrap_or_default();
                            let path = if package_dir.is_empty() {
                                None
                            } else {
                                Some(std::path::Path::new(&package_dir).join("CHANGELOG.md"))
                            };
                            let entries = path
                                .as_deref()
                                .map(pi_core::changelog::parse_file)
                                .unwrap_or_default();
                            let markdown = if entries.is_empty() {
                                "No changelog entries found.".to_string()
                            } else {
                                pi_core::changelog::render_all(&entries)
                            };
                            let palette = pi_tui::theme::Palette::of(&pi_tui::theme::resolve(
                                &state.theme_name,
                            ));
                            // 面板宽度用**当前终端宽度**（ref 的 `Markdown(..., 1, 1, ...)`
                            // 由 TUI 布局按宽度重排；我们的面板行在打开时就固定，
                            // 所以取一次实时宽度，取不到按 80 兜底）。
                            let width = crossterm::terminal::size()
                                .map(|(cols, _)| usize::from(cols))
                                .unwrap_or(80)
                                .max(20);
                            let (rendered, _styles, _spans) =
                                pi_tui::render_markdown_styled_with_width(
                                    &markdown,
                                    &palette,
                                    Some(width),
                                );
                            let mut lines =
                                vec![String::new(), " What's New".to_string(), String::new()];
                            lines.extend(rendered);
                            state.open_panel(pi_tui::PanelPlacement::Transcript, lines);
                        }
                        "fork" => {
                            // ref `interactive-mode.ts:5341-5348` 的 `showUserMessageSelector`：
                            // 列出可分叉的用户消息；**没有**则 `No messages to fork from`。
                            let rows = parts
                                .as_ref()
                                .and_then(|parts| {
                                    parts.writer.as_ref().and_then(|writer| {
                                        writer.lock().ok().map(|guard| fork_rows_of(guard.path()))
                                    })
                                })
                                .unwrap_or_default();
                            if rows.is_empty() {
                                let _ = apply(
                                    &mut state,
                                    TuiEvent::Status("No messages to fork from".to_string()),
                                );
                            } else {
                                let sel = crate::settings_selector::ForkSelector::new(rows);
                                state.open_panel(pi_tui::PanelPlacement::BelowEditor, sel.lines());
                                selector = Some(SelectorUi::Fork(sel));
                            }
                        }
                        "clone" => {
                            // ref `interactive-mode.ts:5379-5398` 的 `handleCloneCommand`：
                            // 取当前叶子 → `fork(leafId, {position:"at"})`
                            // （即 `createBranchedSession`）→ `Cloned to new session`；
                            // 还没有可克隆的条目时 `Nothing to clone yet`。
                            let previous_path = parts.as_ref().and_then(|parts| {
                                parts.writer.as_ref().and_then(|writer| {
                                    writer.lock().ok().map(|g| g.path().to_path_buf())
                                })
                            });
                            let previous_leaf = crate::ext_tools::session_chain()
                                .lock()
                                .ok()
                                .and_then(|guard| guard.clone());
                            let result = parts.as_ref().and_then(|parts| {
                                parts.writer.as_ref().and_then(|writer| {
                                    writer
                                        .lock()
                                        .ok()
                                        .and_then(|mut guard| guard.clone_current_branch().ok())
                                })
                            });
                            match result {
                                Some(Some(path)) => {
                                    // 新会话的上下文：状态行报告即可。屏幕内容与
                                    // ref 一致地**保持不变**（ref 克隆后不重渲染历史，
                                    // 只给一行状态并清编辑器）。
                                    finish_fork_lifecycle(
                                        previous_path.as_deref(),
                                        previous_leaf,
                                        &path,
                                    );
                                    crate::ext_tools::set_session_file(&path);
                                    let _ = apply(
                                        &mut state,
                                        TuiEvent::Status("Cloned to new session".to_string()),
                                    );
                                }
                                Some(None) => {
                                    let _ = apply(
                                        &mut state,
                                        TuiEvent::Status("Nothing to clone yet".to_string()),
                                    );
                                }
                                None => {
                                    let _ = apply(
                                        &mut state,
                                        TuiEvent::Status(
                                            "Cannot clone session in this mode.".to_string(),
                                        ),
                                    );
                                }
                            }
                        }
                        "trust" => {
                            // ref `interactive-mode.ts:3166-3170` → `showTrustSelector()`
                            // （`components/trust-selector.ts`）：把信任决定写进
                            // `<agentDir>/trust.json`，**重启后生效**（ref 的状态行原文
                            // 就带 "Restart ... for this to take effect"）。
                            let cwd = std::path::PathBuf::from(&state.cwd);
                            let agent_dir = state.agent_dir.clone();
                            let store = pi_core::trust::TrustStore::new(&agent_dir);
                            let saved = match store.get(&cwd) {
                                Ok(Some(decision)) => Some((
                                    pi_core::trust::normalize_path(&cwd),
                                    matches!(decision, pi_core::trust::TrustDecision::Trusted),
                                )),
                                Ok(None) => None,
                                Err(error) => {
                                    // 损坏的 trust.json：明确告知，不进面板（进去也只能改坏值）。
                                    let _ = apply(
                                        &mut state,
                                        TuiEvent::Status(format!(
                                            "Cannot read the trust store: {error}"
                                        )),
                                    );
                                    continue;
                                }
                            };
                            let session_trusted =
                                saved.as_ref().is_some_and(|(_, trusted)| *trusted);
                            let sel = crate::settings_selector::TrustSelector::new(
                                &cwd,
                                saved,
                                session_trusted,
                            );
                            state.open_panel(pi_tui::PanelPlacement::BelowEditor, sel.lines());
                            selector = Some(SelectorUi::Trust(sel));
                        }
                        "reload" => {
                            // ref `interactive-mode.ts:3193-3197` → `handleReloadCommand()`
                            // （`:6170-6250`）：与扩展的 `ctx.reload()` 走**同一条**实现
                            // （ref 里两者都调 `handleReloadCommand`）。
                            run_reload(&mut state, keymap.as_ref());
                        }
                        other => {
                            // F60/3：**已识别但未实现**的内置命令不得静默丢弃。
                            //
                            // 此前这里只 `let _ = other;`（"不改变屏幕"），于是
                            // `/export`、`/fork`、`/name`、`/reload` 等 12 条命令
                            // 回车后**一个字节都不变** —— 与用户报告的
                            // "/todo 卡死 / /compact 无反应"是同一类缺陷（无响应）。
                            // ref 的每条命令都有自己的实现，我们尚未移植，
                            // 因此明确告诉用户"这条还没实现"，而不是假装执行了。
                            push_unimplemented(&mut state, other);
                        }
                    }
                    dirty = true;
                }
                TuiAction::Redraw => dirty = true,
            }
        }
        if let Ok((c, r)) = terminal::size() {
            if c as usize != cols || r as usize != rows {
                cols = c as usize;
                rows = r as usize;
                // 宽度变化要同步给扩展宿主（页脚/组件按 `render(width)` 排版）。
                crate::ext_tools::update_ctx_width(cols);
                crate::ext_tools::set_term_size(cols, rows);
                // 活动自定义组件/overlay 要按**新宽度重排**（ref 每帧按当前宽度渲染；
                // 此前渲染一次就不再变，窗口缩放后 overlay 内容仍是旧宽度，F305）。
                if state.custom_lines.is_some() || state.overlay_lines.is_some() {
                    let width = state.overlay_lines.as_ref().map_or(cols, |lines| {
                        resolve_overlay_layout(
                            state.overlay_options.as_ref(),
                            lines.len(),
                            cols,
                            rows,
                        )
                        .width
                    });
                    if let Some(response) = crate::ext_tools::custom_render(width) {
                        if let Some(lines) = response.get("lines").and_then(|v| v.as_array()) {
                            let lines: Vec<String> = lines
                                .iter()
                                .map(|line| line.as_str().unwrap_or_default().to_string())
                                .collect();
                            if state.overlay_lines.is_some() {
                                state.overlay_lines = Some(lines);
                            } else {
                                state.custom_lines = Some(lines.clone());
                                state.open_panel(pi_tui::PanelPlacement::BelowEditor, lines);
                            }
                        }
                    }
                }
                previous.clear();
                dirty = true;
            }
        }
    }
    // ref `runner.ts:547-560` 的 `finish()` 挂在 `finally` 上 —— 询问未应答就
    // 退出（SIGINT/SIGTERM、或面板被强关）时 `ui_prompt_end` **也必须**派发，
    // 否则扩展会一直以为"Pi 还在等用户输入"。这里兜住循环退出时的残留。
    if let Some(pending) = ext_ask.as_ref() {
        crate::ext_tools::emit_ui_prompt(&pending.kind, Some(pending.title.as_str()), false);
    }
    let exit_output = state.fullscreen_exit_output.clone();
    if !fullscreen {
        let _ = draw(
            &state,
            cols,
            rows,
            &mut previous,
            &mut diff_state,
            &mut render_cache,
        );
        // P7-6o(续3)/W2.4：r3 退出前补 `beforeTerminalStop`（`tui-main-screen.ts:168-176`）——
        // 把光标移到内容末尾下方并换行；该序列让主屏多滚一行，正是 golden 全文比内容多一行的来源。
        {
            let mut out = std::io::stdout();
            // P7-6p/W2.3：改用 `diff::before_terminal_stop`（与 `fixtures-exit` 逐字节一致）。
            let stop = pi_tui::diff::before_terminal_stop(&diff_state);
            let _ = out.write_all(stop.as_bytes());
            let _ = out.flush();
        }
    }
    // F41/P2②：退出顺序对齐 ref `interactive-mode.ts:4148-4178`
    //   `drainInput` → `stop()`（写复位 + 关 raw）→ `await runtimeHost.dispose()`
    // 但 ref 的 `dispose()` 会**等待** `session_shutdown` 处理器与宿主退出；我们此前只是
    // 投递到队列就恢复终端 ⇒ 宿主 node 可能在 shell 接管之后才退出，退出时对继承来的 tty
    // 做 `uv_tty_reset_mode`（写回 cooked），使 shell 里首个按键被字面回显成 `^[[A`。
    // 现在的顺序：派发并等待 `session_shutdown`（≤1s）→ 关宿主并等待退出（≤1s，超时按 PID kill）
    // → 恢复终端 → 打印 resume 行。新增的等待在无扩展/扩展干净时是毫秒级。
    crate::ext_tools::emit_session_shutdown_sync("quit", None, std::time::Duration::from_secs(1));
    crate::ext_tools::shutdown_host(std::time::Duration::from_secs(1));
    // F53/T2：`PI_TEST_TAIL=N` —— 退出前把最终屏幕最后 N 行落盘（只在钩子启用时）。
    //
    // **不再在这里 `write_step`**：那是 F55 为 `--frame-backtrack` 加的，但它会让 pi-rs
    // 比 TS 多出一步（TS 的 mark 数 = 按键数 + 1，pi-rs 会变成 +2）⇒ `compare-steps --steps N`
    // 比到的那一步在两侧语义不同（实测：转录区末尾只剩 `ctrl+o_ctrl+o` vs `c` 的碎片）。
    if let Some(hook) = test_hook.as_ref() {
        let screen = crate::testhook::visible_screen(&state, cols, rows);
        hook.write_tail(&screen);
    }
    // fullscreen：离开备用屏幕（ref `:62-64` 的 `~7h` + `~1049l`）。
    // `fullscreenExitOutput`：默认 `transcript` 在离开 alt 后把最终转录画回主屏；
    // `resume-hint` 只保留主屏原内容并打印 resume 行。
    if fullscreen {
        use std::io::Write as _;
        let mut out = std::io::stdout();
        let _ = out.write_all(pi_tui::alt_screen::exit_bytes().as_bytes());
        let _ = out.flush();
        if exit_output != "resume-hint" {
            previous.clear();
            diff_state = pi_tui::diff::DiffState::new();
            let _ = draw(
                &state,
                cols,
                rows,
                &mut previous,
                &mut diff_state,
                &mut render_cache,
            );
            let stop = pi_tui::diff::before_terminal_stop(&diff_state);
            let _ = out.write_all(stop.as_bytes());
            let _ = out.flush();
        }
    }
    guard.restore();
    // F42/Q2：TUI 模式下扩展日志写的是文件（避免穿插进画面），退出时**一次性**输出到 stderr。
    // 必须在 `guard.restore()` 之后：否则日志会被刚才那一帧的 diff 重绘覆盖掉。
    if let Some(parts) = parts.as_ref() {
        crate::ext_tools::flush_extension_log(&parts.agent_dir);
    }
    // 退出后打印**恢复会话**提示（ref 退出路径同款文案，见 T01 golden 尾部）：
    // `\x1b[2mTo resume this session:\x1b[22m pi --session-dir <dir> --session <id>`。
    // 之前完全没有这行，样式级对拍里那 23 格就是它。
    if let Some(parts) = parts.as_ref() {
        if let Some(id) = session_id_for_resume(parts).filter(|_| session_is_flushed(parts)) {
            let mut out = std::io::stdout();
            // ref `interactive-mode.ts:4173` 用的是 `process.stdout.write("…\n")`——
            // **只发 LF**。`writeln!` 在 Windows 上会发 CRLF，退出后会多出一行/多一个
            // 回车（真机看到的"退出后多一个空行"），所以这里显式写 `\n`。
            let _ = write!(
                out,
                "\u{1b}[2mTo resume this session:\u{1b}[22m pi --session-dir {} --session {id}",
                parts.session_dir.display()
            );
            // 只发 LF（不用 `write!` 的换行简写，避免 clippy 的 write_with_newline）。
            let _ = out.write_all(b"\n");
            let _ = out.flush();
        }
    }
    Ok(0)
}

/// 会话是否已落盘（ref `formatResumeCommand` 要求 `existsSync(sessionFile)`；
/// 纯 UI 场景没有任何条目 ⇒ 没有文件 ⇒ 不打印退出提示）。
fn session_is_flushed(parts: &AgentParts) -> bool {
    parts
        .writer
        .as_ref()
        .and_then(|writer| writer.lock().ok())
        .map(|guard| guard.is_flushed())
        .unwrap_or(false)
}

/// 取本次会话的 id（用于退出提示）。读最后一条 `session` 头里的 `id`。
fn session_id_for_resume(parts: &AgentParts) -> Option<String> {
    let writer = parts.writer.as_ref()?;
    let guard = writer.lock().ok()?;
    guard.header_id()
}

/// `PI_TUI_OUTPUT_DUMP` 对应的调试文件（未设置 ⇒ `None`，不建文件、不格式化）。
///
/// 值为 `1` 时写到系统临时目录的 `pi-rs-output.log`，否则当作路径。只解析一次。
fn output_dump_path() -> Option<std::path::PathBuf> {
    use std::sync::OnceLock;
    static PATH: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        let value = std::env::var("PI_TUI_OUTPUT_DUMP").ok()?;
        if value.is_empty() {
            return None;
        }
        Some(if value == "1" {
            std::env::temp_dir().join("pi-rs-output.log")
        } else {
            std::path::PathBuf::from(value)
        })
    })
    .clone()
}

/// 把一帧**写给终端的原始字节**落盘（`PI_TUI_OUTPUT_DUMP`）。
///
/// 用途：终端上多出 `1~` / `;;` 这类字符时，只有输出侧原文能区分"我们发错了"
/// 还是"PTY/终端解析坏了"。转义成一行一条终端行，`\e` = ESC。
fn dump_output(
    path: &std::path::Path,
    cols: usize,
    rows: usize,
    diff_state: &pi_tui::diff::DiffState,
    payload: &str,
) {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let index = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        return;
    };
    let _ = writeln!(
        file,
        "=== frame {index} size={cols}x{rows} viewport_top={} hw_row={} bytes={} ===",
        diff_state.previous_viewport_top,
        diff_state.hardware_cursor_row,
        payload.len()
    );
    let mut escaped = String::with_capacity(payload.len());
    for ch in payload.chars() {
        match ch {
            '\u{1b}' => escaped.push_str("\\e"),
            '\r' => escaped.push_str("\\r"),
            '\n' => escaped.push_str("\\n\n"),
            '\u{7}' => escaped.push_str("\\a"),
            control if (control as u32) < 0x20 => {
                escaped.push_str(&format!("\\x{:02x}", control as u32));
            }
            other => escaped.push(other),
        }
    }
    let _ = writeln!(file, "{escaped}");
}

/// `PI_TUI_CURSOR_DUMP` 对应的调试文件（未设置 ⇒ `None`，不建文件、不格式化）。
///
/// 值为 `1` 时写到系统临时目录的 `pi-rs-cursor.log`，否则当作路径。
fn cursor_dump_file() -> Option<std::fs::File> {
    let value = std::env::var("PI_TUI_CURSOR_DUMP").ok()?;
    if value.is_empty() {
        return None;
    }
    let path = if value == "1" {
        std::env::temp_dir().join("pi-rs-cursor.log")
    } else {
        std::path::PathBuf::from(value)
    };
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
}

/// 一帧的光标转储行（纯函数，便于单测；字段与 V6 的对比口径一致）。
fn format_cursor_line(
    frame: u64,
    elapsed_ms: u64,
    cols: usize,
    rows: usize,
    diff: &pi_tui::diff::DiffState,
    state: &TuiState,
) -> String {
    format!(
        "frame={frame} ms={elapsed_ms} size={cols}x{rows} hw_row={} col={} input={} cursor={} busy={} thinking={}",
        diff.hardware_cursor_row,
        diff.cursor_col,
        state.input.chars().count(),
        state.cursor,
        state.working,
        state.thinking_level
    )
}

/// 追加一帧（I/O 失败一律忽略：调试输出不能影响 TUI 主循环）。
fn write_cursor_dump(
    file: &mut std::fs::File,
    frame: u64,
    elapsed_ms: u64,
    cols: usize,
    rows: usize,
    diff: &pi_tui::diff::DiffState,
    state: &TuiState,
) {
    use std::io::Write as _;
    let line = format_cursor_line(frame, elapsed_ms, cols, rows, diff, state);
    let _ = writeln!(file, "{line}");
    let _ = file.flush();
}

/// `showHardwareCursor` 的取值（ref `core/settings-manager.ts:1369-1370`）：
/// settings 优先，其次 `PI_HARDWARE_CURSOR=1`，都没有则默认关（`tui.ts:478`）。
fn resolve_show_hardware_cursor(settings_value: Option<bool>, env_value: Option<&str>) -> bool {
    settings_value.unwrap_or_else(|| env_value == Some("1"))
}

/// 把当前状态画到终端（光标回左上角逐行覆盖，避免整屏闪烁）。
/// fullscreen 绘制：整帧合成（视口裁剪 + 滚动条 + 搜索高亮）后按行覆盖屏幕。
///
/// 滚动条拖动状态（fullscreen）。
#[derive(Debug, Clone, Copy, Default)]
struct ScrollbarDrag {
    active: bool,
    grab: usize,
}

/// 等"启动期 `session_start` 已派发"（最多 `timeout`）。
fn wait_startup_session_start(
    done: &std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    timeout: std::time::Duration,
) {
    let Ok(flag) = done.0.lock() else {
        return;
    };
    let (_flag, _timeout) = done
        .1
        .wait_timeout_while(flag, timeout, |ready| !*ready)
        .unwrap_or_else(|poisoned| poisoned.into_inner());
}

/// fullscreen 绘制：整帧合成（视口裁剪 + 滚动条 + 搜索高亮）后按行覆盖屏幕。
///
/// 用**显式光标定位**（`ESC[row;1H`）而不是换行：备用屏幕里对最后一行写换行会让
/// 整屏上滚，视口就错位了（ref `tui-alt-screen.ts` 同样按绝对行写）。
/// 只有流式增量可被 16ms 帧合并；键盘/编辑/面板等交互事件应立即出帧。
fn is_stream_render_merge_event(event: &TuiEvent) -> bool {
    matches!(
        event,
        TuiEvent::AssistantDelta(_)
            | TuiEvent::AssistantNotice(_)
            | TuiEvent::ThinkingDelta(_)
            | TuiEvent::ThinkingLabels(_)
            | TuiEvent::BashChunk(_)
            | TuiEvent::ToolRowsRendered { .. }
    )
}

/// 点击 fullscreen 回到底部指示器：命中则回到底部并消费鼠标按下（ref `:1018-1023`）。
/// 把 TUI 状态里的 fullscreen 设置同步到 AltScreen 实例（启动与 `/settings` 改值后）。
fn sync_fullscreen_settings(alt: &mut pi_tui::alt_screen::AltScreen, state: &TuiState) {
    alt.scrollbar_mode = match state.fullscreen_scrollbar.as_str() {
        "always" => pi_tui::alt_screen::ScrollbarMode::Always,
        "hidden" => pi_tui::alt_screen::ScrollbarMode::Hidden,
        _other => pi_tui::alt_screen::ScrollbarMode::Auto,
    };
    alt.copy_on_select = state.fullscreen_copy_on_select;
}

fn handle_scroll_to_end_click(alt: &mut pi_tui::alt_screen::AltScreen, x: usize, y: usize) -> bool {
    if alt.scroll_to_end_indicator_hit(x, y) {
        alt.scroll_to_bottom();
        true
    } else {
        false
    }
}

fn draw_fullscreen(
    state: &TuiState,
    cols: usize,
    rows: usize,
    render_cache: &mut pi_tui::RenderCache,
    alt: &mut pi_tui::alt_screen::AltScreen,
) -> std::io::Result<()> {
    let (base, (item_starts, image_ranges, panel_start)) =
        pi_tui::render_all_marker_cached_styled_with_layout(state, cols, rows, render_cache);
    let chrome_lines = 5 + usize::from(!state.extension_status.is_empty());
    // 搜索期间缓存正文（供按键时重算命中，不需要重渲染）。
    if alt.search.is_some() {
        let split = panel_start
            .unwrap_or_else(|| base.lines.len().saturating_sub(chrome_lines))
            .min(base.lines.len());
        alt.search_document = base.lines[..split].to_vec();
    }
    // 面板打开且放在正文上方时，它同样属于停靠区（必须始终可见）。
    // **离屏图片删除**（ref `tui-alt-screen.ts:412-467` 的 `prepareKittyScreen`）：
    // 上一帧可见、这一帧已不可见的图片要显式删掉（`a=d,d=I` 同时释放数据），
    // 否则滚动很多屏后终端里会累积大量已上传的图片。
    if pi_tui::image::images_protocol() == Some(pi_tui::image::ImageProtocol::Kitty) {
        let mut visible: Vec<u32> = Vec::new();
        for &(start, rows) in &image_ranges {
            let end = start + rows as usize;
            let top = alt.effective_top();
            let bottom = top + alt.viewport_height.max(1);
            if end > top && start < bottom {
                if let Some(metadata) = pi_tui::image::get_kitty_metadata(
                    &base.lines[start.min(base.lines.len().saturating_sub(1))],
                ) {
                    visible.push(metadata.image_id);
                }
            }
        }
        visible.sort_unstable();
        visible.dedup();
        let mut deletions = String::new();
        for id in alt.visible_image_ids.iter() {
            if !visible.contains(id) {
                deletions.push_str(&pi_tui::image::delete_kitty_image(*id));
            }
        }
        if !deletions.is_empty() {
            let mut out = std::io::stdout();
            out.write_all(deletions.as_bytes())?;
        }
        alt.visible_image_ids = visible;
    }
    let theme = pi_tui::theme::resolve(&state.theme_name);
    let palette = pi_tui::theme::Palette::of(&theme);
    let shortcut = state.keymap.display("tui.altScreen.bottom");
    let label = if shortcut.is_empty() {
        " ↓ Jump to latest message ".to_string()
    } else {
        format!(" ↓ Jump to latest message · {shortcut} ")
    };
    alt.scroll_to_end_indicator = Some(label);
    alt.scroll_to_end_style =
        pi_tui::style::LineStyle::fg(palette.text).with_bg(palette.selected_bg);
    let composed = pi_tui::alt_screen::compose(
        base,
        &item_starts,
        &image_ranges,
        panel_start,
        &state.transcript,
        rows,
        cols,
        chrome_lines,
        alt,
    );
    // 回写滚动边界（下一次按键要用）。
    alt.document_len = composed.document_len;
    alt.viewport_height = composed.viewport_height;
    alt.prompt_lines.clone_from(&composed.prompt_lines);
    alt.document.clone_from(&composed.document);
    alt.scroll_to_end_rect = composed.scroll_to_end_rect;
    let mut buffer = String::with_capacity(rows * (cols + 32));
    buffer.push_str("\u{1b}[?2026h");
    buffer.push_str("\u{1b}[?25l");
    for (row, line) in composed.frame.lines.iter().enumerate() {
        buffer.push_str(&format!("\u{1b}[{};1H", row + 1));
        // 帧里的 `CURSOR_MARKER` 是给差分引擎用的 APC 标记，这里直接去掉。
        let plain = line.replace(pi_tui::diff::CURSOR_MARKER, "");
        let spans = composed.frame.spans.get(row).cloned().unwrap_or_default();
        // 行内分段（搜索高亮/工具头）优先；整行样式作为兜底底色。
        if spans.is_empty() {
            if let Some(style) = composed.frame.styles.get(row).copied().flatten() {
                buffer.push_str(&style.prefix());
            }
            buffer.push_str(&plain);
            buffer.push_str("\u{1b}[0m");
        } else {
            pi_tui::diff::write_spans(&mut buffer, &plain, &spans, cols);
        }
        let _ = &palette;
        buffer.push_str("\u{1b}[K");
    }
    buffer.push_str("\u{1b}[?2026l");
    let mut out = std::io::stdout();
    out.write_all(buffer.as_bytes())?;
    out.flush()?;
    // 复制提示按帧衰减（ref 是 5s 定时器；这里用帧数近似，~60fps 下 300 帧）。
    if alt.flash_frames > 0 {
        alt.flash_frames = alt.flash_frames.saturating_sub(1);
    }
    Ok(())
}

/// 增量渲染失败后的兜底：强制下一帧走整屏清屏重绘并立即重试一次。
///
/// 为什么需要：`diff_render` 的增量路径在任一行超宽时返回 `LineTooWide` 且不更新
/// `previous_lines`，若调用方静默丢弃，下一帧仍会对比出同样的超宽行并再次失败 ⇒
/// 零字节输出、屏幕永久冻结（只能靠 resize/强制重绘恢复）。整屏路径
/// （`full_render_styled`）不再做逐行宽度检查，因此置 `force_clear` 重试一定能得到
/// 可写出的帧（超宽行由终端自行折行，但界面不再卡死）。
fn recover_diff_after_error(
    diff_state: &mut pi_tui::diff::DiffState,
    lines: &[String],
    styles: &[Option<pi_tui::style::LineStyle>],
    spans: &[Vec<pi_tui::style::Span>],
    cols: usize,
    rows: usize,
) -> Result<(String, String), pi_tui::diff::DiffRenderError> {
    diff_state.force_clear = true;
    pi_tui::diff::diff_render_with_cursor_styled(diff_state, lines, styles, spans, cols, rows)
}

/// 解析 `clearOnShrink` 与 pi-rs 的贴底修复开关（`pin_bottom_on_shrink`）。
///
/// - 设置显式 `true`/`false` 或环境变量显式设置：二者同值，完全按上游开关行为；
/// - 设置与环境变量都缺省：`clear_on_shrink = false`（保持上游默认，不做无差别清屏），
///   `pin_bottom_on_shrink = true`（仅在内容缩短且仍超过一屏时在视口内增量重画，保证底部贴底，
///   不输出 2J/3J、不清 scrollback）。
fn resolve_clear_on_shrink_policy(
    configured: Option<bool>,
    env_value: Option<&str>,
) -> (bool, bool) {
    match configured {
        Some(enabled) => (enabled, enabled),
        None => match env_value {
            Some(value) => {
                let enabled = value == "1";
                (enabled, enabled)
            }
            None => (false, true),
        },
    }
}

fn draw(
    state: &TuiState,
    cols: usize,
    rows: usize,
    _previous: &mut Vec<String>,
    diff_state: &mut pi_tui::diff::DiffState,
    render_cache: &mut pi_tui::RenderCache,
) -> std::io::Result<()> {
    let mut out = std::io::stdout();
    let mut buffer = String::new();
    // F57/D4：渲染错误**不写终端**（会打烂画面），只计数 + 可选落盘。
    let mut render_error_count = 0u64;
    let render_error_log = std::env::var_os("PI_TUI_RENDER_ERRORS").map(std::path::PathBuf::from);
    // P8e-18：帧内耗时（`PI_TUI_TIMING=<path>`，仅排查大帧用）。
    let timing = std::env::var_os("PI_TUI_TIMING");
    let started = std::time::Instant::now();
    let build_ms = std::cell::Cell::new(0_u128);
    {
        {
            // `ctx.ui.getEditorText()` 读取当前编辑器；只在内容变化时推 ctx。
            crate::ext_tools::set_ctx_editor_text(&state.input);
            // P7-6n：主屏差分渲染（`TuiMainScreen.doRender` 移植）。`render_all` 给**全量**行，
            // 可见窗口由 `diff_render` 的 `height` 决定（不预裁剪）。
            // **不再外包同步序列**：`diff_render` 自己已经写出 `?2026h/…/?2026l`（`tui-main-screen.ts:283/317/494/567`）。
            // F59/E3a：`draw()` 内部细分打点（`PI_TUI_STAGES`）。
            // 目的是裁决"`renderers_filled → first_draw_begin` 的 ~1.15 s 是排版耗时还是
            // 事件循环等待"——此前两种归因互相矛盾，必须用打点定论。
            crate::stages::mark("draw_render_begin");
            let frame = pi_tui::render_all_marker_cached_styled(state, cols, rows, render_cache);
            crate::stages::mark("draw_render_done");
            // S1：样式/坐标诊断转储（`PI_TUI_STYLE_DUMP=<path>`，仅排查用）。
            if let Some(path) = std::env::var_os("PI_TUI_STYLE_DUMP") {
                use std::io::Write as _;
                if let Ok(mut file) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                {
                    let _ = writeln!(
                        file,
                        "=== frame viewport_top={} lines={} cursor_row={} ===",
                        diff_state.previous_viewport_top,
                        frame.lines.len(),
                        diff_state.cursor_row
                    );
                    for (index, line) in frame.lines.iter().enumerate() {
                        let style = frame.styles.get(index).copied().flatten();
                        let span_count = frame.spans.get(index).map_or(0, Vec::len);
                        let _ = writeln!(
                            file,
                            "{index}\tfg={:?}\tbg={:?}\tdim={}\tspans={span_count}\t{:?}",
                            style.and_then(|s| s.fg),
                            style.and_then(|s| s.bg),
                            style.is_some_and(|s| s.dim),
                            line.replace('\u{1b}', "\\e")
                        );
                    }
                }
            }
            build_ms.set(started.elapsed().as_millis());
            let mut lines = frame.lines;
            let styles = frame.styles;
            let spans = frame.spans;
            // overlay 合成（ref `interactive-mode.ts:2902-2917`）：在**帧内容**上覆盖，
            // 不参与 pi-tui 的 header/滚动计算（放内核里会破坏 T90，见 notes/decisions.md）。
            if let Some(overlay) = state.overlay_lines.as_ref() {
                compose_overlay(
                    &mut lines,
                    overlay,
                    state.overlay_options.as_ref(),
                    cols,
                    rows,
                );
            }
            // `PI_TEST_DUMP`：记下**本次真正写出**的帧行，供逐步截图取末 `rows` 行。
            // 若改为在截图时重算 `render_all`，状态若已在帧之后变化就会与屏幕不符
            // （真实会话 40 行实测差 2 行）。
            if crate::testhook::dump_enabled() {
                crate::testhook::record_frame(&lines);
            }
            // W1：诊断转储（feature 关闭时这段不参与编译）。
            #[cfg(feature = "diag-frame-dump")]
            {
                static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                diag_dump::dump_frame(seq, cols, rows, &lines, diff_state, 0);
            }
            // 每帧把"是否有浮层"告知差分层（ref `hasOverlayEntries`）。
            diff_state.has_overlay = state.panel.is_some();
            crate::stages::mark("draw_diff_begin");
            match pi_tui::diff::diff_render_with_cursor_styled(
                diff_state, &lines, &styles, &spans, cols, rows,
            ) {
                Ok((render_bytes, cursor_bytes)) => {
                    // 顺序同 ref：渲染字节 → 光标字节（`positionHardwareCursor` 在同步区之后写出）。
                    buffer.push_str(&render_bytes);
                    buffer.push_str(&cursor_bytes);
                }
                Err(error) => {
                    // ref 在此处**写 crash log 后 throw**（`tui-main-screen.ts:534-548`）：
                    // 用 `stop()` 复原终端，然后把错误抛给调用方（进程退出），
                    // 屏幕上不会留下任何错误文字。
                    //
                    // 本移植不 panic（见 `notes/reports/P7-6n-wiring.md`），但**也不能
                    // `eprintln!`**：TUI 在 raw 模式下 stderr 就挂在同一个 PTY 上，
                    // 那行字会直接写进画面、把当前帧打烂（实测 `raw.bin` 里能搜到
                    // "跳过本帧"，用户截图里的越界提示就是这么跑到屏幕上的）。
                    // 改为：计数 + 落到诊断文件（`PI_TUI_RENDER_ERRORS=<path>`，未设置时
                    // 写 `<agent_dir>/pi-render-errors.log`），并立刻做整屏重绘兜底。
                    render_error_count += 1;
                    let default_log;
                    let log_path = if let Some(path) = render_error_log.as_deref() {
                        path
                    } else {
                        default_log = state.agent_dir.join("pi-render-errors.log");
                        default_log.as_path()
                    };
                    {
                        use std::io::Write as _;
                        if let Ok(mut file) = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(log_path)
                        {
                            let _ =
                                writeln!(file, "帧渲染失败（第 {render_error_count} 次）：{error}");
                        }
                    }
                    // 兜底：避免同一超宽行让每帧都返回 `LineTooWide`、零字节输出而永久冻结。
                    match recover_diff_after_error(diff_state, &lines, &styles, &spans, cols, rows)
                    {
                        Ok((render_bytes, cursor_bytes)) => {
                            buffer.push_str(&render_bytes);
                            buffer.push_str(&cursor_bytes);
                        }
                        Err(_) => {
                            // 整屏路径不校验宽度，正常不会走到这里；保留静默由下一帧再试。
                        }
                    }
                }
            }
        }
    }
    // F44/S3：启动标题只写一次（见下方 pending_title 分支）。
    static TITLE_WRITTEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let mut title_written = TITLE_WRITTEN.load(std::sync::atomic::Ordering::SeqCst);
    let _ = &mut title_written;
    // W3：与 TS 一致，把整屏重绘包在**同步更新**序列里（`\x1b[?2026h` … `\x1b[?2026l`）。
    // 作用：① 终端不会显示半张画面；② 录制的原始流因此有**帧边界**，比较时才能把截断点
    // 回退到完整帧的结尾（见 notes/reports/P7-4c-trim-diag.md 与 notes/decisions.md）。
    // 扩展 `ctx.ui.setTitle`（ref `types.ts:199`）与**启动时的默认标题**
    // （ref `interactive-mode.ts:1065-1073`）：在帧内写 OSC 0。
    // 启动默认标题只在首帧写一次（`title_written` 闸门），之后由扩展调用覆盖。
    if let Some(title) = state.pending_title.borrow_mut().take() {
        buffer.push_str(&title_osc(&title));
        title_written = true;
    } else if !title_written {
        buffer.push_str(&title_osc(&startup_title(&state.cwd)));
        title_written = true;
    }
    TITLE_WRITTEN.store(title_written, std::sync::atomic::Ordering::SeqCst);
    let payload = buffer; // r3：`diff_render` 已自带同步区，不能再包一层
    let build_ms = build_ms.get();
    let diff_ms = started.elapsed().as_millis();
    if let Some(path) = output_dump_path() {
        dump_output(&path, cols, rows, diff_state, &payload);
    }
    crate::stages::mark("draw_write_begin");
    let result = write_frame(&mut out, &payload);
    crate::stages::mark("draw_write_done");
    // 记录"本帧写出**之后**的字节数"。装帧边界必须对齐：`diff_render` 的整个 payload
    // 就是这一帧（已含 `?2026h`/`?2026l`），所以累加它的长度天然落在帧尾；
    // 之前记的是"写前偏移"再回退到帧尾，遇到 CRLF 分块写就会切进帧中间（实测 `hig`）。
    if crate::testhook::dump_enabled() && result.is_ok() {
        crate::testhook::record_bytes(payload.len());
    }
    if let Some(path) = timing {
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(
                file,
                "frame lines={} bytes={} build={build_ms}ms diff={}ms write={}ms",
                payload.lines().count(),
                payload.len(),
                diff_ms as i128 - build_ms as i128,
                started.elapsed().as_millis() as i128 - diff_ms as i128
            );
        }
    }
    result
}

/// 把一帧字节按**行边界**分块写给终端（切点只在 `\n` 之后）。
///
/// 约束：
/// 1. 切点只落在 `\n` 之后 —— 单条转义序列不会被写入层切开（行尾序列被打坏的真实原因在
///    渲染层，见 `diff::shift_past_marker`）。
/// 2. 分块上限 64 KiB：Windows 控制台句柄单次写入有长度上限，超过会被截断；
///    Linux 侧顺带把"每行一次 `write_all`"降成每 64 KiB 一次。
///
/// 为什么改成分块：69 MB / 34.5 万行的会话整屏重绘一次是 35 MB 输出，逐行写等于
/// 36.5 万次 `write` 系统调用（`/proc/<pid>/io` 的 `syscw` 实测就是这个数），
/// `Ctrl+P` 一次要 7 秒；分块后同样字节量只需要几百次写入。字节内容与原实现**逐字节相同**。
///
/// 排查开关：`PI_TUI_OUTPUT_DUMP` 会把每帧实际写出的字节落盘（见 `dump_output`）。
const WRITE_CHUNK: usize = 64 * 1024;

/// 终端标题的 OSC 2 序列（ref `types.ts:199` 的 `setTitle`）。
///
/// 过滤 `ESC`/`BEL`/控制字符：标题来自扩展，直接拼进去可以被用来注入转义序列。
#[must_use]
/// 把 TUI 事件映射成发给扩展组件的按键字节（`ctx.ui.custom` 的 `handleInput(data)` 口径）。
///
/// 扩展自定义组件在 ref 里拿到的是原始终端输入（`tui.ts:1077` 把含 bracketed paste
/// 标记的整段 data 交给 `handleInput`）。本仓输入层已把 `ESC[200~…ESC[201~` 解析成
/// `TuiEvent::Paste(text)`，转发时必须还原标记，否则 `pi-secrets` 的 MaskedInput
/// 收不到粘贴，文本反而落进主编辑器（模态关闭后回显）。
fn custom_component_input(event: &pi_tui::TuiEvent) -> Option<String> {
    if let pi_tui::TuiEvent::Paste(text) = event {
        return Some(format!("\u{1b}[200~{text}\u{1b}[201~"));
    }
    key_bytes(event)
}

fn key_bytes(event: &pi_tui::TuiEvent) -> Option<String> {
    use pi_tui::TuiEvent;
    Some(match event {
        TuiEvent::Char(ch) => ch.to_string(),
        TuiEvent::Enter => "\r".to_string(),
        TuiEvent::Newline => "\n".to_string(),
        TuiEvent::Escape => "\u{1b}".to_string(),
        TuiEvent::Backspace => "\u{7f}".to_string(),
        TuiEvent::Tab => "\t".to_string(),
        TuiEvent::BackTab => "\u{1b}[Z".to_string(),
        TuiEvent::HistoryPrev => "\u{1b}[A".to_string(),
        TuiEvent::HistoryNext => "\u{1b}[B".to_string(),
        TuiEvent::CursorLeft => "\u{1b}[D".to_string(),
        TuiEvent::CursorRight => "\u{1b}[C".to_string(),
        _other => return None,
    })
}

/// 去掉 ANSI CSI 序列（`ESC [ … 终止字节`），只用于量宽度。
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            // CSI：`ESC [` 之后的第一个 `@`..`~` 才是终止字节（`[` 本身不是终止）。
            if chars.clone().next() == Some('[') {
                let _ = chars.next();
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            } else {
                let _ = chars.next();
            }
            continue;
        }
        out.push(ch);
    }
    out
}

/// 把 overlay 行按"居中、盒宽 80 列、盒内清空、盒外保留"覆盖到帧内容上。
///
/// 位置依据 TS 录制（30×100 终端、3 行组件）：rows 13..15、第 10 列起；行 13 覆盖后
/// 右侧仍有 `────`（盒外保留）。见 `notes/progress.md` 的 E4h 记录。
/// overlay 的锚点（ref `tui.ts:175-184` 的 `OverlayAnchor`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverlayAnchor {
    Center,
    TopLeft,
    TopCenter,
    TopRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
    LeftCenter,
    RightCenter,
}

impl OverlayAnchor {
    fn parse(value: Option<&str>) -> Self {
        match value {
            Some("top-left") => Self::TopLeft,
            Some("top-center") => Self::TopCenter,
            Some("top-right") => Self::TopRight,
            Some("bottom-left") => Self::BottomLeft,
            Some("bottom-center") => Self::BottomCenter,
            Some("bottom-right") => Self::BottomRight,
            Some("left-center") => Self::LeftCenter,
            Some("right-center") => Self::RightCenter,
            Some("center") | Some(_) | None => Self::Center,
        }
    }

    /// ref `resolveAnchorRow`（`:1244-1258`）。
    fn row(self, height: usize, avail_height: usize, margin_top: usize) -> usize {
        match self {
            Self::TopLeft | Self::TopCenter | Self::TopRight => margin_top,
            Self::BottomLeft | Self::BottomCenter | Self::BottomRight => {
                margin_top + avail_height.saturating_sub(height)
            }
            Self::LeftCenter | Self::Center | Self::RightCenter => {
                margin_top + avail_height.saturating_sub(height) / 2
            }
        }
    }

    /// ref `resolveAnchorCol`（`:1260-1276`）。
    fn col(self, width: usize, avail_width: usize, margin_left: usize) -> usize {
        match self {
            Self::TopLeft | Self::LeftCenter | Self::BottomLeft => margin_left,
            Self::TopRight | Self::RightCenter | Self::BottomRight => {
                margin_left + avail_width.saturating_sub(width)
            }
            Self::TopCenter | Self::Center | Self::BottomCenter => {
                margin_left + avail_width.saturating_sub(width) / 2
            }
        }
    }
}

/// 尺寸/位置值：绝对列数，或 `"50%"` 这样的百分比（ref `tui.ts` 的 `SizeValue` 解析）。
#[derive(Debug, Clone, Copy)]
enum SizeValue {
    Absolute(usize),
    Percent(f64),
}

impl SizeValue {
    fn parse(value: Option<&serde_json::Value>) -> Option<Self> {
        match value? {
            serde_json::Value::Number(number) => {
                // 负数按 0 处理（ref 最终也会被 clamp 到 >=1）。
                Some(Self::Absolute(
                    number
                        .as_u64()
                        .map_or(0, |value| usize::try_from(value).unwrap_or(0)),
                ))
            }
            serde_json::Value::String(text) => {
                let percent = text.trim().strip_suffix('%')?;
                percent.parse::<f64>().ok().map(Self::Percent)
            }
            _other => None,
        }
    }

    /// 按基准解析成绝对像素（ref `parseSizeValue`）。
    fn resolve(self, base: usize) -> usize {
        match self {
            Self::Absolute(value) => value,
            Self::Percent(percent) => {
                // ref：`Math.floor(base * percent / 100)`；负数百分比也是 floor。
                let scaled = (base as f64) * percent / 100.0;
                if scaled <= 0.0 {
                    0
                } else {
                    usize::try_from(scaled.floor() as u64).unwrap_or(0)
                }
            }
        }
    }
}

/// 解析出的 overlay 布局（ref `resolveOverlayLayout` 的返回值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OverlayLayout {
    width: usize,
    row: usize,
    col: usize,
    max_height: Option<usize>,
}

/// 数值字段（缺省或非数字 ⇒ `None`）。
fn overlay_number(options: Option<&serde_json::Value>, key: &str) -> Option<i64> {
    options?.get(key)?.as_i64()
}

/// 边距（ref `tui.ts:1163-1170`：数字作用于四边，对象逐边）；
/// 负数按 0 处理。
fn overlay_margin(options: Option<&serde_json::Value>) -> (usize, usize, usize, usize) {
    let clamp = |value: i64| usize::try_from(value.max(0)).unwrap_or(0);
    let Some(margin) = options.and_then(|options| options.get("margin")) else {
        return (0, 0, 0, 0);
    };
    if let Some(number) = margin.as_i64() {
        let value = clamp(number);
        return (value, value, value, value);
    }
    let edge = |key: &str| {
        margin
            .get(key)
            .and_then(serde_json::Value::as_i64)
            .map_or(0, clamp)
    };
    (edge("top"), edge("right"), edge("bottom"), edge("left"))
}

/// 按 ref `resolveOverlayLayout`（`tui.ts:1144-1242`）算盒子尺寸与位置。
fn resolve_overlay_layout(
    options: Option<&serde_json::Value>,
    overlay_height: usize,
    term_width: usize,
    term_height: usize,
) -> OverlayLayout {
    let (margin_top, margin_right, margin_bottom, margin_left) = overlay_margin(options);
    let avail_width = term_width.saturating_sub(margin_left + margin_right).max(1);
    let avail_height = term_height
        .saturating_sub(margin_top + margin_bottom)
        .max(1);

    // 宽度：`width` 或默认 `min(80, avail)`；`minWidth` 抬下限；最后夹到可用宽度。
    let mut width = SizeValue::parse(options.and_then(|options| options.get("width")))
        .map_or_else(|| 80.min(avail_width), |value| value.resolve(term_width));
    if let Some(min_width) = overlay_number(options, "minWidth") {
        width = width.max(usize::try_from(min_width.max(0)).unwrap_or(0));
    }
    let width = width.clamp(1, avail_width);

    // `maxHeight`：夹到可用高度。
    let max_height = SizeValue::parse(options.and_then(|options| options.get("maxHeight")))
        .map(|value| value.resolve(term_height).clamp(1, avail_height));
    let effective_height = max_height.map_or(overlay_height, |max| overlay_height.min(max));

    let anchor = OverlayAnchor::parse(
        options
            .and_then(|options| options.get("anchor"))
            .and_then(serde_json::Value::as_str),
    );

    // 行：绝对/百分比优先，否则按锚点。
    let row = match SizeValue::parse(options.and_then(|options| options.get("row"))) {
        Some(SizeValue::Absolute(value)) => value,
        Some(SizeValue::Percent(percent)) => {
            let max_row = avail_height.saturating_sub(effective_height);
            let scaled = (max_row as f64) * percent / 100.0;
            margin_top + usize::try_from(scaled.floor().max(0.0) as u64).unwrap_or(0)
        }
        None => anchor.row(effective_height, avail_height, margin_top),
    };
    let col = match SizeValue::parse(options.and_then(|options| options.get("col"))) {
        Some(SizeValue::Absolute(value)) => value,
        Some(SizeValue::Percent(percent)) => {
            let max_col = avail_width.saturating_sub(width);
            let scaled = (max_col as f64) * percent / 100.0;
            margin_left + usize::try_from(scaled.floor().max(0.0) as u64).unwrap_or(0)
        }
        None => anchor.col(width, avail_width, margin_left),
    };

    // 偏移（正数向右/下），再夹回终端范围（含边距）。
    let offset = |key: &str| overlay_number(options, key).unwrap_or(0);
    let row = (row as i64 + offset("offsetY")).clamp(
        margin_top as i64,
        (term_height.saturating_sub(margin_bottom + effective_height)) as i64,
    );
    let col = (col as i64 + offset("offsetX")).clamp(
        margin_left as i64,
        (term_width.saturating_sub(margin_right + width)) as i64,
    );

    OverlayLayout {
        width,
        row: usize::try_from(row.max(0)).unwrap_or(0),
        col: usize::try_from(col.max(0)).unwrap_or(0),
        max_height,
    }
}

/// 把 overlay 裸文本按显示宽度裁/补到 `width` 列。
fn fit_overlay_line(text: &str, width: usize) -> String {
    let plain = strip_ansi(text);
    let plain_width = pi_tui::display_width(&plain);
    if plain_width <= width {
        return format!("{text}{}", " ".repeat(width - plain_width));
    }
    // 超宽时按**显示宽度**截断（保留 ANSI 前缀；逐字符累加）。
    let mut out = String::new();
    let mut used = 0usize;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            // 转义序列整段照抄、不计宽度。
            out.push(ch);
            if let Some('[') = chars.peek() {
                for next in chars.by_ref() {
                    out.push(next);
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        let width_of = pi_tui::display_width(&ch.to_string());
        if used + width_of > width {
            break;
        }
        used += width_of;
        out.push(ch);
    }
    if used < width {
        out.push_str(&" ".repeat(width - used));
    }
    out
}

/// 在主屏帧上合成 overlay（ref `compositeOverlays`，`tui.ts:1278-1330`）：
/// 位置/尺寸按 `overlayOptions` 解析（F302），未给时等价旧的"居中 + 宽 80"。
fn compose_overlay(
    lines: &mut Vec<String>,
    overlay: &[String],
    options: Option<&serde_json::Value>,
    cols: usize,
    rows: usize,
) {
    if overlay.is_empty() || cols == 0 || rows == 0 {
        return;
    }
    let layout = resolve_overlay_layout(options, overlay.len(), cols, rows);
    // `maxHeight` 会裁掉超出的行（ref 只画可见部分）。
    let height = match layout.max_height {
        Some(max) => overlay.len().min(max),
        None => overlay.len(),
    }
    .min(rows);
    for (offset, text) in overlay.iter().take(height).enumerate() {
        let row = layout.row + offset;
        while lines.len() <= row {
            lines.push(String::new());
        }
        let base = lines[row].clone();
        let left = layout.col;
        let head = pi_tui::clamp_to_width(&base, left);
        let head_width = pi_tui::display_width(&head);
        let head = format!("{head}{}", " ".repeat(left.saturating_sub(head_width)));
        // 单一路径：用**剥掉 ANSI 的纯文本**量宽度，输出时保留原带色文本。
        // （混用 `clamp_to_width` 与 `display_width` 会把转义字节算进宽度，实测右侧差 24 列。）
        let body = fit_overlay_line(text, layout.width);
        // 盒外右侧：跳过 base 的前 `left + width` 列。
        let mut tail = String::new();
        let mut skipped = 0usize;
        for ch in base.chars() {
            let width = pi_tui::display_width(&ch.to_string());
            if skipped + width <= left + layout.width {
                skipped += width;
                continue;
            }
            tail.push(ch);
        }
        // 三段都已按显示宽度裁好，**不再整体 clamp**：整体按字符数裁会把带 ANSI 的
        // body 之后的 tail 截掉（实测右侧 `─` 整段消失）。
        lines[row] = format!("{head}{body}{tail}");
    }
}

/// 启动时设置终端标题（ref `interactive-mode.ts:1065-1073` + `terminal.ts:520-523`）。
///
/// 格式：`${APP_TITLE} - ${cwdBasename}`；有会话名时再插入 ` - ${sessionName}`。
/// `APP_TITLE` 在无 `piConfigName` 时是 `π`（ref `config.ts:503`），与 golden 里的
/// `\x1b]0;π - work\x07` 一致。
fn startup_title(cwd: &str) -> String {
    let base = std::path::Path::new(cwd)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| cwd.to_string());
    format!("π - {base}")
}

fn title_osc(title: &str) -> String {
    let safe: String = title
        .chars()
        .filter(|ch| !matches!(ch, '\u{7}' | '\u{1b}') && !ch.is_control())
        .collect();
    // ref `terminal.ts:520-523`：`process.stdout.write("\x1b]0;" + title + "\x07")` —— **OSC 0**
    // （同时设图标名与窗口标题）。此前用 OSC 2，Windows 的 conhost/部分终端只认 0。
    format!("\u{1b}]0;{safe}\u{7}")
}

/// 测试用入口：把一帧按 [`write_frame`] 的规则写到任意 `Write`（`p9_f49_write_chunks` 用）。
#[doc(hidden)]
pub fn write_frame_for_test(out: &mut impl std::io::Write, payload: &str) -> std::io::Result<()> {
    write_frame(out, payload)
}

fn write_frame(out: &mut impl std::io::Write, payload: &str) -> std::io::Result<()> {
    for chunk in pi_tui::diff::split_writes(payload, WRITE_CHUNK) {
        out.write_all(chunk.as_bytes())?;
    }
    out.flush()
}

/// 把 agent loop 的事件接成 TUI 的语义事件（W3-2）。
///
/// 映射（只挑会话区/footer 需要的）：
/// - `MessageUpdate{assistant_event: Some(TextDelta{delta,..})}` ⇒ `TuiEvent::AssistantDelta`（流式增量；
///   `apply` 会把连续增量合并进**同一条**助手消息）；
/// - `ToolExecutionStart{tool_name,args}` ⇒ `TuiEvent::ToolCall{name,summary}`（summary 取参数里第一个字符串值，
///   照 golden/T06 实测的 `read input.txt` 形态）；
/// - `AgentStart` ⇒ `RunWorking{active:true, epoch}`；`AgentSettled` ⇒ `RunWorking{active:false, epoch}`。
///
/// **线程安全**：只持有一个 `Sender`，可跨线程共享（`Send + Sync`）。
/// **取消/退出**：发送失败（TUI 已退出、接收端关闭）时**丢弃事件**，不 panic、不阻塞。
pub struct TuiEventSink {
    tx: std::sync::mpsc::Sender<TuiEvent>,
    /// 上下文窗口 token 数（footer 的 `x%/Nk` 用它换算；来自模型配置）。
    context_window: u64,
    /// 会话里 system 条目的原始形态（footer 百分比估算用；见 `AgentParts.system_message`）。
    system_message: pi_ai::message::Message,
    /// 当前是第几次重试（0 = 首次尝试）。>0 时**不宣告中间失败**——
    /// ref 只在最终放弃时才把错误留在会话区，否则每次重试都会多一个 `Error:` 块。
    retry_attempt: std::sync::Arc<std::sync::atomic::AtomicU32>,
    /// 本轮投影的 token 估算（系统提示 + 全部消息）；0 = 未设置。
    ///
    /// ref `compaction.ts:218-246` 的 `estimateContextTokens`：没有 usage 时百分比按**整个投影**算，
    /// 只算最后一条 assistant 会偏小（T10 实测 1.1% vs TS 1.2%）。
    context_tokens: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// 本 run 内的轮次序号（ref `agent-session.ts:1064` 的 `_turnIndex`：
    /// 每次 `agent_start` 归零、每个 `turn_start` 自增，进 `turn_start` 事件载荷）。
    turn_index: std::sync::Arc<std::sync::atomic::AtomicU32>,
    /// 会话写入器：TUI 的 `message_end` 逐条落盘（ref `agent-session.ts:921-942`）。
    writer: Option<std::sync::Arc<std::sync::Mutex<crate::session_writer::SessionWriter>>>,
    /// 最近一次落盘的 assistant 条目 id（重试时写 `context_edit` 省略失败尝试用）。
    last_assistant_entry: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    /// 本次回合的 epoch；主循环据此忽略旧回合迟到的 `Working(false)`。
    epoch: u64,
}

impl TuiEventSink {
    /// 标记当前是第几次重试（0 = 首次）。
    pub fn set_retry_attempt(&self, attempt: u32) {
        self.retry_attempt
            .store(attempt, std::sync::atomic::Ordering::Relaxed);
    }

    /// 用事件循环的发送端构造。
    #[must_use]
    pub fn new(
        tx: std::sync::mpsc::Sender<TuiEvent>,
        context_window: u64,
        system_message: pi_ai::message::Message,
    ) -> Self {
        Self {
            tx,
            context_window,
            system_message,
            retry_attempt: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0)),
            context_tokens: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            turn_index: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0)),
            writer: None,
            last_assistant_entry: std::sync::Arc::new(std::sync::Mutex::new(None)),
            epoch: 0,
        }
    }

    /// 绑定本次回合的 epoch（用于主循环过滤旧回合迟到的 Working 事件）。
    #[must_use]
    pub fn with_epoch(mut self, epoch: u64) -> Self {
        self.epoch = epoch;
        self
    }

    /// 绑定会话写入器（`--no-session` 时为 `None`，不落盘）。
    #[must_use]
    pub fn with_writer(
        mut self,
        writer: Option<std::sync::Arc<std::sync::Mutex<crate::session_writer::SessionWriter>>>,
    ) -> Self {
        self.writer = writer;
        self
    }

    /// 最近一次落盘的 assistant 条目 id（失败重试时 `context_edit` 的目标）。
    #[must_use]
    pub fn last_assistant_entry(&self) -> Option<String> {
        self.last_assistant_entry
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    /// `message_end` 即落盘（ref `agent-session.ts:921-942` 的 `_handleAgentEvent`）。
    ///
    /// 之前 TUI 把整轮攒到 settle 才写：运行中退出/被中断时最新 user、已完成的
    /// assistant 与工具结果全部丢失，`pi -c` 还原不到最新对话。system 由启动时的
    /// `append_system_message` 写；bash/branch/compaction 条目由各自路径写。
    fn persist_message(&self, message: &pi_ai::message::Message) {
        let Some(writer) = self.writer.as_ref() else {
            return;
        };
        if matches!(
            message,
            pi_ai::message::Message::System { .. }
                | pi_ai::message::Message::BashExecution { .. }
                | pi_ai::message::Message::BranchSummary { .. }
                | pi_ai::message::Message::CompactionSummary { .. }
        ) {
            return;
        }
        let mut stamped = message.clone();
        stamp_timestamp(&mut stamped);
        let Ok(mut handle) = writer.lock() else {
            return;
        };
        match handle.append_message_entry_id(&stamped) {
            Ok(id) => {
                if matches!(stamped, pi_ai::message::Message::Assistant(_)) {
                    if let Ok(mut slot) = self.last_assistant_entry.lock() {
                        *slot = Some(id);
                    }
                }
            }
            Err(error) => crate::tui_notices::warn(format!("pi-rs: 写会话失败：{error}")),
        }
    }

    /// 发一条"整轮已结算"（ref `agent-session.ts:875-876` 的 `agent_settled`）。
    ///
    /// 为什么由包装层发：`run_loop` 的边界是**一次尝试**（重试时会被多次调用），
    /// 而 `agent_settled` 的语义是"整轮结束，含全部重试尝试"。print 路径同样在
    /// 自己的重试循环之后发（`print_mode.rs:645`）。
    pub fn emit_settled(&self) {
        pi_core::agent::EventSink::emit(self, pi_core::agent::AgentEvent::AgentSettled);
    }

    /// 记下本轮投影的 token 估算（系统提示 + 历史 + 本轮输入），供 footer 百分比使用。
    pub fn set_context_tokens(&self, tokens: u64) {
        self.context_tokens
            .store(tokens, std::sync::atomic::Ordering::Relaxed);
    }
}

/// 落盘前给"时间戳为 0"的消息补上当前毫秒时间（TS 的会话里每条消息都带真实时间）。
fn stamp_timestamp(message: &mut pi_ai::message::Message) {
    if message.timestamp() != 0 {
        return;
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    match message {
        pi_ai::message::Message::System { timestamp, .. }
        | pi_ai::message::Message::User { timestamp, .. } => *timestamp = now_ms,
        pi_ai::message::Message::Assistant(assistant) => assistant.timestamp = now_ms,
        pi_ai::message::Message::ToolResult { timestamp, .. }
        | pi_ai::message::Message::BashExecution { timestamp, .. }
        | pi_ai::message::Message::Custom { timestamp, .. }
        | pi_ai::message::Message::BranchSummary { timestamp, .. }
        | pi_ai::message::Message::CompactionSummary { timestamp, .. } => *timestamp = now_ms,
    }
}

/// 从工具参数 JSON 里取一个可读摘要：优先第一个字符串值，否则紧凑 JSON（空对象则空串）。
/// 一次工具行折叠请求所需的全部输入（F48/X3）。
///
/// 字段对齐 ref `ToolExecutionComponent` 的私有状态（`tool-execution.ts:67-96`）：
/// 渲染时硬编码在组件里的 `toolName/toolCallId/args/expanded/isPartial/result` +
/// `rendererState.{startedAt,endedAt}`。`digest` 是这些值的摘要，用于"状态没变就不请求"。
/// 工具行批量请求的分块上限：行数与序列化载荷字节双上限。
const TOOL_ROW_CHUNK_MAX_ROWS: usize = 50;
const TOOL_ROW_CHUNK_MAX_BYTES: usize = 256 * 1024;

/// 把待渲染工具行按行数与字节大小分块，保证单块 RPC 远低于 1s 超时。
fn tool_row_chunks(
    payloads: Vec<(String, serde_json::Value)>,
) -> Vec<Vec<(String, serde_json::Value)>> {
    let mut chunks = Vec::new();
    let mut current: Vec<(String, serde_json::Value)> = Vec::new();
    let mut bytes = 0usize;
    for item in payloads {
        let size = serde_json::to_vec(&item.1).map_or(0, |encoded| encoded.len());
        if !current.is_empty()
            && (current.len() >= TOOL_ROW_CHUNK_MAX_ROWS
                || bytes.saturating_add(size) > TOOL_ROW_CHUNK_MAX_BYTES)
        {
            chunks.push(std::mem::take(&mut current));
            bytes = 0;
        }
        current.push(item);
        bytes = bytes.saturating_add(size);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

pub(crate) struct ToolRowRequest {
    pub(crate) id: String,
    pub(crate) payload: serde_json::Value,
    pub(crate) digest: u64,
    /// 当前 transcript 行是否已经带着折叠结果（`false` + 同 key 意味着被重建过）。
    pub(crate) collapsed: bool,
}

/// 从 transcript 的一条条目算出工具行请求；非工具条目/缺 id 时返回 `None`。
fn tool_row_request(state: &pi_tui::TuiState, index: usize) -> Option<ToolRowRequest> {
    use std::hash::{Hash as _, Hasher as _};
    let pi_tui::TranscriptItem::ToolCall {
        id,
        name,
        output,
        is_error,
        args_json,
        result_payload,
        // 折叠行本身不进 digest：它由本请求的结果回填，纳入会使 digest 自变 ⇒
        // 无限重请求（F50/Z1 实测：纳入后每轮都触发一次新批次）。
        collapsed_row,
        started_at,
        took,
        ..
    } = state.transcript.get(index)?
    else {
        return None;
    };
    if id.is_empty() {
        return None;
    }
    let is_partial = output.is_none() && result_payload.is_none();
    let expanded = state.tools_expanded;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut hasher);
    name.hash(&mut hasher);
    args_json.hash(&mut hasher);
    expanded.hash(&mut hasher);
    is_partial.hash(&mut hasher);
    is_error.hash(&mut hasher);
    output.hash(&mut hasher);
    result_payload.hash(&mut hasher);
    took.hash(&mut hasher);
    started_at.is_some().hash(&mut hasher);
    // F495：运行中的实时工具行要周期性重渲染，让 pi-ai-summary 的耗时随
    // `Date.now() - startedAt` 动态变化（ref 每次 TUI 重绘都会调用 extension render；
    // 这里以 50ms 时间片改变 digest 触发重请求；历史缺结果行 started_at=None 恒 0，
    // 不会无限重请求）。
    let running_tick = if is_partial {
        started_at.map_or(0, |start| {
            u64::try_from(start.elapsed().as_millis() / 50).unwrap_or(u64::MAX)
        })
    } else {
        0
    };
    running_tick.hash(&mut hasher);
    let digest = hasher.finish();
    Some(ToolRowRequest {
        id: id.clone(),
        collapsed: collapsed_row.is_some(),
        payload: serde_json::json!({
            "toolCallId": id,
            "toolName": name,
            "args": args_json
                .as_deref()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok()),
            // F51/Z1：**按工具决定是否截断**送扩展的结果正文。
            //
            // 起因：463 行原样序列化 + 跨进程传输要 20 秒以上（`ToolRowsRendered` 回不到
            // 主循环 ⇒ 首帧只能画原生块）。但"一律截断"会让 `pi-ai-summary` 的
            // `formatToolOutcome`（`format.ts:114-183`）算错：
            // - `read` 按文本行数 → 错；`ls/grep/find` 用 `countOutputLines` → 错；
            // - `bash` 用 `details.exitCode`、`edit` 用 `details.diff`、其余工具返回
            //   `undefined` → **与文本无关**。
            // 因此只对"摘要不依赖正文"的工具截断（真实会话里 bash 占 24158/25598 次，
            // 正是体积来源）。
            "result": result_payload
                .as_deref()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
                .map(|payload| {
                    if matches!(name.as_str(), "read" | "ls" | "grep" | "find") {
                        payload
                    } else {
                        truncate_result_payload(payload)
                    }
                }),
            "isPartial": is_partial,
            "expanded": expanded,
            "startedAt": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_millis() as u64)
                .unwrap_or(0)
                .saturating_sub(
                    started_at
                        .map(|instant| instant.elapsed().as_millis() as u64)
                        .unwrap_or(0)
                ),
            // `endedAt`：定稿时刻（用 now 近似；扩展只用它算 duration）。
            "endedAt": took.map(|_took| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|value| value.as_millis() as u64)
                    .unwrap_or(0)
            }),
        }),
        digest,
    })
}

/// 工具行的参数摘要（`name <summary>` 与折叠行的 target 都用它）。
///
/// F49/Y2：**按工具名取字段**，不能取"第一个字符串值"。`arguments` 经
/// `serde_json::Map`（BTreeMap）反序列化后键序被重排，`edit {path, old, new}` 会先取到
/// `new` ⇒ 恢复出的工具行显示 `edit B` 而不是 `edit alpha.txt`（真机"工具行只有一行路径"
/// 的同一处）。ref 的工具行参数由各工具自己的 `renderCall` 决定（`read/edit/write/ls`
/// 取路径、`bash` 取 command、`grep` 取 pattern…），这里取同一批字段。
fn tool_summary_for(name: &str, args: &serde_json::Value) -> String {
    let field = |key: &str| {
        args.get(key)
            .and_then(|value| value.as_str())
            .map(str::to_string)
    };
    let picked = match name {
        // ref 的路径键序是 `file_path ?? path`（`renderers/write.ts:103`、
        // `read.ts:35`、`edit.ts:84`）。此前只认 `path`/`filePath`，真实会话里的
        // `file_path` 落到下面的"取第一个字符串参数"⇒ 头部变成内容首行
        // （`write # OA 邮件工作区总览…`），且块正文因此走了结果路径、整篇内容都印了出来。
        // 路径类工具没有路径参数时，ref 的 `renderToolPath(null)` 给的是 `...`
        // （`render-utils.ts:81-84`：`rawPath === null` → `invalidArgText`；空串 → `...`）。
        // 不能落到"取第一个字符串参数"，否则头部会变成**内容首行**
        // （真实会话里两个只有 `content` 的 write 调用就是这样）。
        "read" | "edit" | "write" | "ls" => {
            let path = field("file_path")
                .or_else(|| field("path"))
                .or_else(|| field("filePath"));
            return path.unwrap_or_else(|| "...".to_string());
        }
        "todo" => field("path").or_else(|| field("filePath")),
        "bash" | "powershell" => field("command"),
        "grep" => field("pattern"),
        "find" | "fffind" => field("pattern").or_else(|| field("glob")),
        "report_to_user" => field("kind"),
        _other => None,
    };
    if let Some(text) = picked {
        return text;
    }
    tool_summary(args)
}

fn tool_summary(args: &serde_json::Value) -> String {
    if let Some(object) = args.as_object() {
        for value in object.values() {
            if let Some(text) = value.as_str() {
                return text.to_string();
            }
        }
    }
    match args {
        serde_json::Value::Null => String::new(),
        other if other.as_object().map(|o| o.is_empty()).unwrap_or(false) => String::new(),
        other => other.to_string(),
    }
}

impl pi_core::agent::EventSink for TuiEventSink {
    fn message_update_snapshot(&self) -> pi_core::agent::MessageUpdateSnapshot {
        if crate::ext_tools::has_event("message_update") {
            pi_core::agent::MessageUpdateSnapshot::Full
        } else {
            pi_core::agent::MessageUpdateSnapshot::None
        }
    }

    /// `message_end` 的**替换**语义（ref `agent-session.ts:1093-1099`）：
    /// 扩展返回 `{message}` 时宿主用它替换这条消息（`pi-agent-resilience` 的
    /// overflow 文案改写依赖它）。返回值同时用于转录、会话落盘与后续压缩判定。
    fn message_end(&self, message: &pi_ai::message::Message) -> Option<pi_ai::message::Message> {
        crate::ext_tools::emit_message_end_replace(message)
    }

    fn turn_end(
        &self,
        message: &pi_ai::message::Message,
        tool_results: &[pi_ai::message::Message],
        turn_index: u32,
    ) -> Option<pi_core::agent::TurnBoundary> {
        let boundary = crate::ext_tools::emit_turn_end_boundary(message, tool_results, turn_index);
        for entry in &boundary.entries {
            self.persist_message(entry);
        }
        crate::ext_tools::emit_ui_event(pi_tui::TuiEvent::ExtensionUiInvalidate);
        Some(boundary)
    }

    /// ref `sdk.ts:351-356`：发请求前通知扩展（`before_provider_request`）。
    ///
    /// 使用方（`pi-agent-resilience` 计数、`context-gateway` 遥测）都**不改请求**，
    /// 所以这里只派发通知、不替换载荷（`None`）。载荷本身不发给扩展：
    /// ref 传的是 provider 请求体，而我们的请求体要到 provider 序列化层才成形，
    /// 当前无人读取它（两个扩展的处理器都不看参数）。
    fn before_provider_request(
        &self,
        payload: serde_json::Value,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Option<serde_json::Value> {
        crate::ext_tools::transform_before_provider_request(payload, cancel)
    }

    fn emit(&self, event: pi_core::agent::AgentEvent) {
        use pi_core::agent::AgentEvent;
        // 运行期事件统一由 `ext_tools::forward_extension_event` 派发（与 print/rpc 同源），
        // 下面的 match 只负责映射成 TUI 事件。
        crate::ext_tools::forward_extension_event(&event);
        let mapped = match event {
            AgentEvent::MessageEnd { message } => {
                // ref `agent-session.ts:1093-1099`：`message_end` **必须派发给扩展**，
                // 载荷是定稿消息 `{type, message}`。
                //
                // 已装扩展有 4 处订阅它：
                // - `pi-agent-resilience`（`index.ts:234`）：每次响应结束复位看门狗/预算；
                // - `pi-ai-summary`（`src/events.ts:186`）：累计 token 与费用；
                // - `context-gateway`（`index.ts:97`）：`telemetry.response(event.message)`。
                // 此前完全不派发 ⇒ 这些逻辑从未执行（清单里唯一漏掉的"最常用"事件）。
                //
                // 返回值语义（ref 允许处理器**替换消息**）：由 `EventSink::message_end()`
                // 调用 `emit_message_end_replace` 完成，替换结果在 `run_loop` 里落盘。
                // 派发在 `EventSink::message_end()` 里做（含替换语义）；这里只做 UI 映射，
                // 否则 assistant 的 `message_end` 会派发两次。
                // 定稿消息在这里逐条落盘（ref `agent-session.ts:921-942`）。
                self.persist_message(&message);
                match &message {
                    // 助手消息定稿 ⇒ 更新 footer 左段（照 footer.ts:132-135/150-155）。
                    pi_ai::message::Message::Assistant(assistant) => {
                        // 定稿后补一次标签：流式期间 `ThinkingEnd` 已经给过，这里覆盖
                        // 多 run/截断/扩展晚到的情形，保证最终屏与回放一致。
                        let labels = thinking_labels_for_message(&assistant.content);
                        if labels
                            .iter()
                            .any(|(label, hidden)| label.is_some() || hidden.is_some())
                        {
                            let _ = self.tx.send(TuiEvent::ThinkingLabels(labels));
                        }
                        // P7-6an/P（真机 5b「问话后无反馈」）：provider 失败在 ref 里是**一条
                        // `stopReason:"error"` 的 assistant 消息**，由 `assistant-message.ts:182-199`
                        // 渲染成 `Error: <errorMessage>`；`length` 渲染"Response was truncated…"；
                        // `aborted` 渲染 errorMessage 或 "Operation aborted"。
                        // 我们原来只渲染 `content`（错误消息 content 为空）⇒ 屏幕上一片空白。
                        let notice = crate::tui::assistant_notice(
                            &assistant.stop_reason,
                            assistant.error_message.as_deref(),
                        );
                        let notice_delta = notice;
                        // F30/S1：每轮结束把上下文用量同步给扩展 ctx（ref `agent-session.ts:3893-3895`）。
                        if self.context_window > 0 {
                            let used = pi_ai::calculate_context_tokens(&assistant.usage);
                            let tokens = if used > 0 {
                                used
                            } else {
                                let text_tokens = pi_core::agent::compaction::estimate_tokens(
                                    &pi_ai::message::Message::Assistant(assistant.clone()),
                                );
                                let projected = self
                                    .context_tokens
                                    .load(std::sync::atomic::Ordering::Relaxed);
                                if projected > 0 {
                                    projected + text_tokens
                                } else {
                                    pi_core::agent::compaction::estimate_tokens(
                                        &self.system_message,
                                    ) + text_tokens
                                }
                            };
                            let pct = tokens as f64 / self.context_window as f64 * 100.0;
                            crate::ext_tools::update_ctx_usage(
                                Some(tokens),
                                self.context_window,
                                Some(pct),
                            );
                        }
                        let window = if self.context_window >= 1000 {
                            format!("{}k", self.context_window / 1000)
                        } else {
                            self.context_window.to_string()
                        };
                        let percent = if self.context_window == 0 {
                            None
                        } else if pi_ai::calculate_context_tokens(&assistant.usage) > 0 {
                            // 有 usage（T01 的 `↑10 ↓2`）：用量口径 ⇒ 12/128000 = 0.0%。
                            // 基数用 ref `utils/estimate.ts:18-20` 的 `calculateContextTokens`：
                            // `totalTokens || input+output+cacheRead+cacheWrite`（**含 cache**）。
                            Some(
                                pi_ai::calculate_context_tokens(&assistant.usage) as f64
                                    / self.context_window as f64
                                    * 100.0,
                            )
                        } else {
                            // 无 usage（T05 的 markdown 夹具）：系统提示 + 本条消息的估算口径
                            // （`footer.ts:112-113` 的 `contextUsage.percent`；T05 golden 显示 1.1%）。
                            let text_tokens = pi_core::agent::compaction::estimate_tokens(
                                &pi_ai::message::Message::Assistant(assistant.clone()),
                            );
                            let system_tokens =
                                pi_core::agent::compaction::estimate_tokens(&self.system_message);
                            // 与 ref `compaction.ts:218-246 estimateContextTokens` 同口径：
                            // 没有 usage 时百分比按**整个投影**（系统提示 + 会话里全部消息）估算，
                            // 而不是只算最后一条 assistant（旧实现少算 user/toolResult ⇒ 1.1% 而 TS 1.2%）。
                            // 投影在提交本轮输入时算好并放进 sink（`set_context_tokens`）。
                            let projected = self
                                .context_tokens
                                .load(std::sync::atomic::Ordering::Relaxed);
                            let tokens = if projected > 0 {
                                projected
                            } else {
                                system_tokens + text_tokens
                            };
                            if projected == 0 {
                                let _ = text_tokens;
                            }
                            Some(tokens as f64 / self.context_window as f64 * 100.0)
                        };
                        // 有错误/截断提示时优先把它送进会话区（否则用户看不到任何反馈）。
                        if std::env::var_os("PI_TUI_DUMP_TRANSCRIPT").is_some() {
                            if let Ok(mut file) = std::fs::OpenOptions::new()
                                .create(true)
                                .append(true)
                                .open("/tmp/p78c-events.log")
                            {
                                use std::io::Write as _;
                                let _ = writeln!(
                                    file,
                                    "MessageEnd stop={:?} notice={:?}",
                                    assistant.stop_reason,
                                    notice_delta.is_some()
                                );
                            }
                        }
                        // F51：**每次失败的尝试都要渲染提示**，包括重试轮。
                        // ref 的每一轮都是一条 `stopReason:"error"` 的 assistant 消息，
                        // `assistant-message.ts:182-199` 各自渲染一条 `Error: …`；
                        // 真机 100×30 实测 TS 出现 3 条（每次尝试一条）+ 1 条汇总。
                        // 早先这里在 `attempt > 0` 时把提示吞掉了（当时是为了压掉
                        // "每轮重新宣告历史导致 Error 累积"，而那个问题已由
                        // `set_announce_from(history_size)` 从源头解决）。
                        if let Some(delta) = notice_delta {
                            // 提示是**独立**块（ref `assistant-message.ts:182-199`：`Spacer(1)` 之后
                            // 的 `Text`）。早先走 `AssistantDelta` 会把它拼在正文同一行
                            // （"Hello Error: …"），与 ref 的"空行 + 提示"不一致。
                            let text = delta.trim_start_matches('\n').to_string();
                            if self.tx.send(TuiEvent::AssistantNotice(text)).is_err() {
                                return;
                            }
                        }
                        Some(TuiEvent::Usage {
                            input: assistant.usage.input,
                            output: assistant.usage.output,
                            percent,
                            window,
                            auto: true,
                            cost: None,
                            cache_read: assistant.usage.cache_read,
                            cache_write: assistant.usage.cache_write,
                            cache_hit_rate: pi_ai::calculate_context_tokens(&assistant.usage)
                                .checked_div(
                                    assistant.usage.input
                                        + assistant.usage.cache_read
                                        + assistant.usage.cache_write,
                                )
                                .map(|_| {
                                    assistant.usage.cache_read as f64
                                        / (assistant.usage.input
                                            + assistant.usage.cache_read
                                            + assistant.usage.cache_write)
                                            .max(1) as f64
                                        * 100.0
                                }),
                        })
                    }
                    other => {
                        let _ = other;
                        None
                    }
                }
            }
            AgentEvent::MessageUpdate {
                message: _,
                assistant_event,
            } => {
                // ref `agent-session.ts:1084-1091`：`message_update` 的扩展派发统一走
                // `emit` 开头的 `forward_extension_event`（与 print/rpc 同源，仅一次）。
                // 这里只把增量映射成 TUI 事件；不再重复序列化整份快照/重复派发。
                match assistant_event {
                    Some(pi_ai::AssistantEvent::TextDelta { delta, .. }) => {
                        Some(TuiEvent::AssistantDelta(delta))
                    }
                    // P7-6ao/T：thinking 增量单独进会话区（ref 默认**显示** thinking，
                    // 见 `settings-manager.ts:978`）。
                    Some(pi_ai::AssistantEvent::ThinkingDelta { delta, .. }) => {
                        Some(TuiEvent::ThinkingDelta(delta))
                    }
                    // thinking 块结束就把扩展标签补上：扩展只接管隐藏态的一行标签，
                    // 流式条目原先永远是 `label: None` ⇒ 真实 `pi-ai-summary` 下
                    // 全程显示 `Thinking...`，而定稿/回放才是 `+ Thought: …`。
                    Some(pi_ai::AssistantEvent::ThinkingEnd { content, .. }) => {
                        let blocks = [serde_json::json!({
                            "type": "thinking",
                            "thinking": content,
                        })];
                        // 单条标签同样带**折叠覆盖**：扩展可能在 updateContent 里
                        // 把这一行改成折叠（`pi-ai-summary` 的默认行为）。
                        let (label, hidden) = crate::ext_tools::thinking_label(&blocks);
                        if label.is_some() || hidden.is_some() {
                            let _ = self
                                .tx
                                .send(TuiEvent::ThinkingLabels(vec![(label, hidden)]));
                        }
                        None
                    }
                    Some(pi_ai::AssistantEvent::Start)
                    | Some(pi_ai::AssistantEvent::TextStart { .. })
                    | Some(pi_ai::AssistantEvent::TextEnd { .. })
                    | Some(pi_ai::AssistantEvent::ThinkingStart { .. })
                    | None => None,
                    Some(other) => {
                        let _ = other;
                        None
                    }
                }
            }
            AgentEvent::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
            } => Some(TuiEvent::ToolCall {
                id: tool_call_id,
                name: tool_name.clone(),
                summary: tool_summary_for(&tool_name, &args),
                args_json: Some(args.to_string()),
                // 扩展 `renderCall` 的降级行（无渲染器/不支持时 `None` ⇒ 内置渲染）。
                // 宽度在渲染层再裁剪，这里给一个足够大的值，避免提前截断丢失内容。
                render_lines: crate::ext_tools::render_tool_block(
                    &tool_name,
                    "call",
                    serde_json::json!({ "args": args }),
                    4096,
                ),
            }),
            AgentEvent::ToolExecutionEnd {
                tool_call_id,
                tool_name,
                result,
                is_error,
            } => {
                // 结果正文：把所有 text 块按换行拼接（ref `render-utils.ts` 的
                // `getTextOutput` 同口径），图片块在 TUI 里略过。
                let mut parts: Vec<String> = Vec::new();
                // 形状是 `{"content":[{type:"text",text:…}]}`（`run.rs::tool_result_json`
                // 的形态；不是裸数组），`details` 同层。
                let blocks = result
                    .get("content")
                    .and_then(|content| content.as_array())
                    .or_else(|| result.as_array());
                // 图片块：实时路径同样要渲染（ref `tool-execution.ts:384-405`），
                // 这里收集出来随 `ToolResult` 一起下发，由 TUI 追加到工具块之后。
                let mut images: Vec<(String, String)> = Vec::new();
                // （下面的 `image` 分支会经 `image_for_display` 做 Kitty 的 PNG 转换）
                if let Some(blocks) = blocks {
                    for block in blocks {
                        match block.get("type").and_then(|kind| kind.as_str()) {
                            Some("text") => {
                                if let Some(text) = block.get("text").and_then(|text| text.as_str())
                                {
                                    parts.push(text.to_string());
                                }
                            }
                            Some("image") => {
                                if let (Some(data), Some(mime)) = (
                                    block.get("data").and_then(|value| value.as_str()),
                                    block.get("mimeType").and_then(|value| value.as_str()),
                                ) {
                                    if let Some(prepared) =
                                        image_for_display(data.to_string(), mime.to_string())
                                    {
                                        images.push(prepared);
                                    }
                                }
                            }
                            _other => {}
                        }
                    }
                }
                // 扩展 `renderResult` 的降级行（ref `tool-execution.ts:341-366`）：
                // 结果区单独一段；无渲染器/不支持时 `None`，仍用内置文本。
                let render_lines = crate::ext_tools::render_tool_block(
                    &tool_name,
                    "result",
                    serde_json::json!({
                        "result": result,
                        "options": { "expanded": false, "isPartial": false },
                    }),
                    4096,
                );
                Some(TuiEvent::ToolResult {
                    id: tool_call_id,
                    output: parts.join("\n"),
                    is_error,
                    images: (!images.is_empty()).then(|| images.into_boxed_slice()),
                    render_lines,
                    payload: Some(serde_json::json!({
                        "content": result.get("content").cloned().unwrap_or(serde_json::Value::Null),
                        "details": result.get("details").cloned().unwrap_or(serde_json::Value::Null),
                        // ref `tool-execution.ts:85-89` 的 `result` 形状是
                        // `{content, isError, details}`——`isError` 是**独立字段**，
                        // 不在 content 里。扩展侧判错靠 `result.isError === true`
                        // （`pi-ai-summary/src/summaries.ts:64-72` 的 status 推导）。
                        "isError": is_error,
                    })
                    .to_string()),
                })
            }
            AgentEvent::AgentStart => Some(TuiEvent::RunWorking {
                active: true,
                epoch: self.epoch,
            }),
            AgentEvent::AgentSettled => Some(TuiEvent::RunWorking {
                active: false,
                epoch: self.epoch,
            }),
            // `agent_end` 的扩展派发由 `forward_extension_event` 统一处理。
            AgentEvent::AgentEnd { .. } => None,
            AgentEvent::TurnEnd { .. } => {
                // 扩展 boundary 由 EventSink::turn_end 处理；这里只保留 TUI 事件输出。
                None
            }
            // ref `agent-session.ts:1068-1073`：`turn_start` 的载荷是
            // `{type, turnIndex, timestamp}`（扩展用它做轮次计数）。
            AgentEvent::TurnStart => {
                // TUI 自己的轮次计数器（渲染用）；扩展侧由 `forward_extension_event` 计数。
                let _ui_turn_index = self
                    .turn_index
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                None
            }
            // ref `agent-session.ts:1077-1092`：`message_start` / `message_update` /
            // `message_end` 都派发给扩展。`pi-agent-resilience` 依赖 `message_update`
            // 做**流活动看门狗**与**文本循环检测**（`index.ts:203-227`），
            // `pi-ai-summary` 依赖 `message_end` 统计用量 —— 此前这三类一并不派发，
            // 那些扩展的相关逻辑从未生效。
            AgentEvent::MessageStart { .. } => None,
            // ref `agent-session.ts:1104-1110`：`tool_execution_update` 也派发给扩展。
            // `pi-ai-summary`（用户已装）用它记录**工具执行中**的诊断快照
            // （`src/events.ts:123-135`：`partialResult` 是累计快照而非增量）。
            // 此前不派发 ⇒ 它的诊断字段永远是 `hasPartialResult: undefined`。
            AgentEvent::ToolExecutionUpdate { .. } => None,
            AgentEvent::EntryAppended { .. }
            | AgentEvent::CompactionStart { .. }
            | AgentEvent::CompactionEnd { .. }
            | AgentEvent::SummarizationRetryScheduled { .. }
            | AgentEvent::SummarizationRetryAttemptStart { .. }
            | AgentEvent::SummarizationRetryFinished
            | AgentEvent::QueueUpdate
            | AgentEvent::AutoRetryStart { .. }
            | AgentEvent::AutoRetryEnd { .. } => None,
        };
        if let Some(tui_event) = mapped {
            // 接收端关闭（TUI 已退出）不是错误：丢弃即可。
            let _ = self.tx.send(tui_event);
        }
    }
}

/// 对会进入会话区 Markdown 的事件应用扩展的变换器（ref `types.ts:1473`）。
///
/// 覆盖 ref 把变换器传进去的那两类组件（`interactive-mode.ts:2137-2139`）：
/// 用户消息（`UserMessageComponent`）与助手消息（`AssistantMessageComponent`）。
/// 只在**有扩展注册变换器时**才走 RPC（`transform_markdown` 内部先查计数）。
fn sanitize_event_markdown(event: TuiEvent) -> TuiEvent {
    if crate::ext_tools::markdown_transformer_count() == 0 {
        return event;
    }
    match event {
        // 助手流式增量：逐块替换等价于整段替换（变换器做的是字面量替换）。
        TuiEvent::AssistantDelta(delta) => {
            TuiEvent::AssistantDelta(crate::ext_tools::transform_markdown(&delta, 0))
        }
        other => other,
    }
}

/// 当前毫秒时间戳（`turn_start` 事件载荷的 `timestamp`，ref 用 `Date.now()`）。
#[expect(
    dead_code,
    reason = "保留给后续 TUI 事件时间戳；当前扩展派发已统一到 forward_extension_event"
)]
fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod replay_duplicate_tool_id_tests {
    use super::transcript_from_messages;

    fn assistant_with_call(id: &str) -> pi_ai::message::Message {
        pi_ai::message::Message::Assistant(Box::new(pi_ai::AssistantMessage {
            role: "assistant".to_string(),
            content: vec![pi_ai::types::Content::ToolCall {
                id: id.to_string(),
                name: "bash".to_string(),
                arguments: serde_json::json!({ "command": "echo hi" })
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                thought_signature: None,
            }],
            api: "openai-completions".to_string(),
            provider: "p".to_string(),
            model: "m".to_string(),
            response_model: None,
            usage: pi_ai::Usage::default(),
            stop_reason: pi_ai::StopReason::ToolUse,
            error_message: None,
            raw_stop_reason: None,
            end_turn: None,
            response_id: None,
            timestamp: 0,
        }))
    }

    fn result_for(id: &str, text: &str) -> pi_ai::message::Message {
        pi_ai::message::Message::ToolResult {
            tool_call_id: id.to_string(),
            tool_name: "bash".to_string(),
            content: vec![pi_ai::message::ToolResultContent::Text {
                text: text.to_string(),
                extra: serde_json::Map::new(),
            }],
            is_error: false,
            timestamp: 0,
            extra: serde_json::Map::new(),
        }
    }

    /// 同一个 `toolCallId` 在历史里出现两次（重试把同一调用连同结果又写了一遍）：
    /// 回放时**两份都要拿到结果**，否则先出现的那一份在扩展眼里是"仍在运行"。
    #[test]
    fn duplicate_tool_call_ids_all_receive_the_result() {
        let messages = vec![
            assistant_with_call("dup"),
            result_for("dup", "输出 A"),
            assistant_with_call("dup"),
            result_for("dup", "输出 B"),
        ];
        let items = transcript_from_messages(&messages);
        let calls: Vec<(Option<String>, bool)> = items
            .iter()
            .filter_map(|item| match item {
                pi_tui::TranscriptItem::ToolCall {
                    output,
                    result_payload,
                    ..
                } => Some((output.clone(), result_payload.is_some())),
                _other => None,
            })
            .collect();
        assert_eq!(calls.len(), 2, "应有两条同 id 的工具行：{calls:?}");
        for (output, has_payload) in &calls {
            assert!(output.is_some(), "每一份同 id 行都要有输出：{calls:?}");
            assert!(*has_payload, "每一份同 id 行都要有结果载荷：{calls:?}");
        }
        assert_eq!(
            calls[0].0.as_deref(),
            Some("输出 A"),
            "第一个结果配第一份调用"
        );
        assert_eq!(
            calls[1].0.as_deref(),
            Some("输出 B"),
            "第二个结果配第二份调用"
        );
    }

    /// 两个调用都在结果之前（`call, call, result, result`）也要按顺序一一配对，
    /// 不能"第一个结果填两行、第二个结果丢掉"。
    #[test]
    fn duplicate_calls_pair_positionally_when_results_come_last() {
        let messages = vec![
            assistant_with_call("dup"),
            assistant_with_call("dup"),
            result_for("dup", "输出 A"),
            result_for("dup", "输出 B"),
        ];
        let items = transcript_from_messages(&messages);
        let outputs: Vec<Option<String>> = items
            .iter()
            .filter_map(|item| match item {
                pi_tui::TranscriptItem::ToolCall { output, .. } => Some(output.clone()),
                _other => None,
            })
            .collect();
        assert_eq!(
            outputs,
            vec![Some("输出 A".to_string()), Some("输出 B".to_string())],
            "按出现顺序一一配对"
        );
    }
}

#[cfg(test)]
mod r3_wiring_tests {
    use super::{startup_bytes, take_exit_once};

    /// 启动字节：r3 **不含** `?1049h`；R1/R2 含。
    #[test]
    fn startup_bytes_never_enter_alt_screen_for_r3() {
        let r3 = std::str::from_utf8(startup_bytes()).expect("启动字节不是 UTF-8");
        assert!(
            !r3.contains("\x1b[?1049h"),
            "r3 启动不应进入备用屏幕：{r3:?}"
        );
        // Unix 请求括号粘贴；Windows **不请求**（ConPTY 会把标记拆坏并漏出 `1~`）。
        #[cfg(not(windows))]
        assert!(
            r3.contains("\x1b[?2004h"),
            "Unix 启动应开启括号粘贴：{r3:?}"
        );
        #[cfg(windows)]
        assert!(
            !r3.contains("\x1b[?2004h"),
            "Windows 启动不应请求括号粘贴（ConPTY 会拆坏标记）：{r3:?}"
        );
        // P7-6ae/S2b：kitty 查询三元组已接线（应答由协商层消费），顺序 2004h → kitty → 25l。
        // Windows 不请求括号粘贴（见上面的平台断言），因此只在该平台校验 hideCursor 存在。
        #[cfg(not(windows))]
        {
            let paste_at = r3.find("\x1b[?2004h").expect("缺 2004h");
            let hide_at = r3.find("\x1b[?25l").expect("缺 hideCursor");
            assert!(paste_at < hide_at, "启动顺序应为 2004h → 25l：{r3:?}");
        }
        #[cfg(windows)]
        assert!(r3.contains("\x1b[?25l"), "Windows 启动应隐藏光标：{r3:?}");
        // Windows 不发 kitty 查询（没有协商层消费应答），只在 Unix 断言该三元组。
        #[cfg(not(windows))]
        {
            let kitty_at = r3
                .find("\x1b[>5u\x1b[?u\x1b[c")
                .expect("缺 kitty 查询三元组");
            let paste_at = r3.find("\x1b[?2004h").expect("缺 2004h");
            let hide_at = r3.find("\x1b[?25l").expect("缺 hideCursor");
            assert!(
                paste_at < kitty_at && kitty_at < hide_at,
                "启动顺序应为 2004h → kitty → 25l：{r3:?}"
            );
        }
    }

    /// 退出幂等：连续调用只放行第一次（正常退出 + 信号 + panic hook 共用）。
    #[test]
    fn exit_gate_is_idempotent() {
        let mut restored = false;
        assert!(take_exit_once(&mut restored), "第一次应放行");
        assert!(!take_exit_once(&mut restored), "第二次应被拦下");
        assert!(!take_exit_once(&mut restored), "第三次应被拦下");
    }
}

/// P7-6p(续4)/W1：**诊断转储**（编译期 feature `diag-frame-dump`，默认不含）。
///
/// 只在 r3 路径、只写文件（`$PI_RS_DUMP_DIR/frames.jsonl`），**不写 stdout/stderr**，不改变渲染字节。
#[cfg(feature = "diag-frame-dump")]
mod diag_dump {
    use std::io::Write;

    /// 记录一帧：`seq`、宽高、行数、行哈希、`DiffState` 摘要、写出字节数；`lines.len() > height` 时附完整 lines。
    pub fn dump_frame(
        seq: usize,
        width: usize,
        height: usize,
        lines: &[String],
        state: &pi_tui::diff::DiffState,
        written: usize,
    ) {
        let Some(dir) = std::env::var_os("PI_RS_DUMP_DIR") else {
            return;
        };
        let path = std::path::Path::new(&dir).join("frames.jsonl");
        let hash = {
            // FNV-1a（稳定、无需依赖）
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for line in lines {
                for byte in line.as_bytes() {
                    h ^= u64::from(*byte);
                    h = h.wrapping_mul(0x1000_0000_01b3);
                }
                h ^= 0xff;
                h = h.wrapping_mul(0x1000_0000_01b3);
            }
            h
        };
        let mut body = format!(
            "{{\"seq\":{seq},\"width\":{width},\"height\":{height},\"lines\":{},\"hash\":{hash},\"viewport_top\":{},\"hardware_cursor_row\":{},\"prev_lines\":{},\"written\":{written}",
            lines.len(),
            state.previous_viewport_top,
            state.hardware_cursor_row,
            state.previous_lines.len()
        );
        if lines.len() > height {
            body.push_str(",\"full_lines\":[");
            body.push_str(
                &lines
                    .iter()
                    .map(|l| format!("{l:?}"))
                    .collect::<Vec<_>>()
                    .join(","),
            );
            body.push(']');
        }
        body.push('}');
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(file, "{body}");
        }
    }
}

#[cfg(test)]
mod p76ab_tests {
    use super::r3_exit_bytes;

    /// S2：r3 退出顺序 `2004l` → `<u` →（可选）`>4;0m` → `25h`。
    #[test]
    fn r3_exit_order_matches_ref() {
        let plain = r3_exit_bytes(true, false);
        let paste = plain.find("\x1b[?2004l").expect("缺 2004l");
        let pop = plain.find("\x1b[<u").expect("缺 kitty pop");
        let cursor = plain.find("\x1b[?25h").expect("缺 25h");
        assert!(
            paste < pop && pop < cursor,
            "顺序应为 2004l → <u → 25h：{plain:?}"
        );
        assert!(
            !plain.contains("\x1b[>4;0m"),
            "未开 modifyOtherKeys 时不应写 >4;0m"
        );
        let with_mok = r3_exit_bytes(true, true);
        assert!(
            with_mok.contains("\x1b[>4;0m"),
            "开过 modifyOtherKeys 时应写 >4;0m"
        );
        let not_pushed = r3_exit_bytes(false, false);
        assert!(!not_pushed.contains("\x1b[<u"), "未 push 过时不应写 <u");
    }

    /// S2b：r3 启动含 kitty 三元组（应答由协商层消费，实测无泄漏）。
    /// Windows 不发该查询（没有协商层消费应答，见 `startup_bytes`），故只在 Unix 断言。
    #[test]
    #[cfg(not(windows))]
    fn r3_startup_contains_kitty_triplet() {
        use super::startup_bytes;

        let bytes = std::str::from_utf8(startup_bytes()).expect("不是 UTF-8");
        assert!(
            bytes.contains("\x1b[>5u\x1b[?u\x1b[c"),
            "缺 kitty 查询三元组：{bytes:?}"
        );
        assert!(
            !bytes.contains("\x1b[?1049h"),
            "r3 不应进入备用屏幕：{bytes:?}"
        );
    }
}

/// P7-6ae/S3：**r3 的输入线程**——原始字节 → `input.rs` → 键名映射 → `TuiEvent`。
///
/// 与 crossterm 路径的差别：解析完全由 `pi_tui::input`（StdinBuffer 端口）负责，
/// 到期（孤立 ESC 10 ms / 序列 100 ms）由本线程按 `wake` 显式驱动 `flush()`。
/// `input.rs` / `term_negotiate` / `osc11` 的串联留到 S4。
/// Windows 按键 → `TuiEvent`。
///
/// 两条真机实测约束（2026-10-29，conhost + `WriteConsoleInputW` 注入真按键）：
/// - **只接受 `KeyEventKind::Press`**：crossterm 0.28 对 Windows 的 key-up 记录也产出
///   `Release`（`event/sys/windows/parse.rs:286-292`）；不过滤的话每个字符会被插入两次
///   （实测：只发 down 的 `abc` → `abc`，发 down+up 的 `xyz` → `xxyyzz`，`Ctrl+P` 也一次切两个）。
/// - **`Shift+Tab` 到达时就是 `KeyCode::BackTab`**（同一处 `VK_TAB if SHIFT`），不是
///   `Tab` + SHIFT；只写后者会落到 `_other => None` 被丢掉（真机 `Shift+Tab` 全无反应）。
#[cfg(any(windows, test))]
fn map_windows_key(key: crossterm::event::KeyEvent) -> Option<TuiEvent> {
    use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};

    if key.kind != KeyEventKind::Press {
        return None;
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Char(ch) if ctrl => match ch.to_ascii_lowercase() {
            'c' => Some(TuiEvent::Clear),
            'd' => Some(TuiEvent::CtrlD),
            'p' => Some(TuiEvent::CtrlP),
            'n' => Some(TuiEvent::CtrlN),
            's' => Some(TuiEvent::CtrlS),
            'o' => Some(TuiEvent::CtrlO),
            'l' => Some(TuiEvent::CtrlL),
            't' => Some(TuiEvent::CtrlT),
            'z' => Some(TuiEvent::CtrlZ),
            'a' => Some(TuiEvent::LineStart),
            'e' => Some(TuiEvent::LineEnd),
            'k' => Some(TuiEvent::DeleteToLineEnd),
            'u' => Some(TuiEvent::DeleteToLineStart),
            'w' => Some(TuiEvent::DeleteWordBackward),
            'j' => Some(TuiEvent::Newline),
            _unmapped => None,
        },
        KeyCode::Char(ch) => Some(TuiEvent::Char(ch)),
        // ref `packages/tui/src/keybindings.ts:143`：`tui.input.newLine = ["shift+enter", "ctrl+j"]`。
        // - **Shift+Enter** 是 ref 明确绑定的换行键，必须插入换行而不是提交（W-Q3 复核发现此前漏了）；
        // - **Ctrl+Enter** 是 ConPTY 对"粘贴里的换行"的编码，也必须按换行处理，
        //   不能当成提交（否则粘贴结束前的裸回车会直接提交）；
        // - `Ctrl+J` 由下面的 `Char('j') + CONTROL ⇒ Newline` 覆盖（同样来自 ref:143）。
        KeyCode::Enter if ctrl || key.modifiers.contains(KeyModifiers::SHIFT) => {
            Some(TuiEvent::Newline)
        }
        KeyCode::Enter => Some(TuiEvent::Enter),
        KeyCode::Backspace => Some(TuiEvent::Backspace),
        KeyCode::Esc => Some(TuiEvent::Escape),
        KeyCode::Left => Some(TuiEvent::CursorLeft),
        KeyCode::Right => Some(TuiEvent::CursorRight),
        KeyCode::Up => Some(TuiEvent::HistoryPrev),
        KeyCode::Down => Some(TuiEvent::HistoryNext),
        KeyCode::PageUp => Some(TuiEvent::PageUp),
        KeyCode::PageDown => Some(TuiEvent::PageDown),
        KeyCode::BackTab => Some(TuiEvent::BackTab),
        KeyCode::Tab if key.modifiers.contains(KeyModifiers::SHIFT) => Some(TuiEvent::BackTab),
        KeyCode::Tab => Some(TuiEvent::Tab),
        KeyCode::Home => Some(TuiEvent::LineStart),
        KeyCode::End => Some(TuiEvent::LineEnd),
        KeyCode::Delete => Some(TuiEvent::Delete),
        _other => None,
    }
}

/// 终端查询应答的过滤状态（Windows 专用）。
///
/// Windows 控制台把我们启动时发出的查询应答（DA1 `\x1b[?1;0c`、kitty `\x1b[?…u`、
/// OSC 11 颜色应答）也写进输入缓冲，crossterm 只把它当作一串 `KeyCode::Char` ⇒ 字符会被
/// 插进编辑器（真机实测：启动后编辑框里已有 `[?1;0c`，导致提示词被污染、`Ctrl+D`/`Ctrl+L`
/// 因 `input` 非空而失效）。Unix 的 `input.rs` 自带协商层，这里补一个最小等价实现。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum RespState {
    #[default]
    Idle,
    /// 收到 ESC，尚未确定是按键还是应答。
    AfterEsc,
    /// `ESC [` … 等 CSI 终止字节。
    Csi,
    /// `ESC ]` … 等 BEL / ST。
    Osc,
    /// OSC 内的 ESC，等 `\\`。
    OscEsc,
    /// `ESC O` 后的单个字符。
    Ss3,
}

/// [`RespFilter::feed`] 的结果。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
enum FilterOut {
    /// 丢弃（应答的一部分，或 ESC 还在等后续字符）。
    Nothing,
    /// 普通字符：原样发出。
    Char(char),
    /// 是用户的 Esc 键（不是应答）。
    Escape,
    /// 用户的 Esc 键 + 跟随字符。
    EscapeThenChar(char),
    /// 不是终端应答的 CSI/SS3 序列：**整段原样回放**（不能只吐后半截，
    /// 否则 `ESC[201~` 会漏成 `1~`——P8e-17 真机症状）。
    Sequence(String),
}

/// 应答过滤状态机（纯逻辑，可单测）。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Default)]
struct RespFilter {
    state: RespState,
    len: usize,
    /// Csi/Ss3 已收到的字节（含 `ESC[` 前缀），用于判定"应答"还是"回放"。
    seq: String,
}

#[cfg(any(windows, test))]
impl RespFilter {
    /// 单条序列的最大长度（防御无终止符的脏数据）。
    const MAX_LEN: usize = 64;

    /// 收到 Esc 键：先挂起，等下一个字符决定去向。
    ///
    /// OSC 序列里的 ESC 多半是 ST（`ESC \`）的前半段，不能当成用户的 Esc 键重置状态，
    /// 否则 `]11;rgb:…\` 这种应答会漏出 `Escape` + `Char('\')`。
    fn on_escape(&mut self) {
        self.state = match self.state {
            RespState::Osc | RespState::OscEsc => RespState::OscEsc,
            RespState::Idle | RespState::AfterEsc | RespState::Csi | RespState::Ss3 => {
                self.len = 0;
                self.seq.clear();
                RespState::AfterEsc
            }
        };
    }

    /// 超时（没有后续输入）时，挂起的 Esc 就是用户按的 Esc。
    ///
    /// **只能**在 `AfterEsc` 时放行：此前无条件 `state = Idle`，于是一个慢速的
    /// `ESC[201~`（ConPTY 逐字节、两字节间隔 > 10 ms）会在 tick 里被重置成 Idle，
    /// 已经吞掉的 `ESC[20` 不会补回，剩下的 `1~` 就当普通字符进编辑器
    /// —— 这正是真机看不到字符却多出 `1~` 的原因。
    fn take_pending_escape(&mut self) -> bool {
        if self.state == RespState::AfterEsc {
            self.state = RespState::Idle;
            self.len = 0;
            true
        } else {
            false
        }
    }

    /// 这条 CSI/SS3 序列是不是"终端对我们查询的应答"（应吞掉）。
    ///
    /// 只认已知形态；其余一律回放，避免把 `ESC[201~` 这类标记的尾巴吃掉。
    fn is_terminal_reply(sequence: &str) -> bool {
        let body = sequence
            .strip_prefix("\u{1b}[")
            .or_else(|| sequence.strip_prefix("\u{1b}O"));
        let Some(body) = body else {
            return false;
        };
        // DA1 应答：`?1;0c` 之类；kitty 键盘：`?<flags>u` / `><flags>u`；
        // 光标位置报告：`<row>;<col>R`；设备属性：`?…c`。
        body.starts_with('?') || body.starts_with('>') || body.ends_with('R')
    }

    /// 喂一个字符，返回该发出的内容。
    fn feed(&mut self, ch: char) -> FilterOut {
        match self.state {
            RespState::Idle => FilterOut::Char(ch),
            RespState::AfterEsc => match ch {
                '\x1b' => {
                    self.state = RespState::AfterEsc;
                    self.len = 0;
                    FilterOut::Escape
                }
                '[' => {
                    self.state = RespState::Csi;
                    self.len = 0;
                    self.seq.clear();
                    self.seq.push_str("\u{1b}[");
                    FilterOut::Nothing
                }
                ']' => {
                    self.state = RespState::Osc;
                    self.len = 0;
                    FilterOut::Nothing
                }
                'O' => {
                    self.state = RespState::Ss3;
                    self.seq.clear();
                    self.seq.push_str("\u{1b}O");
                    FilterOut::Nothing
                }
                other => {
                    self.state = RespState::Idle;
                    FilterOut::EscapeThenChar(other)
                }
            },
            RespState::Csi => {
                self.len = self.len.saturating_add(1);
                self.seq.push(ch);
                let terminated = ('\x40'..='\x7e').contains(&ch) || self.len > Self::MAX_LEN;
                if !terminated {
                    return FilterOut::Nothing;
                }
                self.state = RespState::Idle;
                let sequence = std::mem::take(&mut self.seq);
                if Self::is_terminal_reply(&sequence) {
                    // 确实是终端应答（DA1 / kitty / 光标报告等）：整段吞掉
                    FilterOut::Nothing
                } else {
                    // 不是应答：**整段原样回放**，绝不只吐尾巴
                    FilterOut::Sequence(sequence)
                }
            }
            RespState::Ss3 => {
                // SS3（`ESC O P` = F1、`ESC O A` = 上行…）永远是**按键**，不是正文；
                // 这里只负责不让它们变成文本。按键事件由 `map_windows_key` 处理。
                self.state = RespState::Idle;
                self.seq.clear();
                FilterOut::Nothing
            }
            RespState::Osc => {
                self.len = self.len.saturating_add(1);
                if ch == '\x07' || self.len > Self::MAX_LEN {
                    self.state = RespState::Idle;
                } else if ch == '\x1b' {
                    self.state = RespState::OscEsc;
                }
                FilterOut::Nothing
            }
            RespState::OscEsc => {
                self.state = if ch == '\\' {
                    RespState::Idle
                } else {
                    RespState::Osc
                };
                FilterOut::Nothing
            }
        }
    }
}

/// Windows 粘贴的“突发”合并（真机缺陷：多行粘贴会直接提交）。
///
/// 经典 conhost 的 Shift+Insert / 右键粘贴**不是** bracketed paste：它把整段文本拆成一串
/// `KEY_EVENT` 逐个送进来，行间是普通回车 ⇒ 第一行末尾的回车就被当成“提交”，
/// 整段粘贴变成多次对话（真机实测：粘贴 `L1⏎L2⏎L3⏎` 直接把 `L1` 发出）。
///
/// 判定办法是**回车后回看**：收到回车先挂起（不提交），`LOOKAHEAD_MS` 内还有字符进来
/// ⇒ 这是粘贴的换行，继续攒；超时没有后续输入 ⇒ 才把挂起的回车当成提交。
/// 只靠“字符间隔窗口”不够：实测 12 行粘贴会被 conhost 分块送达，块间间隔会超过窗口。
#[cfg(any(windows, test))]
#[derive(Debug, Default, Clone)]
struct PasteBurst {
    chars: Vec<char>,
    /// 本段突发第一个字符的时刻（用于判定“这是粘贴而不是打字”）。
    first_ms: u64,
    /// 挂起的回车（回看中，尚未决定是“粘贴换行”还是“提交”）。
    enter_pending: bool,
    last_ms: u64,
    /// 刚收到一个**普通 Enter（CR）**，还在等它是不是 CRLF 的前半。
    pending_cr: bool,
    /// 挂起的回车是 `LF`（`Ctrl+Enter`／用户 ctrl+j）——提交判定时要发 `Newline` 而不是 `Enter`。
    pending_is_lf: bool,
}

#[cfg(any(windows, test))]
impl PasteBurst {
    /// 同一段粘贴里字符之间的最大间隔（也是单字的合并窗口：
    /// 真机实测 conhost 首次送达可能比后续块晚十几毫秒，取 12 ms 会把首字符切出去；
    /// 人工打字 ≳ 60 ms/字，30 ms 不影响判定，代价是击键显示最多晚 30 ms）。
    const WINDOW_MS: u64 = 30;
    /// 回车之后的回看窗口：这段时间内还有字符 ⇒ 该回车是粘贴里的换行。
    const LOOKAHEAD_MS: u64 = 60;
    /// 缓冲上限（防御无换行的超大粘贴）。
    const MAX_CHARS: usize = 4096;
    /// ref `editor.ts:1296-1312` 的折叠阈值之一（>1000 字符）。
    const PASTE_FOLD_THRESHOLD: usize = 1000;
    /// 超过这个长度就认定为粘贴（人类打字达不到），改用更宽的空闲窗口。
    const LARGE_BURST: usize = 64;
    /// 大突发的空闲窗口（毫秒）。实测 1200 字符粘贴里偶发 >200 ms 的调度停顿，
    /// 会把一段切成两段（两段都不到折叠阈值 ⇒ 不折叠），故取 600 ms。
    const LARGE_BURST_IDLE_MS: u64 = 600;
    /// 判定“像粘贴”的平均按键间隔上限（毫秒）：人类打字不可能 5 ms/字。
    const PASTE_AVG_GAP_MS: u64 = 5;

    /// 收入一个字符；返回“上一段需要先发出的事件”（间隔超过窗口 ⇒ 两段不是同一次粘贴）。
    fn on_char(&mut self, ch: char, now_ms: u64) -> Option<Vec<TuiEvent>> {
        if self.pending_cr {
            // CR 后面不是 LF ⇒ 那个 CR 是真正的换行
            self.pending_cr = false;
            self.push_newline(true, now_ms);
        }
        if self.enter_pending {
            // 回车后紧跟字符 ⇒ 该回车是粘贴里的换行；但缓冲区为空时它是杂散换行
            // （启动残留 / 粘贴首尾），吸收掉不产生空行。
            if !self.chars.is_empty() {
                self.chars.push('\n');
            }
            self.enter_pending = false;
        }
        let mut flushed = if !self.chars.is_empty()
            && now_ms.saturating_sub(self.last_ms) > self.idle_window()
            && !self.chars.contains(&'\n')
        {
            Some(self.take())
        } else {
            None
        };
        if self.chars.is_empty() {
            self.first_ms = now_ms;
        }
        self.chars.push(ch);
        self.last_ms = now_ms;
        if self.chars.len() >= Self::MAX_CHARS {
            let tail = self.take();
            return Some(match flushed.as_mut() {
                Some(events) => {
                    events.extend(tail);
                    std::mem::take(events)
                }
                None => tail,
            });
        }
        flushed
    }

    /// 收入一个回车。
    ///
    /// 紧跟刚到的字符（≤ `WINDOW_MS`）⇒ 这是粘贴里的换行，直接并进缓冲；
    /// 否则挂起，交给 [`Self::tick`] 的回看窗口裁决（粘贴分块送达时空隙可能大于窗口）。
    /// 收入一个回车。`is_line_feed` 为真表示这是 `Ctrl+Enter`（ConPTY 对 `LF` 的编码）。
    ///
    /// P8e-17b：剪贴板的换行是 **CRLF**，终端把它拆成两个事件
    /// （真机日志 3418ms 普通 Enter + 3420ms Ctrl+Enter，间隔 2 ms）：
    /// - `CR` + `LF`（1-2 ms 内成对）⇒ **一个**换行；
    /// - `CR LF CR LF` ⇒ **两个**换行（空行不能被吞，这是上一次修过分的关键）。
    ///
    /// 因此只按"CR 是否紧跟 LF"配对，**不看时间窗**：`LF` 自带换行语义，
    /// `CR` 只是待定的前半段；若后面不是 LF 就补一个换行。
    fn on_enter(&mut self, is_line_feed: bool, now_ms: u64) {
        if self.pending_cr {
            self.pending_cr = false;
            // 前一个 CR 到此结算：CR 单独出现也是换行（老 Mac 风格或真按回车）
            self.push_newline(is_line_feed, now_ms);
            if !is_line_feed {
                // 连续两个 CR：当前这个继续待定
                self.pending_cr = true;
            }
            return;
        }
        if is_line_feed {
            self.push_newline(true, now_ms);
            return;
        }
        self.pending_cr = true;
    }

    /// 把一个已经确定是"换行"的回车并进缓冲区（或挂起等提交判定）。
    fn push_newline(&mut self, is_lf: bool, now_ms: u64) {
        let immediate =
            !self.chars.is_empty() && now_ms.saturating_sub(self.last_ms) <= Self::WINDOW_MS;
        self.last_ms = now_ms;
        if immediate {
            self.chars.push('\n');
            self.enter_pending = false;
            return;
        }
        if self.enter_pending && !self.chars.is_empty() {
            self.chars.push('\n');
        }
        // 缓冲区为空时挂起的换行是"杂散回车"（启动残留/粘贴首尾），直接吸收
        self.enter_pending = true;
        self.pending_is_lf = is_lf;
    }

    /// 定时驱动（poll 超时）：回看窗口到期 ⇒ 决定挂起的回车是“粘贴换行”还是“提交”。
    /// 当前这段突发允许的空闲间隔（毫秒）。
    ///
    /// 大突发（≥ `LARGE_BURST` 字符）说明是粘贴而非打字（人类 30 ms 打不出 64 个字），
    /// 此时把窗口放宽到 200 ms：实测 1200 字符粘贴偶发因调度停顿被切成两段，
    /// 切开后每段都不到折叠阈值，折叠就不会触发（W-Q3 真机 5 次里出现 1 次）。
    fn idle_window(&self) -> u64 {
        if self.chars.len() >= Self::LARGE_BURST && self.looks_like_paste() {
            Self::LARGE_BURST_IDLE_MS
        } else {
            Self::WINDOW_MS
        }
    }

    /// 平均按键间隔 <= `PASTE_AVG_GAP_MS` 且长度够 ⇒ 是粘贴（人类打字达不到这个速率）。
    fn looks_like_paste(&self) -> bool {
        if self.chars.len() < 2 {
            return false;
        }
        let span = self.last_ms.saturating_sub(self.first_ms);
        span / (self.chars.len() as u64 - 1) <= Self::PASTE_AVG_GAP_MS
    }

    fn tick(&mut self, now_ms: u64) -> Option<Vec<TuiEvent>> {
        if self.pending_cr && now_ms.saturating_sub(self.last_ms) >= Self::LOOKAHEAD_MS {
            // CR 已经等满一个回看窗：确定它是"真回车"（不是 CRLF 前半），
            // 直接按纯回车裁决（空缓冲 ⇒ 提交），不必再等一轮。
            self.pending_cr = false;
            self.enter_pending = true;
            self.pending_is_lf = false;
        }
        let idle = now_ms.saturating_sub(self.last_ms);
        if self.enter_pending && idle >= Self::LOOKAHEAD_MS {
            self.enter_pending = false;
            if self.chars.is_empty() {
                // 纯 `LF`（用户按 ctrl+j / ConPTY 的 Ctrl+Enter）⇒ 插入换行；
                // 纯 `CR` ⇒ 提交。
                return Some(vec![if self.pending_is_lf {
                    TuiEvent::Newline
                } else {
                    TuiEvent::Enter
                }]);
            }
            if self.chars.contains(&'\n') {
                // 多行内容后面的回车 ⇒ 粘贴末尾的换行，并入粘贴、不提交。
                self.chars.push('\n');
                return Some(self.take());
            }
            // 单行内容 + 回车 ⇒ 提交。
            let mut events = self.take();
            events.push(TuiEvent::Enter);
            return Some(events);
        }
        if self.enter_pending {
            return None;
        }
        if !self.chars.is_empty() && idle > self.idle_window() {
            return Some(self.take());
        }
        None
    }

    /// 收到非字符事件（Ctrl+*、方向键等）：立刻按 [`Self::tick`] 的同一套规则结清缓冲。
    #[cfg_attr(not(windows), allow(dead_code))]
    fn take_all(&mut self) -> Vec<TuiEvent> {
        if self.pending_cr {
            self.pending_cr = false;
            self.push_newline(true, self.last_ms);
        }
        if !self.enter_pending {
            return self.take();
        }
        self.enter_pending = false;
        if self.chars.is_empty() {
            return vec![if self.pending_is_lf {
                TuiEvent::Newline
            } else {
                TuiEvent::Enter
            }];
        }
        if self.chars.contains(&'\n') {
            self.chars.push('\n');
            return self.take();
        }
        let mut events = self.take();
        events.push(TuiEvent::Enter);
        events
    }

    /// 取出缓冲内容（不清 `enter_pending`）。
    /// 是否有待决内容（正在攒的字符或挂起的回车）。
    fn is_pending(&self) -> bool {
        !self.chars.is_empty() || self.enter_pending || self.pending_cr
    }

    fn take(&mut self) -> Vec<TuiEvent> {
        let chars = std::mem::take(&mut self.chars);
        self.first_ms = 0;
        // 多行，或长度超过 ref 的折叠阈值（`editor.ts:1296-1312`：>1000 字符）⇒ 当成一次粘贴。
        // 后者是 W-Q3 真机发现的缺口：单行 1200 字符粘贴没有换行，旧判定会逐字符插入，
        // 永远触发不了“折叠”（人类不可能在 30 ms 的突发窗口里打出 1000 个字符）。
        if chars.contains(&'\n') || chars.len() > Self::PASTE_FOLD_THRESHOLD {
            vec![TuiEvent::Paste(chars.into_iter().collect())]
        } else {
            chars.into_iter().map(TuiEvent::Char).collect()
        }
    }
}

/// Windows 输入线程：crossterm `event::read` → `TuiEvent`。
///
/// Windows 控制台的 VT 输入模式对 `Ctrl+<字母>` 的字节转换不可靠（真机实测
/// `Ctrl+D` 收不到 `0x04`、`Ctrl+P` 收不到 `0x10`），而 crossterm 直接给出
/// `KeyCode::Char` + `CONTROL`。Unix 仍走字节路径（与 golden 逐字节对齐）。
/// 这里还要额外做两件事：只收 `Press`（见 [`map_windows_key`]）、抹掉终端查询应答
/// （见 [`RespFilter`]）。
/// Windows 输入线程的**纯逻辑**部分（可注入时钟，Linux 上也能单测）。
///
/// 组合三件事：`RespFilter`（抹掉 DA1 应答）、`PasteBurst`（conhost 逐键粘贴合批）、
/// `BracketPaste`（ConPTY 把 `ESC[200~`/`ESC[201~` 拆成按键时的重组）。
#[cfg(any(windows, test))]
#[derive(Default)]
pub struct WindowsInput {
    filter: RespFilter,
    burst: PasteBurst,
    bracket: crate::bracket_paste::BracketPaste,
}

#[cfg(any(windows, test))]
impl WindowsInput {
    /// 喂一个 crossterm 按键事件。
    pub fn on_key(
        &mut self,
        key: crossterm::event::KeyEvent,
        now_ms: u64,
    ) -> Vec<pi_tui::TuiEvent> {
        use crate::bracket_paste::{BracketInput, BracketOut};
        if key.kind == crossterm::event::KeyEventKind::Press {
            let input = match key.code {
                crossterm::event::KeyCode::Esc => BracketInput::Esc,
                crossterm::event::KeyCode::Char(ch) => BracketInput::Char(ch),
                // ConPTY 在括号粘贴内部把换行送成 Ctrl+Enter：收集时必须当成 '\n'，
                // 否则会被判成"其它按键"从而中断整段收集。
                crossterm::event::KeyCode::Enter
                    if key
                        .modifiers
                        .contains(crossterm::event::KeyModifiers::CONTROL) =>
                {
                    BracketInput::Char('\n')
                }
                // ConPTY 把粘贴文本里的 tab 还原成 VK_TAB 键事件：收集期它是**正文的一部分**
                // （ref `editor.ts:1146` 把 tab 展开成 4 空格），不能当成“其它按键”中断收集。
                // 空闲时 `feed` 会原样 `Pass` 回来，仍按 `TuiEvent::Tab`（补全）处理。
                crossterm::event::KeyCode::Tab => BracketInput::Char('\t'),
                _other => BracketInput::Other,
            };
            match self.bracket.feed(input, now_ms) {
                BracketOut::Consumed => return Vec::new(),
                BracketOut::Paste(text) => {
                    let mut emitted = self.burst.take_all();
                    emitted.push(pi_tui::TuiEvent::Paste(text));
                    return emitted;
                }
                // 暂扣的 Esc 被判定"不是标记"：先把它放出去，再处理当前字符
                BracketOut::EscReleased => return vec![pi_tui::TuiEvent::Escape],
                // 标记残片按正文交回（不静默丢字）。这里是"前缀 + 一个非字符键"的交错，
                // 概率极低；正文优先插入，该按键丢弃（比把 `[20` 漏进正文安全）。
                BracketOut::TextThen(text, _input) => {
                    let mut emitted = self.burst.take_all();
                    emitted.push(pi_tui::TuiEvent::Paste(text));
                    return emitted;
                }
                BracketOut::Pass(_) => {}
            }
        }
        let Some(mapped) = map_windows_key(key) else {
            return Vec::new();
        };
        let mut emitted: Vec<pi_tui::TuiEvent> = Vec::new();
        match mapped {
            pi_tui::TuiEvent::Escape => {
                emitted.extend(self.burst.take_all());
                self.filter.on_escape();
            }
            pi_tui::TuiEvent::Char(ch) => match self.filter.feed(ch) {
                FilterOut::Nothing => {}
                FilterOut::Char(ch) => {
                    if let Some(previous) = self.burst.on_char(ch, now_ms) {
                        emitted.extend(previous);
                    }
                }
                FilterOut::Escape => {
                    emitted.extend(self.burst.take_all());
                    emitted.push(pi_tui::TuiEvent::Escape);
                }
                FilterOut::EscapeThenChar(ch) => {
                    emitted.extend(self.burst.take_all());
                    emitted.push(pi_tui::TuiEvent::Escape);
                    if let Some(previous) = self.burst.on_char(ch, now_ms) {
                        emitted.extend(previous);
                    }
                }
                FilterOut::Sequence(sequence) => {
                    // 非应答的 CSI/SS3（例如漏过括号重组的 `ESC[201~`）：整段
                    // 按普通输入回放，避免只吐尾巴（真机 `1~`）。
                    for ch in sequence.chars() {
                        if let Some(previous) = self.burst.on_char(ch, now_ms) {
                            emitted.extend(previous);
                        }
                    }
                }
            },
            // ConPTY 把粘贴里的换行送成 Ctrl+Enter（见 `map_windows_key`），
            // 映射到 `Newline`：正在攒粘贴 ⇒ 并入这段文本（当 '\n'）；
            // 否则就是用户真按了 ctrl+j ⇒ 直接插入换行（ref keybindings.ts:143）。
            pi_tui::TuiEvent::Newline => {
                // `Ctrl+Enter`（ConPTY 对 LF 的编码）＝真正的换行
                self.burst.on_enter(true, now_ms);
            }
            pi_tui::TuiEvent::Enter => {
                // 普通 Enter：先当 CR 待定，紧跟 LF 时配对成一个换行
                self.burst.on_enter(false, now_ms);
            }
            // 无括号标记的键流粘贴里，tab 是正文的一部分：攒批中当字符收下，
            // 空闲时才是编辑器里的 Tab（补全）。
            pi_tui::TuiEvent::Tab if self.burst.is_pending() => {
                if let Some(previous) = self.burst.on_char('\t', now_ms) {
                    emitted.extend(previous);
                }
            }
            other => {
                emitted.extend(self.burst.take_all());
                if self.filter.take_pending_escape() {
                    emitted.push(pi_tui::TuiEvent::Escape);
                }
                emitted.push(other);
            }
        }
        emitted
    }

    /// 终端直接给出的整段粘贴（crossterm `Event::Paste`）。
    pub fn on_paste(&mut self, text: String) -> Vec<pi_tui::TuiEvent> {
        let mut emitted = self.burst.take_all();
        if self.filter.take_pending_escape() {
            emitted.push(pi_tui::TuiEvent::Escape);
        }
        emitted.push(pi_tui::TuiEvent::Paste(text));
        emitted
    }

    /// 定时 tick（10 ms 粒度）：让挂起的回车与暂扣的 Esc 到期。
    pub fn tick(&mut self, now_ms: u64) -> Vec<pi_tui::TuiEvent> {
        let mut emitted: Vec<pi_tui::TuiEvent> = Vec::new();
        if let Some(events) = self.burst.tick(now_ms) {
            emitted.extend(events);
        }
        if self.filter.take_pending_escape() {
            emitted.push(pi_tui::TuiEvent::Escape);
        }
        if let Some(crate::bracket_paste::BracketOut::EscReleased) = self.bracket.flush(now_ms) {
            emitted.push(pi_tui::TuiEvent::Escape);
        }
        emitted
    }
}

#[cfg(windows)]
fn spawn_crossterm_input_thread(tx: std::sync::mpsc::Sender<TuiEvent>) {
    use crossterm::event::{self, Event};

    std::thread::spawn(move || {
        let mut machine = WindowsInput::default();
        let started = std::time::Instant::now();
        let now_ms = || started.elapsed().as_millis() as u64;
        loop {
            // 10 ms 粒度：既要及时冲掉粘贴突发（12 ms 窗口），也要给挂起的回车到期
            let ready = match event::poll(Duration::from_millis(10)) {
                Ok(ready) => ready,
                Err(_) => return,
            };
            if !ready {
                if machine
                    .tick(now_ms())
                    .into_iter()
                    .any(|event| tx.send(event).is_err())
                {
                    return;
                }
                continue;
            }
            let event = match event::read() {
                Ok(event) => event,
                Err(_) => return,
            };
            // 诊断开关：`PI_TUI_EVENT_DUMP=<path>` 把每个 crossterm 事件（含时间戳）
            // 追加到文件，用于定位真机上的粘贴/输入法异常。
            if let Some(path) = std::env::var_os("PI_TUI_EVENT_DUMP") {
                use std::io::Write as _;
                if let Ok(mut file) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                {
                    let _ = writeln!(file, "{:>6}ms  {event:?}", started.elapsed().as_millis());
                }
            }
            let emitted = match event {
                Event::Key(key) => {
                    if key.kind == crossterm::event::KeyEventKind::Press
                        && key.code == crossterm::event::KeyCode::Esc
                    {
                        crate::ext_tools::forward_terminal_input("\u{1b}".to_string());
                    }
                    machine.on_key(key, now_ms())
                }
                Event::Paste(text) => machine.on_paste(text),
                _other => Vec::new(),
            };
            if emitted.into_iter().any(|event| tx.send(event).is_err()) {
                return;
            }
        }
    });
}

#[cfg(not(windows))]
/// OSC 11 的背景色应答如何转换成主题名（ref `theme.ts:693-706`）。
#[cfg(not(windows))]
#[derive(Debug, Clone)]
enum AutoTheme {
    /// `theme` 写成 `"<light>/<dark>"`：按亮度二选一。
    Pair(String, String),
    /// `theme` 未设置：按亮度直接给出 `"light"`/`"dark"`。
    Detect,
}

#[cfg(not(windows))]
impl AutoTheme {
    /// 由背景色选出主题名。
    fn pick(&self, rgb: pi_tui::osc11::Rgb) -> String {
        let is_light = crate::settings::theme_for_rgb(rgb.r, rgb.g, rgb.b) == "light";
        match self {
            Self::Pair(light, dark) => {
                if is_light {
                    light.clone()
                } else {
                    dark.clone()
                }
            }
            Self::Detect => if is_light { "light" } else { "dark" }.to_string(),
        }
    }
}

/// Unix 的原始字节输入线程（R3）。
///
/// **只在非 Windows 编译**：内部用 `AutoTheme`（OSC 11 背景色）与
/// `forward_event`/`forward_sequence`，两者都是 Unix 专属；Windows 走
/// [`spawn_crossterm_input_thread`]（见 `tui.rs` 里的调用点注释）。
#[cfg(not(windows))]
fn spawn_r3_input_thread(
    tx: std::sync::mpsc::Sender<TuiEvent>,
    keymap: std::sync::Arc<std::sync::Mutex<pi_tui::keybindings::Keymap>>,
    auto_theme: Option<AutoTheme>,
) {
    use pi_tui::input::InputState;
    use std::io::Read;

    std::thread::spawn(move || {
        let (byte_tx, byte_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin();
            let mut buf = [0u8; 4096];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => {
                        crate::ext_tools::forward_terminal_input(
                            String::from_utf8_lossy(&buf[..n]).into_owned(),
                        );
                        if byte_tx.send(buf[..n].to_vec()).is_err() {
                            // 主循环已结束：继续**读并丢弃**最多 200 ms，把终端对我们启动查询的
                            // 应答（kitty `\x1b[?...u`、DA1 `\x1b[...c`）读走。
                            // 否则它们留在 tty 输入队列里，退出后被 shell 当命令执行
                            // （真机表现为 `bash: 1:3ua7: 未找到命令`）。
                            // 真机复验反馈：退出后仍偶发 `bash: 1:3u… 未找到命令`，
                            // 说明终端应答可能在 200 ms 之后才到 ⇒ 放宽到 500 ms（仍有界）。
                            let deadline =
                                std::time::Instant::now() + std::time::Duration::from_millis(500);
                            while std::time::Instant::now() < deadline {
                                match stdin.read(&mut buf) {
                                    Ok(0) | Err(_) => return,
                                    Ok(_discarded) => {}
                                }
                            }
                            return;
                        }
                    }
                }
            }
        });

        let started = std::time::Instant::now();
        let now_ms = || started.elapsed().as_millis() as u64;
        let mut input = InputState::new(false);
        // P7-6ae/S4：协商层（kitty/DA1 应答消费）与 OSC 11（配额应答消费）串在 input.rs 之后。
        let mut negotiate = pi_tui::term_negotiate::NegotiateState::new();
        // 启动序列里已经发过一次 OSC 11 查询（见 `startup_bytes`），这里登记对应配额，
        // 否则那条应答会被当成普通按键插进编辑器（真机表现为编辑框里多出 `]11;rgb:…`）。
        let mut osc11 = pi_tui::osc11::Osc11State::new();
        let _ = osc11.query_background();
        let mut wake: Option<u64> = None;

        loop {
            let timeout = match wake {
                Some(at) => {
                    let now = now_ms();
                    std::time::Duration::from_millis(at.saturating_sub(now))
                }
                None => std::time::Duration::from_millis(200),
            };
            let chunk = match byte_rx.recv_timeout(timeout) {
                Ok(chunk) => chunk,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    // 计时器到期：把残留缓冲交出来
                    for event in input.flush() {
                        if !forward_event(
                            event,
                            &mut negotiate,
                            &mut osc11,
                            &tx,
                            &keymap,
                            auto_theme.as_ref(),
                        ) {
                            return;
                        }
                    }
                    // 协商层的 150 ms 前缀兜底（仅超时可达，保留）
                    for action in negotiate.on_timeout() {
                        if let pi_tui::term_negotiate::Action::Forward(seq) = action {
                            if !forward_sequence(
                                &seq,
                                &mut negotiate,
                                &mut osc11,
                                &tx,
                                &keymap,
                                auto_theme.as_ref(),
                            ) {
                                return;
                            }
                        }
                    }
                    wake = None;
                    continue;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            };
            let (events, next) = input.process(&chunk, now_ms());
            for event in events {
                if !forward_event(
                    event,
                    &mut negotiate,
                    &mut osc11,
                    &tx,
                    &keymap,
                    auto_theme.as_ref(),
                ) {
                    return;
                }
            }
            wake = next;
        }
    });
}

/// `/export <path.jsonl>`：把**当前分支路径**导出成 JSONL
/// （ref `session-export.ts:32-45` 的 `exportSessionToJsonl` +
/// `serializeSessionBranch`：会话头 + 该分支的全部条目，**不是**整份文件）。
///
/// 目标目录不存在时逐级创建（ref `:41-42`）。
fn export_branch_to_jsonl(
    source: &std::path::Path,
    target: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    let file =
        pi_core::session_io::SessionFile::read(source).map_err(|error| format!("{error}"))?;
    let entries: Vec<serde_json::Value> = file
        .entries
        .iter()
        .map(|entry| serde_json::to_value(entry).unwrap_or(serde_json::Value::Null))
        .collect();
    // 叶子：**会话链上记录的当前叶子**（`/tree`、`/resume` 会移动它），
    // 只有拿不到时才回退到"文件里最后一条有 id 的条目"。
    //
    // 用最后一条会导出错的支：文件里的最后一条可能属于**被离开的旧分支**
    // （实测：会话里有 `u1→a1` 主线与一条更晚写入的 `o1` 旧分支，导出只能拿到 `o1`）。
    let leaf = crate::ext_tools::session_chain()
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .or_else(|| {
            entries
                .iter()
                .rev()
                .find_map(|entry| entry.get("id")?.as_str().map(str::to_string))
        });
    let path = crate::rpc_session::branch_path(&entries, leaf.as_deref());
    if path.is_empty() {
        return Err("nothing to export".to_string());
    }
    // 会话头取自源文件（保序：直接用原始行）。
    let header_line = std::fs::read_to_string(source)
        .map_err(|error| error.to_string())?
        .lines()
        .find(|line| line.trim_start().starts_with('{'))
        .map(str::to_string)
        .unwrap_or_default();
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
    }
    let mut text = header_line;
    for item in &path {
        text.push('\n');
        text.push_str(&item.to_string());
    }
    std::fs::write(target, text).map_err(|error| error.to_string())?;
    Ok(target.to_path_buf())
}

/// `/export` 的 **HTML 分支**：把当前分支渲染成**单文件、内嵌样式**的 HTML。
///
/// **与上游的差异（有意）**：ref `core/export-html/` 是一套带侧栏/搜索/过滤器的
/// 交互式页面（含约 300KB 模板与 vendor JS）。本实现不内嵌上游资源
/// （README 承诺不分发上游源码），只做**静态可读**的单页：
/// 消息按角色分段、工具块折叠成摘要行、深色主题、无脚本、无外部依赖。
/// `target` 为空路径时用默认文件名 `pi-session-<源文件 basename>.html`（当前目录）。
pub fn export_branch_to_html(
    source: &std::path::Path,
    target: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    let html = render_branch_html(source)?;
    let path = if target.as_os_str().is_empty() {
        let stem = source
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("session");
        std::path::PathBuf::from(format!("pi-session-{stem}.html"))
    } else {
        target.to_path_buf()
    };
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
    }
    std::fs::write(&path, html).map_err(|error| error.to_string())?;
    Ok(path)
}

/// HTML 转义（只处理五个实体，正文里出现的标签不会被当结构解析）。
fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// 把当前分支渲染成完整 HTML 文档。
fn render_branch_html(source: &std::path::Path) -> Result<String, String> {
    let file =
        pi_core::session_io::SessionFile::read(source).map_err(|error| format!("{error}"))?;
    let entries: Vec<serde_json::Value> = file
        .entries
        .iter()
        .map(|entry| serde_json::to_value(entry).unwrap_or(serde_json::Value::Null))
        .collect();
    // 叶子取**文件里最后一条有 id 的条目**。
    //
    // 不用 `session_chain`：那个共享叶子在 assistant 落盘后未必立刻更新，
    // 实测 `/export` 紧跟一轮回复时它可能仍停在 user ⇒ 导出的分支少最后一条
    // assistant（HTML 里只剩用户那句）。ref 的 `exportToHtml` 读的是会话层的
    // 当前投影，等效于"文件末尾"。
    let leaf = entries
        .iter()
        .rev()
        .find_map(|entry| entry.get("id")?.as_str().map(str::to_string));
    let path = crate::rpc_session::branch_path(&entries, leaf.as_deref());
    if path.is_empty() {
        return Err("nothing to export".to_string());
    }

    let mut body = String::new();
    for entry in &path {
        let Some(message) = entry.get("message") else {
            continue;
        };
        let role = message
            .get("role")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        // 只渲染 user / assistant 的文本块；工具结果按 ref 的摘要行折叠。
        let mut text = String::new();
        match message.get("content") {
            Some(serde_json::Value::String(raw)) => text.push_str(raw),
            Some(serde_json::Value::Array(blocks)) => {
                for block in blocks {
                    match block.get("type").and_then(serde_json::Value::as_str) {
                        Some("text") => {
                            if let Some(raw) = block.get("text").and_then(serde_json::Value::as_str)
                            {
                                text.push_str(raw);
                            }
                        }
                        Some("toolCall") => {
                            let name = block
                                .get("name")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("tool");
                            text.push_str(&format!("\n[tool] {name}\n"));
                        }
                        Some(other) => {
                            text.push_str(&format!("[{other}]"));
                        }
                        None => {}
                    }
                }
            }
            Some(serde_json::Value::Null) | None => {}
            Some(other) => text.push_str(&other.to_string()),
        }
        if text.trim().is_empty() {
            continue;
        }
        body.push_str(&format!(
            "<section class=\"msg {role}\">\n<div class=\"role\">{role}</div>\n<pre>{}</pre>\n</section>\n",
            html_escape(&text)
        ));
    }

    Ok(format!(
        "<!DOCTYPE html>\n<html lang=\"zh\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>pi session export</title>\n<style>{}</style>\n</head>\n<body>\n<main>\n{body}</main>\n</body>\n</html>\n",
        HTML_EXPORT_CSS
    ))
}

/// 内嵌样式：深色、等宽正文、按角色区分左侧色条。无外部依赖。
const HTML_EXPORT_CSS: &str = "\
:root{color-scheme:dark}\
body{margin:0;background:#1b1b1f;color:#e6e6e6;font:14px/1.6 ui-monospace,SFMono-Regular,Menlo,monospace}\
main{max-width:960px;margin:0 auto;padding:24px}\
.msg{border-left:3px solid #444;margin:0 0 16px;padding:4px 0 4px 12px}\
.msg.user{border-color:#4a7fd4}.msg.assistant{border-color:#4aa96c}\
.role{font-size:11px;text-transform:uppercase;letter-spacing:.08em;color:#8a8a8a;margin-bottom:4px}\
pre{margin:0;white-space:pre-wrap;word-break:break-word;font:inherit}\
";

/// `/import`：把外部 JSONL 复制进会话目录并**替换**当前会话文件的内容
/// （ref `interactive-mode.ts:5591-5640` 的 `importFromJsonl`）。
///
/// 语义：
/// 1. 校验源文件存在且可解析为会话（首行必须是 `type: "session"`）；
/// 2. 写进 `session_dir`（新文件名沿用 `<stamp>_<uuidv7>.jsonl`，与 ref 一致，
///    避免覆盖既有会话）；
/// 3. 返回新会话路径，调用方据此切换 writer 与屏幕。
///
/// `_current` 参数保留原会话路径（ref 用它补 `parentSession` 字段）。
fn import_session_into(
    source: &std::path::Path,
    session_dir: &std::path::Path,
    current: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    let text = std::fs::read_to_string(source)
        .map_err(|error| format!("Failed to import session: {error}"))?;
    // 首行必须是会话头（ref `session-manager.ts` 的 import 同样以此判定是不是会话文件）。
    let header_ok = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .and_then(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .and_then(|value| {
            value
                .get("type")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .as_deref()
        == Some("session");
    if !header_ok {
        return Err("not a session file".to_string());
    }
    let new_id = uuid::Uuid::now_v7().to_string();
    let stamp = pi_core::timefmt::now_unix_millis();
    let target = session_dir.join(format!("{stamp}_{new_id}.jsonl"));
    // 内容原样复制（ref 也是"导入后会话文件即所给内容"），只在缺 `parentSession` 时补一行注释不动内容。
    let _ = current;
    std::fs::write(&target, text).map_err(|error| format!("Failed to import session: {error}"))?;
    Ok(target)
}

/// 列出可分叉的用户消息（ref `interactive-mode.ts:5342` 的
/// `session.getUserMessagesForForking()`）。
///
/// 只收 `type == "message"` 且 `role == "user"` 的条目，按**文件顺序**
/// （= 时间顺序）；正文取 `content` 里的文本块。
fn fork_rows_of(path: &std::path::Path) -> Vec<crate::settings_selector::ForkRow> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("type").and_then(serde_json::Value::as_str) != Some("message") {
            continue;
        }
        let Some(message) = value.get("message") else {
            continue;
        };
        if message.get("role").and_then(serde_json::Value::as_str) != Some("user") {
            continue;
        }
        let Some(id) = value.get("id").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let body = match message.get("content") {
            Some(serde_json::Value::String(text)) => text.clone(),
            Some(serde_json::Value::Array(blocks)) => blocks
                .iter()
                .filter(|block| {
                    block.get("type").and_then(serde_json::Value::as_str) == Some("text")
                })
                .map(|block| {
                    block
                        .get("text")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string()
                })
                .collect::<Vec<_>>()
                .join(" "),
            _other => String::new(),
        };
        rows.push(crate::settings_selector::ForkRow {
            id: id.to_string(),
            text: body,
        });
    }
    rows
}

/// 把**最后一条助手消息**复制到剪贴板（ref `interactive-mode.ts:6377-6407`）。
///
/// `/copy`（`:3126-3129`）与 `ctrl+x`（`app.message.copy`）是**同一段语义**，
/// 抽成一个函数而不是写两份：成功 `Copied last agent message to clipboard`、
/// 无消息 `Error: No agent messages to copy yet.`（ref 走 `showError`，带前缀）。
fn copy_last_assistant_message(state: &mut TuiState) {
    let last = state.transcript.iter().rev().find_map(|item| match item {
        pi_tui::TranscriptItem::Assistant(text) => Some(text.clone()),
        pi_tui::TranscriptItem::User(_)
        | pi_tui::TranscriptItem::SkillInvocation { .. }
        | pi_tui::TranscriptItem::Thinking { .. }
        | pi_tui::TranscriptItem::Notice(_)
        | pi_tui::TranscriptItem::Warning(_)
        | pi_tui::TranscriptItem::Status(_)
        | pi_tui::TranscriptItem::BranchSummary { .. }
        | pi_tui::TranscriptItem::CompactionSummary { .. }
        | pi_tui::TranscriptItem::ToolCall { .. }
        | pi_tui::TranscriptItem::Image { .. }
        | pi_tui::TranscriptItem::BashExecution { .. } => None,
    });
    match last {
        Some(text) => {
            // 剪贴板策略见 `crate::clipboard`（平台命令 → OSC 52 → 报错），
            // 与 ref `utils/clipboard.ts:74-140` 一致。
            match crate::clipboard::write_to_clipboard(&text) {
                Ok(()) => {
                    let _ = apply(
                        state,
                        TuiEvent::Status("Copied last agent message to clipboard".to_string()),
                    );
                }
                Err(error) => {
                    let _ = apply(state, TuiEvent::Status(error));
                }
            }
        }
        None => {
            let _ = apply(
                state,
                // ref `interactive-mode.ts:6392` 走 `showError`（`:4463-4467`）：
                // 文案带 `Error: ` 前缀、用 error 色（不是 dim 的状态行）。
                // 复用 `ExtensionNotice{kind:"error"}` 这条既有路径，它已经按 ref 加了前缀。
                TuiEvent::ExtensionNotice {
                    message: "No agent messages to copy yet.".to_string(),
                    kind: Some("error".to_string()),
                },
            );
        }
    }
}

/// 已识别但尚未移植的内置命令：**必须给出可见提示**。
///
/// F60/3：`TuiAction::Command` 的分派表曾经只覆盖 11 条，其余 12 条落到
/// `other => { let _ = other; }` —— 回车后屏幕一个字节都不变，用户只能认为程序卡死
/// （与 `/todo` 冻结、`/compact` 无反应是同一类"无响应"）。
///
/// 现在每条未实现命令都有自己的分支并调用本函数：行为不变（不执行任何动作），
/// 但屏幕上会出现一行明确提示。`t_f60_builtin_dispatch` 把"每条 ref 命令都有分支"
/// 钉成契约，新增命令忘了加分支会直接红。
fn push_unimplemented(state: &mut TuiState, name: &str) {
    let _ = apply(
        state,
        TuiEvent::Status(format!("Command /{name} is not implemented yet.")),
    );
}

/// 把一个 `InputEvent` 依次过协商层与 OSC 11，再映射成 `TuiEvent`。
///
/// 返回 `false` 表示主循环已退出（通道断开）。
/// 仅 Unix 输入线程使用（Windows 走 crossterm 事件路径），因此在 Windows 目标上不编译。
#[cfg(not(windows))]
fn forward_event(
    event: pi_tui::input::InputEvent,
    negotiate: &mut pi_tui::term_negotiate::NegotiateState,
    osc11: &mut pi_tui::osc11::Osc11State,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    keymap: &std::sync::Arc<std::sync::Mutex<pi_tui::keybindings::Keymap>>,
    auto_theme: Option<&AutoTheme>,
) -> bool {
    use pi_tui::input::InputEvent;
    match event {
        InputEvent::Paste(content) => tx.send(TuiEvent::Paste(content)).is_ok(),
        InputEvent::Data(seq) => forward_sequence(&seq, negotiate, osc11, tx, keymap, auto_theme),
    }
}

/// 单个序列：协商层 ⇒（未消费时）OSC 11 ⇒（未消费时）键名映射。
/// 仅 Unix 输入线程使用（同上）。
#[cfg(not(windows))]
fn forward_sequence(
    seq: &str,
    negotiate: &mut pi_tui::term_negotiate::NegotiateState,
    osc11: &mut pi_tui::osc11::Osc11State,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    keymap: &std::sync::Arc<std::sync::Mutex<pi_tui::keybindings::Keymap>>,
    auto_theme: Option<&AutoTheme>,
) -> bool {
    // ref `tui.ts:1073-1076`：**release 事件一律丢弃**（除非组件显式 `wantsKeyRelease`，编辑器不 opt-in）。
    // 真实终端（如 Alacritty）在 kitty 协议下会给每个键发 press+release，不过滤就会**每键触发两次**
    // —— 这正是真机上 "/" 变 "//"、任意字符重复、Ctrl+J 双换行的根因。
    if pi_tui::input::is_release(seq) {
        return true;
    }
    use pi_tui::osc11::Osc11Outcome;
    use pi_tui::term_negotiate::Action;

    // 终端上报单元格像素尺寸（`CSI 16 t` 的应答 `ESC [ 6 ; h ; w t`）：
    // 只影响图片排版，更新后重绘（ref `tui.ts:1120-1138`）。
    if let Some(dimensions) = pi_tui::image::parse_cell_size_report(seq) {
        pi_tui::image::set_cell_dimensions(dimensions);
        return tx.send(TuiEvent::Invalidate).is_ok();
    }
    // SGR 鼠标（fullscreen 选择/滚轮）：`ESC [ < b ; x ; y M|m`。
    // 必须在键名映射**之前**拦下——否则会被当成普通字符/无映射而丢弃。
    if let Some((kind, x, y)) = pi_tui::alt_screen::parse_sgr_mouse(seq) {
        return tx.send(TuiEvent::Mouse { kind, x, y }).is_ok();
    }

    let (actions, _wake) = negotiate.on_sequence(seq, 0);
    if negotiate.kitty_active() {
        KITTY_ACTIVE.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    for action in actions {
        match action {
            Action::Consume => return true, // 协商应答被消费，不产生键事件
            Action::Write(bytes) => {
                if bytes == pi_tui::term_negotiate::MODIFY_OTHER_KEYS_ON {
                    MODIFY_OTHER_KEYS_ACTIVE.store(true, std::sync::atomic::Ordering::SeqCst);
                } else if bytes == pi_tui::term_negotiate::MODIFY_OTHER_KEYS_OFF {
                    MODIFY_OTHER_KEYS_ACTIVE.store(false, std::sync::atomic::Ordering::SeqCst);
                }
                let mut out = std::io::stdout();
                let _ = std::io::Write::write_all(&mut out, bytes.as_bytes());
                let _ = std::io::Write::flush(&mut out);
            }
            Action::Forward(seq) => {
                // 协商层放行的序列仍要过 OSC 11
                if let Osc11Outcome::Consumed(rgb) = osc11.on_sequence(&seq) {
                    // 收到终端背景色：`theme` 是 auto 形式时据此二选一
                    // （ref `theme-controller.ts:60-66` → `getThemeForRgbColor`）。
                    // 只处理**第一次**（配额在启动时登记，正常也只有一条应答）；
                    // 之后再把 `auto_theme` 丢掉，避免重绘循环。
                    if let (Some(kind), Some(rgb)) = (auto_theme, rgb) {
                        if tx.send(TuiEvent::ThemeName(kind.pick(rgb))).is_err() {
                            return false;
                        }
                    }
                    return true;
                }
                // DSR 996/997：形状匹配即消费（无配额），`tui.ts:1010`/`:1108-1118`
                if pi_tui::dsr996::on_sequence(&seq).is_some() {
                    return true;
                }
                let mapped = keymap
                    .lock()
                    .ok()
                    .and_then(|guard| map_key_sequence_with(&guard, &seq));
                if let Some(mapped) = mapped {
                    return tx.send(mapped).is_ok();
                }
                return true;
            }
        }
    }
    true
}

/// 动作 → 该动作**默认键**里的第一个键名（用来把"用户改后的键"反向解析成 `TuiEvent`）。
///
/// 为什么要这层间接：`TuiEvent` 是**语义**事件（`CtrlP` = "切下一个模型"），
/// 而按键是物理的（`ctrl+n`）。用户把 `app.model.cycleForward` 改成 `ctrl+n` 后，
/// 按 `ctrl+n` 必须产生 `CtrlP`（而不是 `CtrlN`）。这里用"该动作默认键 → 事件"
/// 查一次 `map_key_sequence`，拿到的就是那个语义事件。
fn action_event(action: &str) -> Option<TuiEvent> {
    // **按动作名映射**，不能用"动作的第一个默认键"反推：用户把动作改到别的键时，
    // 旧实现会继续发第一个默认键对应的事件（例如 `app.model.select` 改到 ctrl+m
    // 仍发 CtrlL、`app.session.new` 无默认键则完全失效）。
    Some(match action {
        "tui.editor.cursorUp" => TuiEvent::HistoryPrev,
        "tui.editor.cursorDown" => TuiEvent::HistoryNext,
        "tui.editor.cursorLeft" => TuiEvent::CursorLeft,
        "tui.editor.cursorRight" => TuiEvent::CursorRight,
        "tui.editor.cursorWordLeft" => TuiEvent::CursorWordLeft,
        "tui.editor.cursorWordRight" => TuiEvent::CursorWordRight,
        "tui.editor.cursorLineStart" => TuiEvent::LineStart,
        "tui.editor.cursorLineEnd" => TuiEvent::LineEnd,
        "tui.editor.pageUp" => TuiEvent::PageUp,
        "tui.editor.pageDown" => TuiEvent::PageDown,
        "tui.editor.deleteCharBackward" => TuiEvent::Backspace,
        "tui.editor.deleteCharForward" => TuiEvent::Delete,
        "tui.editor.deleteWordBackward" => TuiEvent::DeleteWordBackward,
        "tui.editor.deleteWordForward" => TuiEvent::DeleteWordForward,
        "tui.editor.undo" => TuiEvent::Undo,
        "tui.editor.yank" => TuiEvent::Yank,
        "tui.editor.yankPop" => TuiEvent::YankPop,
        "tui.editor.deleteToLineStart" => TuiEvent::DeleteToLineStart,
        "tui.editor.deleteToLineEnd" => TuiEvent::DeleteToLineEnd,
        "tui.editor.historyPrevious" => TuiEvent::HistoryPrev,
        "tui.editor.historyNext" => TuiEvent::HistoryNext,
        "tui.input.newLine" => TuiEvent::Newline,
        "tui.input.submit" => TuiEvent::Enter,
        "tui.input.tab" => TuiEvent::Tab,
        "tui.input.copy" => TuiEvent::CtrlX,
        "tui.select.up" => TuiEvent::HistoryPrev,
        "tui.select.down" => TuiEvent::HistoryNext,
        "tui.select.pageUp" => TuiEvent::PageUp,
        "tui.select.pageDown" => TuiEvent::PageDown,
        "tui.select.confirm" => TuiEvent::Enter,
        "tui.select.cancel" => TuiEvent::Escape,
        "app.interrupt" => TuiEvent::Escape,
        "app.clear" => TuiEvent::Clear,
        "app.exit" => TuiEvent::CtrlD,
        "app.suspend" => TuiEvent::CtrlZ,
        "app.thinking.cycle" => TuiEvent::BackTab,
        "app.thinking.save" => TuiEvent::CtrlS,
        "app.model.cycleForward" => TuiEvent::CtrlP,
        "app.model.cycleBackward" => TuiEvent::CtrlShiftP,
        "app.model.select" => TuiEvent::CtrlL,
        "app.tools.expand" => TuiEvent::CtrlO,
        "app.thinking.toggle" => TuiEvent::CtrlT,
        "app.message.copy" => TuiEvent::CtrlX,
        "tui.altScreen.lineUp" => TuiEvent::AltScroll {
            kind: pi_tui::AltScrollKind::LineUp,
        },
        "tui.altScreen.lineDown" => TuiEvent::AltScroll {
            kind: pi_tui::AltScrollKind::LineDown,
        },
        "tui.altScreen.halfPageUp" => TuiEvent::AltScroll {
            kind: pi_tui::AltScrollKind::HalfPageUp,
        },
        "tui.altScreen.halfPageDown" => TuiEvent::AltScroll {
            kind: pi_tui::AltScrollKind::HalfPageDown,
        },
        "tui.altScreen.pageUp" => TuiEvent::AltScroll {
            kind: pi_tui::AltScrollKind::PageUp,
        },
        "tui.altScreen.pageDown" => TuiEvent::AltScroll {
            kind: pi_tui::AltScrollKind::PageDown,
        },
        "tui.altScreen.top" => TuiEvent::AltScroll {
            kind: pi_tui::AltScrollKind::Top,
        },
        "tui.altScreen.bottom" => TuiEvent::AltScroll {
            kind: pi_tui::AltScrollKind::Bottom,
        },
        "tui.altScreen.previousPrompt" => TuiEvent::AltScroll {
            kind: pi_tui::AltScrollKind::PreviousPrompt,
        },
        "tui.altScreen.nextPrompt" => TuiEvent::AltScroll {
            kind: pi_tui::AltScrollKind::NextPrompt,
        },
        "tui.altScreen.search" => TuiEvent::AltScroll {
            kind: pi_tui::AltScrollKind::Search,
        },
        "tui.altScreen.searchNext" => TuiEvent::AltScroll {
            kind: pi_tui::AltScrollKind::SearchNext,
        },
        "tui.altScreen.searchPrevious" => TuiEvent::AltScroll {
            kind: pi_tui::AltScrollKind::SearchPrevious,
        },
        "tui.altScreen.searchClose" => TuiEvent::AltScroll {
            kind: pi_tui::AltScrollKind::SearchClose,
        },
        "tui.editor.jumpForward" => TuiEvent::JumpForward,
        "tui.editor.jumpBackward" => TuiEvent::JumpBackward,
        "app.editor.external" => TuiEvent::ExternalEditor,
        "app.message.followUp" => TuiEvent::FollowUp,
        "app.message.dequeue" => TuiEvent::Dequeue,
        "app.clipboard.pasteImage" => TuiEvent::PasteImage,
        "app.session.toggleNamedFilter" => TuiEvent::CtrlN,
        "app.session.togglePath" => TuiEvent::CtrlP,
        "app.session.toggleSort" => TuiEvent::CtrlS,
        "app.session.rename" => TuiEvent::CtrlR,
        "app.session.delete" => TuiEvent::CtrlD,
        "app.session.deleteNoninvasive" => TuiEvent::CtrlBackspace,
        "app.tree.foldOrUp" => TuiEvent::CtrlLeft,
        "app.tree.unfoldOrDown" => TuiEvent::CtrlRight,
        "app.tree.filter.default" => TuiEvent::CtrlD,
        "app.tree.filter.noTools" => TuiEvent::CtrlT,
        "app.tree.filter.userOnly" => TuiEvent::DeleteToLineStart,
        "app.tree.filter.labeledOnly" => TuiEvent::CtrlL,
        "app.tree.filter.all" => TuiEvent::LineStart,
        "app.tree.filter.cycleForward" => TuiEvent::CtrlO,
        "app.tree.filter.cycleBackward" => TuiEvent::CtrlShiftO,
        _other => return None,
    })
}
/// 按键序列 → `TuiEvent`，**应用用户 keybindings.json 的覆盖**。
///
/// 默认情形（没有任何覆盖）与 [`map_key_sequence`] 逐字节相同：先算出按键名，
/// 若该键名被用户**新增**给某动作，则产生该动作的语义事件；否则走原映射。
///
/// 为什么"只看用户新增的键"：用户把动作的键**改走**之后，旧键不应继续触发该动作
/// （ref 的 `keysById` 是"用户值整体替换默认值"，旧键真的失效）。因此这里：
/// 1. 先按用户表查"这个键名属于哪个动作"；
/// 2. 找到 ⇒ 用该动作的语义事件（若该动作语义与其他动作冲突，用户表本身就是冲突，
///    由 `conflicts()` 报告）；
/// 3. 找不到 ⇒ 走原映射（默认键仍在，除非它被用户从该动作里删掉）。
fn map_key_sequence_with(keymap: &pi_tui::keybindings::Keymap, seq: &str) -> Option<TuiEvent> {
    let key = pi_tui::input::parse_key(seq, false);
    let name = key.as_deref().unwrap_or(seq);
    // **fullscreen 先消费 `tui.altScreen.*`**：ref 的 alt-screen 输入监听器在这些键上
    // 返回 `consume: true`（`tui-alt-screen.ts:722-760`），所以 `home`/`end`/`pageUp`/
    // `pageDown` 在 fullscreen 里**不**进编辑器。用户改键同样生效（读生效表）。
    if crate::ext_tools::is_fullscreen() {
        const ACTIONS: [&str; 14] = [
            "tui.altScreen.lineUp",
            "tui.altScreen.lineDown",
            "tui.altScreen.halfPageUp",
            "tui.altScreen.halfPageDown",
            "tui.altScreen.pageUp",
            "tui.altScreen.pageDown",
            "tui.altScreen.top",
            "tui.altScreen.bottom",
            "tui.altScreen.previousPrompt",
            "tui.altScreen.nextPrompt",
            "tui.altScreen.search",
            "tui.altScreen.searchNext",
            "tui.altScreen.searchPrevious",
            "tui.altScreen.searchClose",
        ];
        for action in ACTIONS {
            if keymap
                .keys_for(action)
                .iter()
                .any(|candidate| candidate == name)
            {
                if let Some(event) = action_event(action) {
                    return Some(event);
                }
            }
        }
    }
    // 1. 这个键名在生效表里属于哪些动作？
    // **非默认键优先**：一个键可能是动作 A 的默认键、同时被用户显式指派给动作 B；
    // 此时用户意图是 B（ref 的冲突检测会把这种情况报成 conflict，但按键仍应生效）。
    //
    // **面板专用动作**（`app.models.*` / `app.tree.filter.*`）不参与主界面：
    // 它们的键在主界面本来就没有行为，若让它们"认领"按键，把
    // `app.model.cycleForward` 改走之后 `ctrl+p` 仍会因为 `app.models.toggleProvider`
    // 的默认绑定而被映射成 `CtrlP`（实测：改键位等于加别名）。
    let main_screen = |action: &str| {
        // 面板专用动作：/scoped-models、/tree、/resume 等只在对应面板里生效。
        // 它们若参与主界面的键归属，会把用户的改键“吃掉”（例如 ctrl+p 被
        // app.session.togglePath 保留，导致 cycleForward 改走后旧键仍切模型）。
        !action.starts_with("app.models.")
            && !action.starts_with("app.tree.")
            && !action.starts_with("app.session.")
    };
    let mut claimed_by: Option<(&str, bool)> = None;
    for definition in pi_tui::keybindings::DEFINITIONS {
        if !main_screen(definition.action) {
            continue;
        }
        if !keymap
            .keys_for(definition.action)
            .iter()
            .any(|candidate| candidate == name)
        {
            continue;
        }
        let is_default = definition.default_keys.contains(&name);
        if !is_default {
            claimed_by = Some((definition.action, false));
            break;
        }
        claimed_by.get_or_insert((definition.action, true));
    }
    if let Some((action, is_default)) = claimed_by {
        if is_default {
            // 默认键仍在 ⇒ 交给原映射，保证默认行为逐字节不变。
            return map_key_sequence(seq);
        }
        if let Some(event) = action_event(action) {
            return Some(event);
        }
        return map_key_sequence(seq);
    }
    // 2. **没有被任何动作认领**：若这个键名曾是某动作的默认键、而所有曾持有它的
    //    动作现在都不再包含它，则此键应当**失效**——ref 的 `keysById` 是
    //    "用户值整体替换默认值"，旧键真的不再触发该动作。
    //
    //    此前少了这一步：把 `app.model.cycleForward` 改成 `ctrl+n` 后 `ctrl+p`
    //    仍然切模型（实测序列 `["m1","m2","m2"]`），等于"改键位只是加了个别名"。
    //    注意同一默认键可能被多个动作共享（`ctrl+p` 同时是 `app.model.cycleForward`
    //    与 `app.models.toggleProvider`），只要还有任一持有者保留它就不能屏蔽。
    let owners: Vec<&str> = pi_tui::keybindings::DEFINITIONS
        .iter()
        .filter(|definition| definition.default_keys.contains(&name))
        .map(|definition| definition.action)
        // 只在**面板内**生效的动作不参与主界面的键活性判断：
        // `app.models.*`（`/scoped-models` 面板）与 `app.tree.filter.*`（`/tree`）的键
        // 在主界面本来就不该有行为，若让它们维持活性，把 `app.model.cycleForward`
        // 改走后 `ctrl+p` 仍会切模型（实测：序列 `["m1","m2"]`），与 ref 的
        // `defaultEditor.onAction("app.model.cycleForward", …)` 语义不符
        // （ref 按**动作名**注册，动作改键后旧键真的不再触发它）。
        .filter(|action| main_screen(action))
        .collect();
    if !owners.is_empty()
        && owners.iter().all(|action| {
            !keymap
                .keys_for(action)
                .iter()
                .any(|candidate| candidate == name)
        })
    {
        return None;
    }
    map_key_sequence(seq)
}

/// 键名/序列 → `TuiEvent`（P7-6ab S1.4 的映射表）。
///
/// **未绑定的键按 ref 语义忽略**（`f1..f12`、`insert`、`shift+方向` 等 ref 无默认绑定）。
#[must_use]
pub fn map_key_sequence(seq: &str) -> Option<TuiEvent> {
    // P7-6af/C：`input.rs::parse_key` 已按 `keys.ts:1283-1291` 修正（`\r`/`\t`/`\x7f`/`\x1b[Z` 等），
    // 这里不再需要前置映射。
    // P7-6af/C 后续：ref 里 `\n` **同时**匹配 `ctrl+j`（`tui.input.newLine`）与 `enter`
    // （实测 `matchesKey("\n","ctrl+j") = true`、`matchesKey("\n","enter") = true`），
    // 编辑器按绑定顺序先命中 newLine ⇒ `\n` 是**换行**而不是提交（T09 的 golden 即为两行）。
    if seq == "\n" {
        return Some(TuiEvent::Newline);
    }
    // xterm 的 `ctrl+-` 是 0x1f，`parse_key` 只把它当普通控制字符。
    if seq == "\u{1f}" {
        return Some(TuiEvent::Undo);
    }
    // ref 的两张表要分开看：`keys.ts:373-374` 的 legacy 表（键位匹配用，含
    // `[1~`/`[7~`/`[4~`/`[8~`）与 `parseKey` 的序列表（不含这四个）。tmux 的本机
    // （xterm）Home/End 发的正是 `[1~`/`[4~`（`od -c` 取证），TS 键位层认它们，
    // 所以这里在**键位层**补上；`parse_key` 保持与 oracle 一致（返回 None）。
    match seq {
        "\u{1b}[1~" | "\u{1b}[7~" => return Some(TuiEvent::LineStart),
        "\u{1b}[4~" | "\u{1b}[8~" => return Some(TuiEvent::LineEnd),
        _other => {}
    }
    let key = pi_tui::input::parse_key(seq, false);
    let name = key.as_deref().unwrap_or(seq);
    let mapped = match name {
        "enter" => TuiEvent::Enter,
        "space" => TuiEvent::Char(' '),
        "backspace" => TuiEvent::Backspace,
        "escape" => TuiEvent::Escape,
        "tab" => TuiEvent::Tab,
        // ref `keybindings.ts:100-102`：`app.thinking.cycle` 默认 `shift+tab`。
        "shift+tab" => TuiEvent::BackTab,
        "ctrl+d" => TuiEvent::CtrlD,
        // ref `tree-selector.ts:1080-1085`：`ctrl+o` 是 `/tree` 的过滤循环；主界面是"显示更多"。
        "ctrl+z" => TuiEvent::CtrlZ,
        // ref `core/keybindings.ts:126-129`：`app.editor.external` = `ctrl+g`。
        // 此前**没有映射**（同一按键在 `/tree` 搜索里是"下一个匹配"，主界面应是外部编辑器）。
        "ctrl+g" => TuiEvent::ExternalEditor,
        // ref `tui/src/components/editor.ts:968-974` / `keybindings.ts:106-113`：
        // `jumpForward` = `ctrl+]`、`jumpBackward` = `ctrl+alt+]`。
        "ctrl+]" => TuiEvent::JumpForward,
        "ctrl+alt+]" => TuiEvent::JumpBackward,
        "ctrl+o" => TuiEvent::CtrlO,
        // ref `core/keybindings.ts:210-231`：`/tree` 的直选过滤键（主界面无绑定）。
        "ctrl+t" => TuiEvent::CtrlT,
        // ref `core/keybindings.ts`：`app.model.cycleForward` 默认 `ctrl+p`、`cycleBackward` 默认 `ctrl+n`。
        "ctrl+p" => TuiEvent::CtrlP,
        "ctrl+s" => TuiEvent::CtrlS,
        "ctrl+n" => TuiEvent::CtrlN,
        "ctrl+r" => TuiEvent::CtrlR,
        // ref `core/keybindings.ts:181-184`：`app.session.deleteNoninvasive` = `ctrl+backspace`
        // （kitty 与 modifyOtherKeys 两种编码都解析成这个名字）。
        "ctrl+backspace" => TuiEvent::CtrlBackspace,
        // ref `core/keybindings.ts:141-144`：`app.clipboard.pasteImage` = `ctrl+v`。
        "ctrl+v" => TuiEvent::PasteImage,
        "ctrl+x" => TuiEvent::CtrlX,
        "ctrl+left" => TuiEvent::CtrlLeft,
        "ctrl+right" => TuiEvent::CtrlRight,
        // ref `keybindings.ts:231`：`app.tree.filter.cycleBackward` 默认 `shift+ctrl+o`。
        // ref `core/keybindings.ts:112-115`：`app.model.cycleBackward` 非 Windows 默认
        // `shift+ctrl+p`（Windows 是 `alt+p`）。kitty/modifyOtherKeys 两种编码都到这里。
        "ctrl+shift+p" => TuiEvent::CtrlShiftP,
        "ctrl+shift+o" => TuiEvent::CtrlShiftO,
        "ctrl+l" => TuiEvent::CtrlL,
        "ctrl+c" => TuiEvent::Clear,
        // ref `tui/keybindings.ts`：`cursorLineStart = [home, ctrl+home, ctrl+a]`、`cursorLeft = [left, ctrl+b]` 等
        "ctrl+a" | "home" | "ctrl+home" => TuiEvent::LineStart,
        "ctrl+e" | "end" | "ctrl+end" => TuiEvent::LineEnd,
        "ctrl+k" => TuiEvent::DeleteToLineEnd,
        "ctrl+u" => TuiEvent::DeleteToLineStart,
        // ref `keybindings.ts:124-126` `tui.editor.deleteWordBackward` = ["ctrl+w", "alt+backspace"]
        "ctrl+w" | "alt+backspace" => TuiEvent::DeleteWordBackward,
        // ref `keybindings.ts`：`tui.editor.undo` = ctrl+-（xterm 发 0x1f）。
        "ctrl+-" => TuiEvent::Undo,
        "ctrl+y" => TuiEvent::Yank,
        "alt+y" => TuiEvent::YankPop,
        // ref `keybindings.ts:143` `tui.input.newLine` = ["shift+enter", "ctrl+j"]；
        // 另 ref 的**编辑器**在 `components/editor.ts:889-894` 还直接认 `\x1b\r`（legacy alt+enter）
        // 与"含 ESC 且含 \r 的多字节序列"为换行 —— 由键位 oracle（`fixtures-editkeys.json`）实测确认：
        // `\x1b\r` 会插入换行而非提交。
        // ref `core/keybindings.ts:132-135`：`tui.input.newLine` = ["shift+enter", "ctrl+j"]；
        // `alt+enter` 是 **`app.message.followUp`**（`:136-139`），不是换行。
        "ctrl+j" | "shift+enter" => TuiEvent::Newline,
        "alt+enter" => TuiEvent::FollowUp,
        // ref `:137-139`：`app.message.dequeue` = `alt+up`（非 Windows）。
        "alt+up" => TuiEvent::Dequeue,
        // `app.models.reorderUp` / `reorderDown` 的默认键（ref `keybindings.ts:198-205`）。
        // 主界面没有绑定；`/scoped-models` 面板按面板语义复用（`ReorderUp`/`ReorderDown`）。
        // 此前**完全没有第二个键**：面板里的重排只能靠 `ctrl+left/right`，
        // 而 `alt+↑/↓`（ref 的默认键）落到 `Dequeue`/历史里，面板里等于失效。
        "alt+down" => TuiEvent::ReorderDown,
        "left" | "ctrl+b" => TuiEvent::CursorLeft,
        "right" | "ctrl+f" => TuiEvent::CursorRight,
        // ctrl+left/right 已由前面的 `CtrlLeft`/`CtrlRight` 事件承接（面板里是折叠/翻页，
        // 主编辑器里在 `apply` 中按词移动）；这里只补 alt 形式。
        "alt+left" | "alt+b" => TuiEvent::CursorWordLeft,
        "alt+right" | "alt+f" => TuiEvent::CursorWordRight,
        // ref `deleteWordForward` = alt+d / alt+delete。
        "alt+d" | "alt+delete" => TuiEvent::DeleteWordForward,
        "up" => TuiEvent::HistoryPrev,
        "down" => TuiEvent::HistoryNext,
        // ref `packages/tui/src/keybindings.ts:149/151`：`tui.select.pageUp/pageDown`
        // 的默认键就是 `pageUp`/`pageDown`（`session-selector.ts:621-626` 按整页跳）。
        "pageup" | "pageUp" => TuiEvent::PageUp,
        "pagedown" | "pageDown" => TuiEvent::PageDown,
        "delete" => TuiEvent::Delete,
        other => {
            // ref `editor.ts:983-986`：键位名未命中绑定后，CSI-u / modifyOtherKeys 的 printable 字符
            // 要经 `decodePrintableKey` 插入（Kitty 下 `é`、shift+字母等不再被当作未绑定键名丢弃）。
            let _ = other;
            if let Some(text) = pi_tui::input::decode_printable_key(seq) {
                if let Some(ch) = text.chars().next() {
                    return Some(TuiEvent::Char(ch));
                }
            }
            let mut chars = name.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                TuiEvent::Char(ch)
            } else {
                return None;
            }
        }
    };
    Some(mapped)
}

#[cfg(test)]
mod p76ae_tests {
    use super::{map_key_sequence, TuiEvent};

    /// S3：映射表（表驱动，覆盖 P7-6ab S1.4 全部条目）。
    #[test]
    fn key_sequence_mapping_table() {
        let cases: &[(&str, Option<TuiEvent>)] = &[
            ("a", Some(TuiEvent::Char('a'))),
            (" ", Some(TuiEvent::Char(' '))),
            ("\r", Some(TuiEvent::Enter)),
            ("\x7f", Some(TuiEvent::Backspace)),
            ("\x1b", Some(TuiEvent::Escape)),
            ("\x04", Some(TuiEvent::CtrlD)),
            ("\x03", Some(TuiEvent::Clear)),
            ("\x01", Some(TuiEvent::LineStart)),
            ("\x05", Some(TuiEvent::LineEnd)),
            ("\x0b", Some(TuiEvent::DeleteToLineEnd)),
            ("\x15", Some(TuiEvent::DeleteToLineStart)),
            ("\x17", Some(TuiEvent::DeleteWordBackward)),
            ("\x0a", Some(TuiEvent::Newline)), // 绑定优先级：newLine(ctrl+j) 先于 submit(enter)
            ("\x1b[D", Some(TuiEvent::CursorLeft)),
            ("\x1b[C", Some(TuiEvent::CursorRight)),
            ("\x1b[A", Some(TuiEvent::HistoryPrev)),
            ("\x1b[B", Some(TuiEvent::HistoryNext)),
            ("\x1b[H", Some(TuiEvent::LineStart)),
            ("\x1b[F", Some(TuiEvent::LineEnd)),
            ("\x1b[3~", Some(TuiEvent::Delete)),
            // F271：kill ring / undo（ctrl+- 的 xterm 编码是 0x1f）。
            ("\x19", Some(TuiEvent::Yank)),
            ("\x1f", Some(TuiEvent::Undo)),
            ("\x1by", Some(TuiEvent::YankPop)),
            // ref 未绑定或本批未接线 ⇒ 忽略
            ("\t", Some(TuiEvent::Tab)), // P7-6an/C：Tab 现在映射为补全应用
            // P9-1-A：`tui.select.pageUp` 的默认键就是 pageUp
            // （`packages/tui/src/keybindings.ts:149`），原先按"未绑定"忽略是错的。
            ("\x1b[5~", Some(TuiEvent::PageUp)),
            ("\x1b[6~", Some(TuiEvent::PageDown)),
            ("\x1bOP", None),
            ("\x1b[2~", None),
            // ref `keybindings.ts`：`cursorWordLeft` 含 `alt+b`。
            ("\x1bb", Some(TuiEvent::CursorWordLeft)),
        ];
        for (seq, expected) in cases {
            assert_eq!(&map_key_sequence(seq), expected, "序列 {seq:?} 映射不符");
        }
    }
}

#[cfg(test)]
mod p76ak_tests {
    use super::{map_key_sequence, TuiEvent};

    /// P7-6ak/C1：**未知序列必须返回 `None`**（不进入编辑器）——
    /// 这是 `7;1u` 泄漏在切默认后不再复发的真正闸门（协商层透传也不会污染屏幕）。
    #[test]
    fn unknown_sequences_never_reach_the_editor() {
        let cases = [
            "\u{1b}[?1;1u",                      // kitty flags 应答样
            "\u{1b}[?62;c",                      // DA1 应答
            "\u{1b}]11;rgb:1111/2222/3333\u{7}", // OSC 11 应答
            "\u{1b}[?997;1n",                    // DSR 997 应答
            "\u{1b}[?0u",                        // kitty flags=0 应答
        ];
        for seq in cases {
            assert_eq!(
                map_key_sequence(seq),
                None,
                "序列 {seq:?} 不应映射为编辑器动作"
            );
        }
        // 对照：裸文本（用户真能敲出来）仍按字符进编辑器——泄漏防护靠的是"序列以 ESC 开头"这条，
        // 而不是"文本里出现 7;1u 就丢弃"。
        assert_eq!(map_key_sequence("7;1u"), Some(TuiEvent::Char('7')));
        assert!(map_key_sequence("a").is_some());
        assert!(map_key_sequence("\r").is_some());
    }
}

#[cfg(test)]
mod p76al_tests {
    use super::TuiEvent;
    use pi_tui::input::is_release;

    /// C：**kitty 激活态的 press/release 必须只处理 press**（ref `tui.ts:1073-1076`）。
    /// Alacritty 在 kitty 协议下发 `\x1b[<cp>;<mod>:1u`（press）与 `:3u`（release）成对出现。
    #[test]
    fn kitty_release_is_dropped_and_press_mapped() {
        let press = "\u{1b}[47;1:1u"; // "/" press
        let release = "\u{1b}[47;1:3u"; // "/" release
        assert!(!is_release(press), "press 不应被判为 release");
        assert!(is_release(release), "release 必须被判为 release");
        assert_eq!(super::map_key_sequence(press), Some(TuiEvent::Char('/')));
        // 粘贴内容里的 `:3F` 样字节不算 release（ref `keys.ts:527-534` 的排除规则）
        assert!(!is_release("\u{1b}[200~90:62:3F:A5\u{1b}[201~"));
    }

    /// C：kitty 形态的换行/删词键必须映射到编辑器动作（ref `keybindings.ts:143`、`:124-126`）。
    #[test]
    fn kitty_forms_map_to_editor_actions() {
        // shift+enter = `\x1b[13;2u`；ctrl+w = `\x1b[119;5u`；alt+backspace = `\x1b[127;3u`
        assert_eq!(
            super::map_key_sequence("\u{1b}[13;2u"),
            Some(TuiEvent::Newline)
        );
        assert_eq!(
            super::map_key_sequence("\u{1b}[119;5u"),
            Some(TuiEvent::DeleteWordBackward)
        );
        assert_eq!(
            super::map_key_sequence("\u{1b}[127;3u"),
            Some(TuiEvent::DeleteWordBackward)
        );
        // alt+enter：ref 把 `alt+enter` 绑定给 **`app.message.followUp`**
        // （`core/keybindings.ts:133-136`，非 Windows 的默认键），
        // 而 `interactive-mode.ts:3011` 用 `defaultEditor.onAction(...)` 注册它——
        // 动作在编辑器处理链**之前**，所以实际是"排队跟进消息"而不是换行。
        //
        // 编辑器内部那段 `data === "\x1b\r"` 判换行（`editor.ts:889-894`）只在
        // 没有动作认领该键时才轮到，这里按 ref 的动作绑定为准。
        // 此前的断言写 `Newline`，把 `alt+enter` 变成了换行（用户按 ref 提示按键无效果）。
        assert_eq!(
            super::map_key_sequence("\u{1b}[13;3u"),
            Some(TuiEvent::FollowUp)
        );
    }
}

#[cfg(test)]
mod p76an_tests {
    use super::{TuiEvent, TuiEventSink};
    use pi_core::agent::{AgentEvent, EventSink};

    fn sink() -> (TuiEventSink, std::sync::mpsc::Receiver<TuiEvent>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let system = pi_ai::message::Message::System {
            content: pi_ai::message::UserContent::Text(String::new()),
            timestamp: 0,
            extra: serde_json::Map::new(),
        };
        (TuiEventSink::new(tx, 128_000, system), rx)
    }

    fn assistant(stop_reason: pi_ai::StopReason, error: Option<&str>) -> pi_ai::AssistantMessage {
        pi_ai::AssistantMessage {
            role: "assistant".to_string(),
            content: Vec::new(),
            api: "openai-completions".to_string(),
            provider: "p".to_string(),
            model: "m".to_string(),
            response_model: None,
            usage: pi_ai::Usage::default(),
            stop_reason,
            error_message: error.map(str::to_string),
            raw_stop_reason: None,
            end_turn: None,
            response_id: None,
            timestamp: 0,
        }
    }

    /// P7-6an/P（真机 5b）：provider 失败必须**在会话区显示错误**，不能静默无反馈。
    /// 依据 ref `modes/interactive/components/assistant-message.ts:196-198`：渲染 `Error: <errorMessage>`。
    #[test]
    fn provider_error_is_surfaced_in_transcript() {
        let (sink, rx) = sink();
        sink.emit(AgentEvent::MessageEnd {
            message: pi_ai::message::Message::Assistant(Box::new(assistant(
                pi_ai::StopReason::Error,
                Some("401 Unauthorized"),
            ))),
        });
        let mut seen = String::new();
        while let Ok(event) = rx.try_recv() {
            match event {
                // 提示是**独立块**（`AssistantNotice`），正文仍走 `AssistantDelta`。
                TuiEvent::AssistantDelta(delta) | TuiEvent::AssistantNotice(delta) => {
                    seen.push_str(&delta);
                    seen.push('\n');
                }
                _other => {}
            }
        }
        assert!(
            seen.contains("Error: 401 Unauthorized"),
            "错误必须在会话区出现，实际收到 {seen:?}"
        );
    }

    /// 截断与中止同样要有可见提示（ref `:182-193`）。
    #[test]
    fn truncation_and_abort_are_surfaced() {
        let (sink, rx) = sink();
        sink.emit(AgentEvent::MessageEnd {
            message: pi_ai::message::Message::Assistant(Box::new(assistant(
                pi_ai::StopReason::Length,
                None,
            ))),
        });
        sink.emit(AgentEvent::MessageEnd {
            message: pi_ai::message::Message::Assistant(Box::new(assistant(
                pi_ai::StopReason::Aborted,
                None,
            ))),
        });
        let mut seen = String::new();
        while let Ok(event) = rx.try_recv() {
            match event {
                TuiEvent::AssistantDelta(delta) | TuiEvent::AssistantNotice(delta) => {
                    seen.push_str(&delta);
                    seen.push('\n');
                }
                _other => {}
            }
        }
        assert!(
            seen.contains("Response was truncated"),
            "截断提示缺失：{seen:?}"
        );
        assert!(seen.contains("Operation aborted"), "中止提示缺失：{seen:?}");
    }
}

#[cfg(test)]
mod base64_tests {
    use super::base64_encode;

    /// OSC 52 需要标准 base64（含 `=` 填充）。
    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"Hello world"), "SGVsbG8gd29ybGQ=");
    }
}

#[cfg(test)]
mod p78a_crash_log_tests {
    use super::append_crash_entry;

    /// 崩溃现场必须**追加**写入（保留历史），且带上位置与消息（真机复现靠它定位）。
    #[test]
    fn crash_entry_is_appended_with_location_and_message() {
        let dir = std::env::temp_dir().join(format!("pi-crash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let path = dir.join("crash.log");
        let _ = std::fs::remove_file(&path);
        append_crash_entry(&path, "src/a.rs:1:2", "第一次");
        append_crash_entry(&path, "src/b.rs:3:4", "第二次");
        let text = std::fs::read_to_string(&path).expect("读回崩溃日志");
        assert_eq!(text.lines().count(), 2, "两次崩溃应追加两行：{text}");
        assert!(text.contains("src/a.rs:1:2"), "缺位置：{text}");
        assert!(text.contains("第二次"), "缺消息：{text}");
    }

    /// 目录不存在时不得 panic（panic hook 里再 panic 会二次崩溃）。
    #[test]
    fn missing_directory_is_ignored() {
        append_crash_entry(
            std::path::Path::new("/nonexistent-pi-dir/crash.log"),
            "src/a.rs:1:2",
            "x",
        );
    }
}

#[cfg(test)]
mod p78b_replay_tests {
    use super::transcript_from_messages;
    use pi_ai::message::Message;
    use pi_tui::TranscriptItem;

    /// 用 JSON 构造消息（与真实会话文件同形，避免手搓结构体漏字段）。
    fn parse(json: &str) -> Message {
        serde_json::from_str(json).expect("消息 JSON 合法")
    }

    fn user_blocks(text: &str) -> Message {
        parse(&format!(
            r#"{{"role":"user","content":[{{"type":"text","text":"{text}"}}],"timestamp":0}}"#
        ))
    }

    fn user_text(text: &str) -> Message {
        parse(&format!(
            r#"{{"role":"user","content":"{text}","timestamp":0}}"#
        ))
    }

    fn assistant(text: &str) -> Message {
        parse(&format!(
            r#"{{"role":"assistant","content":[{{"type":"text","text":"{text}"}}],
                "api":"openai-completions","provider":"mock","model":"mock-model",
                "usage":{{"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"totalTokens":2,
                "cost":{{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}}}},
                "stopReason":"stop","timestamp":0}}"#
        ))
    }

    /// 真机实测：会话文件里 user 消息的 `content` 是**块数组**
    /// （`[{"type":"text","text":"hello"}]`），`--continue` 时必须重放出来，
    /// 否则续写的会话只看到助手那一条（用户实测"-c 好像没啥用"）。
    #[test]
    fn block_form_user_message_is_replayed() {
        let items = transcript_from_messages(&[user_blocks("hello"), assistant("Hello world")]);
        assert_eq!(items.len(), 2, "两条都应重放：{items:?}");
        assert_eq!(items[0], TranscriptItem::User("hello".to_string()));
        assert_eq!(
            items[1],
            TranscriptItem::Assistant("Hello world".to_string())
        );
    }

    /// 裸字符串形态（golden 里的种子会话）同样要重放。
    #[test]
    fn plain_text_user_message_is_replayed() {
        let items = transcript_from_messages(&[user_text("say hi")]);
        assert_eq!(items, vec![TranscriptItem::User("say hi".to_string())]);
    }

    /// 空文本不产生空条目（否则续写会多出空行）。
    #[test]
    fn empty_messages_are_skipped() {
        let items = transcript_from_messages(&[user_blocks(""), assistant("")]);
        assert!(items.is_empty(), "空内容不应产生条目：{items:?}");
    }
}

#[cfg(test)]
mod p78b_history_tests {
    use super::produced_tail;
    use pi_ai::message::{Message, UserContent};

    fn user(text: &str) -> Message {
        Message::User {
            content: UserContent::Text(text.to_string()),
            timestamp: 0,
            extra: serde_json::Map::new(),
        }
    }

    /// `run_loop` 返回的是**整段上下文**：只允许把初始历史之后的尾部并回历史，
    /// 否则历史每轮翻倍（真机"越往后越慢"的根因）。
    #[test]
    fn only_the_tail_is_merged_back() {
        let produced = vec![
            user("h1"),
            user("h2"),
            user("new-user"),
            user("new-assistant"),
        ];
        let tail = produced_tail(2, &produced);
        assert_eq!(tail.len(), 2, "应只取尾部：{tail:?}");
        assert_eq!(tail[0], user("new-user"));
    }

    /// 没有新产出时不得把历史再并一遍；历史比产出还长时也不能越界 panic。
    #[test]
    fn empty_or_oversized_history_does_not_panic() {
        assert!(produced_tail(3, &[]).is_empty());
        assert!(produced_tail(9, &[user("only")]).is_empty());
    }
}

#[cfg(test)]
mod clamp_thinking_level_tests {
    use super::clamp_thinking_level;

    fn levels(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    /// 模型支持到 `medium`、请求 `high` ⇒ 夹成 `medium`（真机配置：
    /// `defaultThinkingLevel: high` + `openrouter/free`）。
    #[test]
    fn high_clamps_down_to_model_max() {
        let available = levels(&["off", "minimal", "low", "medium"]);
        assert_eq!(clamp_thinking_level(&available, "high"), "medium");
        assert_eq!(clamp_thinking_level(&available, "max"), "medium");
    }

    /// 支持的档位里直接有请求值 ⇒ 原样返回；非推理模型只有 `off` ⇒ 一律 `off`。
    #[test]
    fn supported_levels_pass_through() {
        let available = levels(&["off", "minimal", "low", "medium", "high"]);
        assert_eq!(clamp_thinking_level(&available, "low"), "low");
        assert_eq!(clamp_thinking_level(&levels(&["off"]), "high"), "off");
    }

    /// 请求值不在档位表里（拼错）⇒ ref `models.ts:942-943` 取 `availableLevels[0] ?? "off"`。
    #[test]
    fn unknown_level_falls_back_to_lowest_available() {
        let available = levels(&["medium", "high"]);
        assert_eq!(clamp_thinking_level(&available, "turbo"), "medium");
        assert_eq!(clamp_thinking_level(&[], "high"), "off");
    }

    /// ref `models.ts:945-952`：不可用时**先向上找**，找不到才向下。
    /// 例如支持集合只有 `off`+`high`、请求 `low` ⇒ 取 `high`（不是 `off`）。
    #[test]
    fn unsupported_level_prefers_higher_neighbour() {
        let available = levels(&["off", "high"]);
        assert_eq!(clamp_thinking_level(&available, "low"), "high");
        assert_eq!(clamp_thinking_level(&available, "minimal"), "high");
        // 已在上限之上则只能向下回退。
        assert_eq!(
            clamp_thinking_level(&levels(&["off", "low"]), "high"),
            "low"
        );
    }
}

#[cfg(test)]
mod windows_input_tests {
    use super::{
        map_windows_key, next_switchable_model, FilterOut, ModelChoice, NextModel, PasteBurst,
        RespFilter, TuiEvent,
    };
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    /// 真机缺陷复现：key-up 记录（`KeyEventKind::Release`）必须被丢弃，否则每个字符输入两次。
    #[test]
    fn release_events_are_ignored() {
        let mut release = key(KeyCode::Char('a'), KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;
        assert_eq!(map_windows_key(release), None);
        assert_eq!(
            map_windows_key(key(KeyCode::Char('a'), KeyModifiers::NONE)),
            Some(TuiEvent::Char('a'))
        );
    }

    /// 真机缺陷复现：crossterm 对 Shift+Tab 给的是 `KeyCode::BackTab`（不是 Tab+SHIFT）。
    #[test]
    fn shift_tab_maps_backtab_key_code() {
        assert_eq!(
            map_windows_key(key(KeyCode::BackTab, KeyModifiers::SHIFT)),
            Some(TuiEvent::BackTab)
        );
        assert_eq!(
            map_windows_key(key(KeyCode::Tab, KeyModifiers::NONE)),
            Some(TuiEvent::Tab)
        );
    }

    #[test]
    fn ctrl_letters_map_to_actions() {
        assert_eq!(
            map_windows_key(key(KeyCode::Char('d'), KeyModifiers::CONTROL)),
            Some(TuiEvent::CtrlD)
        );
        assert_eq!(
            map_windows_key(key(KeyCode::Char('p'), KeyModifiers::CONTROL)),
            Some(TuiEvent::CtrlP)
        );
        assert_eq!(
            map_windows_key(key(KeyCode::Char('l'), KeyModifiers::CONTROL)),
            Some(TuiEvent::CtrlL)
        );
        assert_eq!(
            map_windows_key(key(KeyCode::Char('o'), KeyModifiers::CONTROL)),
            Some(TuiEvent::CtrlO)
        );
    }

    /// 按线程里的处理顺序喂一整串字符，返回真正会发给主循环的事件。
    fn feed_str(filter: &mut RespFilter, text: &str) -> Vec<TuiEvent> {
        let mut out = Vec::new();
        for ch in text.chars() {
            if ch == '\x1b' {
                filter.on_escape();
                continue;
            }
            match filter.feed(ch) {
                FilterOut::Nothing => {}
                FilterOut::Char(ch) => out.push(TuiEvent::Char(ch)),
                FilterOut::Escape => out.push(TuiEvent::Escape),
                FilterOut::EscapeThenChar(ch) => {
                    out.push(TuiEvent::Escape);
                    out.push(TuiEvent::Char(ch));
                }
                FilterOut::Sequence(seq) => {
                    out.extend(seq.chars().map(TuiEvent::Char));
                }
            }
        }
        out
    }

    /// 真机缺陷复现：conhost / 终端的查询应答不能变成编辑器里的字符。
    #[test]
    fn terminal_replies_are_swallowed() {
        for reply in [
            "\x1b[?1;0c",                       // conhost 的 DA1 应答
            "\x1b[?1;2c",                       // Windows Terminal 的 DA1 应答
            "\x1b[?1u",                         // kitty 键盘协议应答
            "\x1b]11;rgb:0000/0000/0000\x07",   // OSC 11 背景色应答（BEL 结尾）
            "\x1b]11;rgb:ffff/ffff/ffff\x1b\\", // OSC 11（ST 结尾）
            "\x1bOP",                           // SS3（F1）
        ] {
            let mut filter = RespFilter::default();
            let out = feed_str(&mut filter, reply);
            assert!(out.is_empty(), "{reply:?} 被当成输入：{out:?}");
            assert!(!filter.take_pending_escape(), "{reply:?} 之后仍挂着 Esc");
        }
    }

    /// 过滤不能误伤真实按键：单独的 Esc、Esc 后跟普通字符、普通输入。
    #[test]
    fn human_input_survives_the_filter() {
        let mut filter = RespFilter::default();
        assert!(feed_str(&mut filter, "\x1b").is_empty());
        assert!(filter.take_pending_escape());
        assert_eq!(
            feed_str(&mut filter, "\x1bq"),
            vec![TuiEvent::Escape, TuiEvent::Char('q')]
        );
        assert_eq!(
            feed_str(&mut filter, "ab"),
            vec![TuiEvent::Char('a'), TuiEvent::Char('b')]
        );
    }

    fn choices(items: &[(&str, &str)]) -> Vec<ModelChoice> {
        items
            .iter()
            .map(|(provider, id)| ModelChoice {
                provider: (*provider).to_string(),
                id: (*id).to_string(),
                name: (*id).to_string(),
            })
            .collect()
    }

    /// 真机缺陷复现：解析失败的 `enabledModels` 项要跳过，否则 Ctrl+P 永久卡在同一条错误上。
    #[test]
    fn ctrl_p_skips_unresolvable_models() {
        let list = choices(&[
            ("openrouter", "openrouter/free"),
            ("command-code", "inclusionai/ling-3.1-flash:free"),
            ("opencode-go", "deepseek-v4.1-flash"),
        ]);
        let next = next_switchable_model(&list, "openrouter/free", "openrouter", |choice| {
            if choice.id.ends_with(":free") {
                Err(format!(
                    "provider {} 下没有名为 {} 的模型",
                    choice.provider, choice.id
                ))
            } else {
                Ok(choice.id.clone())
            }
        });
        match next {
            NextModel::Chosen(choice, built) => {
                assert_eq!(choice.provider, "opencode-go");
                assert_eq!(built, "deepseek-v4.1-flash");
            }
            other => panic!("应跳过解析失败的项，实际：{other:?}"),
        }
    }

    #[test]
    fn ctrl_p_wraps_around_the_list() {
        let list = choices(&[("a", "one"), ("b", "two")]);
        let next = next_switchable_model(&list, "two", "b", |choice| Ok(choice.id.clone()));
        assert_eq!(
            next,
            NextModel::Chosen(
                ModelChoice {
                    provider: "a".to_string(),
                    id: "one".to_string(),
                    name: "one".to_string(),
                },
                "one".to_string()
            )
        );
    }

    #[test]
    fn ctrl_p_reports_only_one_and_all_failed() {
        let single = choices(&[("a", "one")]);
        assert_eq!(
            next_switchable_model(&single, "one", "a", |choice| Ok(choice.id.clone())),
            NextModel::OnlyOne
        );
        let list = choices(&[("a", "one"), ("b", "two")]);
        match next_switchable_model::<String>(&list, "one", "a", |_choice| Err("boom".to_string()))
        {
            NextModel::NoneSwitchable(error) => assert_eq!(error, "boom"),
            other => panic!("应报全部失败，实际：{other:?}"),
        }
    }

    /// 把字符按固定间隔逐个喂进突发缓冲，返回"喂完后的时刻"。
    fn feed(
        burst: &mut PasteBurst,
        text: &str,
        start: u64,
        gap: u64,
        events: &mut Vec<TuiEvent>,
    ) -> u64 {
        let mut now = start;
        for ch in text.chars() {
            if let Some(previous) = burst.on_char(ch, now) {
                events.extend(previous);
            }
            now += gap;
        }
        now
    }

    /// 事件流里还原出来的文本（`Char` 与 `Paste` 拼接），并断言其中没有提交（`Enter`）。
    fn pasted_text(events: &[TuiEvent]) -> String {
        let mut text = String::new();
        for event in events {
            match event {
                TuiEvent::Char(ch) => text.push(*ch),
                TuiEvent::Paste(body) => text.push_str(body),
                TuiEvent::Enter => panic!("粘贴过程中不应提交：{events:?}"),
                _other => {}
            }
        }
        text
    }

    /// 真机缺陷复现：conhost 的 Shift+Insert 把 `L1⏎L2⏎L3⏎` 拆成字符 + 回车送来，
    /// 旧实现第一行的回车就提交，整段粘贴变成多次对话 ⇒ 现在必须**不发提交**、内容完整。
    #[test]
    fn multi_line_paste_never_submits() {
        let mut burst = PasteBurst::default();
        let mut events = Vec::new();
        let mut now = feed(&mut burst, "L1", 1000, 1, &mut events);
        burst.on_enter(true, now);
        now = feed(&mut burst, "L2", now + 1, 1, &mut events);
        burst.on_enter(true, now);
        now = feed(&mut burst, "L3", now + 1, 1, &mut events);
        burst.on_enter(true, now);
        events.extend(
            burst
                .tick(now + PasteBurst::LOOKAHEAD_MS + 1)
                .unwrap_or_default(),
        );
        assert_eq!(pasted_text(&events), "L1\nL2\nL3\n");
    }

    /// 粘贴被 conhost 分块送达（块间间隔大于字符窗口）时，回车必须走回看窗口变成换行。
    #[test]
    fn chunked_paste_with_large_gaps_still_does_not_submit() {
        let mut burst = PasteBurst::default();
        let mut events = Vec::new();
        let mut now = feed(&mut burst, "L1", 0, 20, &mut events);
        burst.on_enter(true, now);
        now = feed(&mut burst, "L2", now + 20, 20, &mut events);
        burst.on_enter(true, now);
        now = feed(&mut burst, "L3", now + 20, 20, &mut events);
        burst.on_enter(true, now);
        events.extend(
            burst
                .tick(now + PasteBurst::LOOKAHEAD_MS + 1)
                .unwrap_or_default(),
        );
        assert_eq!(pasted_text(&events), "L1\nL2\nL3\n");
    }

    /// 正常打字（间隔 ≳ 60 ms）不被当成粘贴；随后的回车单独提交。
    #[test]
    fn typing_then_enter_submits() {
        let mut burst = PasteBurst::default();
        let mut events = Vec::new();
        let now = feed(&mut burst, "hi", 0, 60, &mut events);
        events.extend(burst.tick(now).unwrap_or_default());
        burst.on_enter(false, now + 60);
        events.extend(
            burst
                .tick(now + 60 + PasteBurst::LOOKAHEAD_MS)
                .unwrap_or_default(),
        );
        assert_eq!(
            events,
            vec![TuiEvent::Char('h'), TuiEvent::Char('i'), TuiEvent::Enter]
        );
    }

    /// 缓冲为空时的回车 = 用户提交。
    #[test]
    fn bare_enter_submits() {
        let mut burst = PasteBurst::default();
        burst.on_enter(false, 10);
        assert_eq!(
            burst.tick(10 + PasteBurst::LOOKAHEAD_MS),
            Some(vec![TuiEvent::Enter])
        );
    }

    /// 单行粘贴带末尾换行（字符后紧跟回车）⇒ 换行并进粘贴，不提交。
    #[test]
    fn single_line_paste_with_newline_inserts_it() {
        let mut burst = PasteBurst::default();
        let mut events = Vec::new();
        let now = feed(&mut burst, "abc", 0, 1, &mut events);
        burst.on_enter(true, now);
        events.extend(
            burst
                .tick(now + PasteBurst::WINDOW_MS + 1)
                .unwrap_or_default(),
        );
        assert_eq!(pasted_text(&events), "abc\n");
    }

    /// 超过窗口间隔的两段字符分别发出（不会跨段拼成一次粘贴）。
    #[test]
    fn gap_splits_bursts() {
        let mut burst = PasteBurst::default();
        assert!(burst.on_char('a', 0).is_none());
        let flushed = burst
            .on_char('b', PasteBurst::WINDOW_MS + 1)
            .expect("间隔超过窗口应先把上一段冲掉");
        assert_eq!(flushed, vec![TuiEvent::Char('a')]);
    }

    /// 无换行的超大粘贴被上限截断（不会无限积累）。
    #[test]
    fn huge_single_line_paste_is_capped() {
        let mut burst = PasteBurst::default();
        let mut emitted = Vec::new();
        for index in 0..(PasteBurst::MAX_CHARS + 5) {
            if let Some(previous) = burst.on_char('x', index as u64) {
                emitted.extend(previous);
            }
        }
        let flushed_chars: usize = emitted
            .iter()
            .map(|event| match event {
                TuiEvent::Paste(text) => text.chars().count(),
                TuiEvent::Char(_) => 1,
                _other => 0,
            })
            .sum();
        assert!(
            flushed_chars >= PasteBurst::MAX_CHARS,
            "到达上限应冲出一批，实际 {} 个字符 / {} 个事件",
            flushed_chars,
            emitted.len()
        );
    }

    #[cfg(test)]
    mod win_input_tests {
        use crate::tui::WindowsInput;
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
        use pi_tui::TuiEvent;

        /// 合成一个按键（Press）。
        fn press(code: KeyCode) -> KeyEvent {
            KeyEvent::new(code, KeyModifiers::NONE)
        }

        fn press_mod(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
            KeyEvent::new(code, modifiers)
        }

        /// 松开（Release）——真机日志里每个字符都带一条，必须被忽略。
        fn release(code: KeyCode) -> KeyEvent {
            KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Release)
        }

        /// 一次粘贴：每字符 Press+Release，间隔 1 ms；换行是 `Ctrl+Enter`（ConPTY 的实际形态）。
        fn paste_events(text: &str, start_ms: u64) -> Vec<(KeyEvent, u64)> {
            let mut out = Vec::new();
            let mut at = start_ms;
            for ch in text.chars() {
                if ch == '\n' {
                    out.push((press_mod(KeyCode::Enter, KeyModifiers::CONTROL), at));
                    out.push((release(KeyCode::Enter), at + 1));
                } else {
                    out.push((press(KeyCode::Char(ch)), at));
                    out.push((release(KeyCode::Char(ch)), at + 1));
                }
                at += 2;
            }
            out
        }

        /// `ESC[200~` / `ESC[201~` 被 ConPTY 拆成按键后的形态。
        fn marker(tail: &str, start_ms: u64) -> Vec<(KeyEvent, u64)> {
            let mut out = vec![(press(KeyCode::Esc), start_ms)];
            for (offset, ch) in tail.chars().enumerate() {
                out.push((press(KeyCode::Char(ch)), start_ms + 1 + offset as u64));
            }
            out
        }

        fn run(events: &[(KeyEvent, u64)], tick_until: u64) -> Vec<TuiEvent> {
            let mut machine = WindowsInput::default();
            let mut out = Vec::new();
            for (key, at) in events {
                out.extend(machine.on_key(*key, *at));
            }
            let mut at = events.last().map_or(0, |(_, at)| *at) + 1;
            while at <= tick_until {
                out.extend(machine.tick(at));
                at += 10;
            }
            out
        }

        fn pastes(events: &[TuiEvent]) -> Vec<String> {
            events
                .iter()
                .filter_map(|event| match event {
                    TuiEvent::Paste(text) => Some(text.clone()),
                    _other => None,
                })
                .collect()
        }

        /// 是否出现过"提交"——`TuiAction::Submit` 由 `apply()` 产生，这里用 Enter 事件
        /// 是否**在粘贴之外**落地来近似：粘贴期间的换行必须是 `Newline` 而不是 `Enter`。
        fn submits(events: &[TuiEvent]) -> usize {
            events
                .iter()
                .filter(|event| matches!(event, TuiEvent::Enter))
                .count()
        }

        fn escapes(events: &[TuiEvent]) -> usize {
            events
                .iter()
                .filter(|event| matches!(event, TuiEvent::Escape))
                .count()
        }

        #[test]
        fn plain_burst_without_markers_becomes_one_paste_and_never_submits() {
            let mut events = paste_events("aa\nbb\ncc\n", 0);
            // 真机日志最后一条是 Shift+Insert 的松开
            events.push((release(KeyCode::Insert), 40));
            let out = run(&events, 400);
            assert_eq!(
                pastes(&out),
                vec!["aa\nbb\ncc\n".to_string()],
                "整段合成一次粘贴"
            );
            assert_eq!(submits(&out), 0, "粘贴不得触发提交");
        }

        #[test]
        fn trailing_marker_residue_is_swallowed() {
            // 只有结尾残留：正文后紧跟被拆开的 `ESC[201~`
            let mut events = paste_events("he\nllo", 0);
            events.extend(marker("[201~", 12));
            events.push((release(KeyCode::Insert), 20));
            let out = run(&events, 400);
            let body = pastes(&out).join("");
            assert_eq!(body, "he\nllo", "正文完整");
            assert!(!body.contains("[201~"), "残留标记不得泄漏进正文");
            assert_eq!(escapes(&out), 0, "标记里的 Esc 不能当成用户按 Esc");
            assert_eq!(submits(&out), 0);
        }

        #[test]
        fn full_markers_become_single_paste_without_residue() {
            let mut events = marker("[200~", 0);
            events.extend(paste_events("hi\nthere", 8));
            events.extend(marker("[201~", 40));
            let out = run(&events, 400);
            assert_eq!(pastes(&out), vec!["hi\nthere".to_string()]);
            assert_eq!(escapes(&out), 0);
            assert_eq!(submits(&out), 0);
        }

        #[test]
        fn split_markers_still_reassemble() {
            // 起始标记被拆到两次读入里：`Esc [` 一批、`200~` 另外几批
            let mut events = vec![(press(KeyCode::Esc), 0), (press(KeyCode::Char('[')), 2)];
            events.extend(marker("200~", 4)[1..].to_vec());
            events.extend(paste_events("x\ny", 12));
            events.extend(marker("[201~", 30));
            let out = run(&events, 400);
            assert_eq!(pastes(&out), vec!["x\ny".to_string()]);
            assert_eq!(submits(&out), 0);
        }

        #[test]
        fn leading_stray_enter_is_absorbed_by_the_burst() {
            // ConPTY 启动时会先送一个 Ctrl+Enter 残留；紧接着就是粘贴正文
            let mut events = vec![(press_mod(KeyCode::Enter, KeyModifiers::CONTROL), 0)];
            events.extend(paste_events("aa\nbb", 3));
            let out = run(&events, 400);
            assert_eq!(pastes(&out), vec!["aa\nbb".to_string()]);
            assert_eq!(submits(&out), 0, "残留回车不得提交");
        }

        #[test]
        fn isolated_escape_still_works() {
            // 单独按 Esc（没有 `[` 跟随）：暂扣 40 ms 后必须放行，且只放行一次
            let events = vec![(press(KeyCode::Esc), 0), (release(KeyCode::Esc), 2)];
            let out = run(&events, 120);
            assert_eq!(escapes(&out), 1);
        }

        #[test]
        fn ctrl_enter_inserts_newline_like_ctrl_j() {
            // ref `keybindings.ts:143`：newLine = ["shift+enter", "ctrl+j"]；
            // ConPTY 用 Ctrl+Enter 表示粘贴换行 ⇒ 必须映射为 Newline 而不是 Enter
            let mut machine = WindowsInput::default();
            // 与提交流程一致：先挂起，`LOOKAHEAD` 之后才裁决
            assert!(machine
                .on_key(press_mod(KeyCode::Enter, KeyModifiers::CONTROL), 0)
                .is_empty());
            let out = machine.tick(100);
            assert_eq!(out, vec![TuiEvent::Newline], "Ctrl+Enter 必须插入换行");
        }
    }
}

#[cfg(test)]
mod write_frame_tests {
    use super::write_frame;

    /// 记录每次 `write` 调用的假 writer（不真写）。
    #[derive(Default)]
    struct Recorder {
        calls: Vec<String>,
        flushed: bool,
    }

    impl std::io::Write for Recorder {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.calls.push(String::from_utf8_lossy(buf).to_string());
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.flushed = true;
            Ok(())
        }
    }

    /// 不变量（P8e-18 起）：**除最后一次外，每次写入都必须以 `\n` 结尾，且不超过 64 KiB**。
    /// 真机上 ConPTY 会把"写入末尾的不完整转义序列"丢掉、把尾巴当文本显示
    ///（`\x1b[0m` → `0m`、`\x1b]8;;\x07` → `;;`），所以切点不能落在行内；
    /// 分块上限来自 Windows 控制台句柄的单次写入长度限制。
    #[test]
    fn frame_writes_split_at_line_boundaries_when_available() {
        // 3 万行 × 5 字节 ≈ 150 KiB ⇒ 必须落成多块，且每块都 ≤ 64 KiB。
        // 有换行时切点优先落在行尾（F49/Y1：无换行时也允许切，见下一条用例）。
        let mut payload = String::new();
        for index in 0..30_000 {
            payload.push_str(&format!("L{index}\r\n"));
        }
        let mut out = Recorder::default();
        write_frame(&mut out, &payload).expect("写入");
        assert!(out.flushed, "必须 flush");
        assert!(out.calls.len() > 1, "大帧必须分块");
        for call in &out.calls[..out.calls.len() - 1] {
            assert!(
                call.len() <= super::WRITE_CHUNK,
                "块超过上限：{} 字节",
                call.len()
            );
        }
        assert_eq!(out.calls.concat(), payload, "拼回的字节必须与输入一致");
    }

    /// 行边界优先于块上限：单行超过 64 KiB 时只能在行尾切（不允许从行中间切开）。
    #[test]
    fn single_long_line_is_split_when_it_exceeds_the_chunk() {
        // F49/Y1：**超过上限的行也必须切**。旧行为"整行不切"会让单行超长时退化成
        // 一次超大 `write_all`（真实 95 MB 会话首帧单次写 50 MB、耗时 59 秒）。
        // ref `tui-main-screen.ts:31-58` 的 `BoundedTerminalWriter` 与换行无关，满 1 MiB 就 flush。
        let long = format!("{}\r\n", "x".repeat(super::WRITE_CHUNK + 100));
        let payload = format!("{long}{long}");
        let mut out = Recorder::default();
        write_frame(&mut out, &payload).expect("写入");
        assert!(
            out.calls.len() >= 4,
            "超长行应被切成多块，实际 {} 次",
            out.calls.len()
        );
        for call in &out.calls {
            assert!(
                call.len() <= super::WRITE_CHUNK,
                "块超过上限：{} 字节",
                call.len()
            );
        }
        assert_eq!(out.calls.concat(), payload, "拼回的字节必须与输入一致");
    }

    /// 没有换行的短帧（首帧之外的纯光标定位字节）也要原样写出并 flush。
    #[test]
    fn frame_without_newline_is_one_write() {
        let mut out = Recorder::default();
        write_frame(&mut out, "\u{1b}[?2026l").expect("写入");
        assert_eq!(out.calls, vec!["\u{1b}[?2026l".to_string()]);
        assert!(out.flushed);
    }
}

#[cfg(test)]
mod output_dump_tests {
    use super::dump_output;
    use pi_tui::diff::DiffState;

    /// 输出转储必须把 ESC/CR/LF 转义成可读文本，一帧一条记录头；否则排查时看不出
    /// 到底哪个字节序列被 PTY 吃掉了。（`PI_TUI_OUTPUT_DUMP` 只在真机排查时开。）
    #[test]
    fn output_dump_escapes_control_bytes() {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("out.log");
        let mut diff = DiffState::new();
        diff.hardware_cursor_row = 4;
        dump_output(
            &path,
            80,
            24,
            &diff,
            "\u{1b}[2Kpi v0.87.1\u{1b}[0m\u{1b}]8;;\u{7}\r\nnext",
        );
        let text = std::fs::read_to_string(&path).expect("读取转储");
        assert!(text.contains("size=80x24"), "{text}");
        assert!(text.contains("bytes="), "{text}");
        assert!(!text.contains('\u{1b}'), "转储里不应留控制字节：{text:?}");
        assert!(
            text.contains("\\e[2Kpi v0.87.1\\e[0m\\e]8;;\\a\\r\\n\nnext"),
            "{text:?}"
        );
    }
}

#[cfg(test)]
mod cursor_dump_tests {
    use super::{format_cursor_line, TuiState};
    use pi_tui::diff::DiffState;

    /// V6 的转储行字段固定：帧号、尺寸、硬件光标行列、输入长度、忙/档位。
    #[test]
    fn cursor_dump_line_is_stable() {
        let mut diff = DiffState::new();
        diff.hardware_cursor_row = 7;
        diff.cursor_col = 3;
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        state.input = "hi".to_string();
        state.thinking_level = "high".to_string();
        let line = format_cursor_line(12, 345, 100, 30, &diff, &state);
        assert_eq!(
            line,
            "frame=12 ms=345 size=100x30 hw_row=7 col=3 input=2 cursor=0 busy=false thinking=high"
        );
    }
}

#[cfg(test)]
mod q3_wezterm_paste_tests {
    use super::{PasteBurst, TuiEvent};

    /// W-Q3：WezTerm 的 Shift+Insert 把 1200 字符的单行粘贴按**逐键**送来（实测每个字符
    /// Press+Release、间隔 ≲ 1 ms、没有 `ESC[200~`）。旧实现只在出现换行时才当粘贴，
    /// 于是这 1200 个字符被逐个插入，`editor.ts:1296-1312` 的 ">1000 字符折叠" 永远不触发。
    #[test]
    fn long_single_line_burst_becomes_one_paste() {
        let mut burst = PasteBurst::default();
        let mut events = Vec::new();
        for index in 0..1200u64 {
            if let Some(previous) = burst.on_char('x', index) {
                events.extend(previous);
            }
        }
        // 大突发（≥ LARGE_BURST）的空闲窗口是 200 ms，等过它才冲掉
        events.extend(
            burst
                .tick(1200 + PasteBurst::LARGE_BURST_IDLE_MS + 1)
                .unwrap_or_default(),
        );
        assert_eq!(events.len(), 1, "应折叠成一次粘贴：{:?}", events.len());
        match &events[0] {
            TuiEvent::Paste(text) => assert_eq!(text.chars().count(), 1200),
            other => panic!("应为 Paste，实际：{other:?}"),
        }
    }

    /// 多行（3 行合成文本）按逐键 + Ctrl+Enter 换行的真实形状 ⇒ 合并为一次 Paste，且不提交。
    #[test]
    fn wezterm_multiline_keystream_becomes_paste_without_submit() {
        let mut burst = PasteBurst::default();
        let mut events = Vec::new();
        let mut now = 0u64;
        for line in ["SYN-01", "SYN-02", "SYN-03"] {
            for ch in line.chars() {
                if let Some(previous) = burst.on_char(ch, now) {
                    events.extend(previous);
                }
                now += 1;
            }
            burst.on_enter(true, now); // ConPTY 把粘贴里的换行送成 Ctrl+Enter
            now += 1;
        }
        events.extend(
            burst
                .tick(now + PasteBurst::LOOKAHEAD_MS + 1)
                .unwrap_or_default(),
        );
        assert!(
            !events.iter().any(|event| matches!(event, TuiEvent::Enter)),
            "粘贴不应触发提交：{events:?}"
        );
        assert_eq!(events.len(), 1, "{events:?}");
    }
}

#[cfg(test)]
mod q3_newline_binding_tests {
    use super::map_windows_key;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use pi_tui::TuiEvent;

    /// ref `packages/tui/src/keybindings.ts:143`：`tui.input.newLine = ["shift+enter", "ctrl+j"]`。
    /// 另外 ConPTY 把粘贴里的换行编码成 **Ctrl+Enter**，也必须走换行分支。
    #[test]
    fn newline_bindings_match_ref() {
        let shift_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT);
        assert_eq!(map_windows_key(shift_enter), Some(TuiEvent::Newline));
        let ctrl_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL);
        assert_eq!(map_windows_key(ctrl_enter), Some(TuiEvent::Newline));
        let ctrl_j = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL);
        assert_eq!(map_windows_key(ctrl_j), Some(TuiEvent::Newline));
        let plain_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(map_windows_key(plain_enter), Some(TuiEvent::Enter));
    }
}

#[cfg(test)]
mod hardware_cursor_tests {
    use super::resolve_show_hardware_cursor;

    /// ref `core/settings-manager.ts:1369-1370`：`settings.showHardwareCursor ?? env === "1"`。
    #[test]
    fn settings_wins_then_env_then_default_off() {
        assert!(resolve_show_hardware_cursor(Some(true), Some("0")));
        assert!(!resolve_show_hardware_cursor(Some(false), Some("1")));
        assert!(resolve_show_hardware_cursor(None, Some("1")));
        assert!(!resolve_show_hardware_cursor(None, Some("0")));
        assert!(!resolve_show_hardware_cursor(None, None));
    }
}

#[cfg(test)]
mod tab_in_paste_tests {
    use super::{map_windows_key, WindowsInput};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use pi_tui::TuiEvent;

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    /// 键流粘贴（conhost Shift+Insert）里的 tab：攒批期间应当作正文里的 '\t'，而不是 Tab 键。
    #[test]
    fn tab_inside_keystream_paste_stays_in_text() {
        let mut input = WindowsInput::default();
        let mut events = Vec::new();
        let mut now = 0u64;
        for ch in "AAA".chars() {
            events.extend(input.on_key(press(KeyCode::Char(ch), KeyModifiers::NONE), now));
            now += 1;
        }
        input.on_key(press(KeyCode::Enter, KeyModifiers::NONE), now); // 换行（粘贴里）
        now += 1;
        events.extend(input.on_key(press(KeyCode::Tab, KeyModifiers::NONE), now));
        now += 1;
        for ch in "XYZ".chars() {
            events.extend(input.on_key(press(KeyCode::Char(ch), KeyModifiers::NONE), now));
            now += 1;
        }
        events.extend(input.tick(now + 10_000));
        let pasted: String = events
            .iter()
            .map(|event| match event {
                TuiEvent::Paste(text) => text.clone(),
                TuiEvent::Char(ch) => ch.to_string(),
                other => panic!("不应出现 {other:?}"),
            })
            .collect();
        assert_eq!(pasted, "AAA\n\tXYZ", "tab 应保留在粘贴文本里");
    }

    /// 空闲时按 Tab 仍是补全键（不并入任何粘贴）。
    #[test]
    fn tab_outside_paste_is_still_the_tab_key() {
        let mut input = WindowsInput::default();
        let events = input.on_key(press(KeyCode::Tab, KeyModifiers::NONE), 0);
        assert_eq!(events, vec![TuiEvent::Tab]);
        assert_eq!(
            map_windows_key(press(KeyCode::Tab, KeyModifiers::NONE)),
            Some(TuiEvent::Tab)
        );
    }
}

#[cfg(test)]
mod marker_split_tests {
    use super::WindowsInput;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use pi_tui::TuiEvent;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn feed_chars(
        input: &mut WindowsInput,
        text: &str,
        start: u64,
        gap: u64,
    ) -> (Vec<TuiEvent>, u64) {
        let mut events = Vec::new();
        let mut now = start;
        for ch in text.chars() {
            events.extend(input.on_key(press(KeyCode::Char(ch)), now));
            now += gap;
        }
        (events, now)
    }

    /// 用户真机：粘贴结束后 `ESC[201~` 被 ConPTY **分片**送达（分片间隔 > 120 ms 窗口），
    /// 旧实现把已匹配的 `[20` 丢掉、把尾巴 `1~` 当正文插进编辑器。
    #[test]
    fn split_end_marker_must_not_leak_its_tail() {
        let mut input = WindowsInput::default();
        // 粘贴正文（走括号收集）
        let mut events = Vec::new();
        events.extend(input.on_key(press(KeyCode::Esc), 0));
        let (more, now) = feed_chars(&mut input, "[200~ABC", 1, 1);
        events.extend(more);
        // 结束标记：ESC [ 2 0 送达后停 300 ms，再送 1 ~
        events.extend(input.on_key(press(KeyCode::Esc), now));
        let (more, now) = feed_chars(&mut input, "[20", now + 1, 1);
        events.extend(more);
        let (more, _now) = feed_chars(&mut input, "1~", now + 300, 1);
        events.extend(more);
        let text: String = events
            .iter()
            .map(|event| match event {
                TuiEvent::Paste(text) => text.clone(),
                TuiEvent::Char(ch) => ch.to_string(),
                other => format!("<{other:?}>"),
            })
            .collect();
        assert_eq!(text, "ABC", "尾部分片不应落成正文：{text:?}");
    }
}

#[cfg(test)]
mod resp_filter_tests {
    use super::*;

    /// P8e-17 真机缺陷：`ESC[201~` 逐字节到达、且在 CSI 中途被 tick 打断时，
    /// 旧实现把状态重置成 Idle ⇒ `ESC[20` 已被吞掉、`1~` 漏进编辑器。
    #[test]
    fn slow_csi_never_leaks_tail_after_tick() {
        let mut filter = RespFilter::default();
        filter.on_escape();
        assert_eq!(filter.feed('['), FilterOut::Nothing);
        assert!(!filter.take_pending_escape(), "Csi 不应被当成孤立 Esc 放行");
        let mut out = String::new();
        for ch in "201~".chars() {
            assert!(!filter.take_pending_escape());
            match filter.feed(ch) {
                FilterOut::Nothing => {}
                FilterOut::Sequence(seq) => out.push_str(&seq),
                FilterOut::Char(ch) => out.push(ch),
                FilterOut::Escape | FilterOut::EscapeThenChar(_) => {}
            }
        }
        // 合法结果只有两种：整段吞掉（空），或**整段**回放；不允许只吐尾巴。
        assert!(
            out.is_empty() || out == "\u{1b}[201~",
            "只允许整体吞掉或整体回放，实际：{out:?}"
        );
    }

    /// 真正的终端应答仍要吞掉（DA1 / kitty / 光标报告）。
    #[test]
    fn terminal_replies_are_swallowed() {
        for reply in ["\u{1b}[?1;0c", "\u{1b}[?1u", "\u{1b}[>7u", "\u{1b}[12;40R"] {
            let mut filter = RespFilter::default();
            filter.on_escape();
            for (index, ch) in reply.chars().enumerate() {
                let out = filter.feed(ch);
                if index > 0 {
                    assert_eq!(out, FilterOut::Nothing, "{reply:?} 应整体吞掉");
                }
            }
        }
    }

    /// 非应答序列整段回放（不丢字节）。
    #[test]
    fn unknown_csi_is_replayed_whole() {
        let mut filter = RespFilter::default();
        filter.on_escape();
        assert_eq!(filter.feed('['), FilterOut::Nothing);
        let mut out = String::new();
        for ch in "201~".chars() {
            match filter.feed(ch) {
                FilterOut::Nothing => {}
                FilterOut::Sequence(seq) => out.push_str(&seq),
                FilterOut::Char(ch) => out.push(ch),
                FilterOut::Escape | FilterOut::EscapeThenChar(_) => {}
            }
        }
        assert_eq!(out, "\u{1b}[201~", "非应答序列应整段回放");
    }
}

#[cfg(test)]
mod crlf_paste_tests {
    use super::*;

    fn burst_text(chars: &[(char, u64, bool)]) -> String {
        // (字符, 时刻, 是否 LF)
        let mut burst = PasteBurst::default();
        let mut text = String::new();
        for (ch, at, is_lf) in chars {
            let produced = if *ch == '\r' {
                if *is_lf {
                    burst.on_enter(true, *at);
                } else {
                    burst.on_enter(false, *at);
                }
                None
            } else {
                burst.on_char(*ch, *at)
            };
            if let Some(events) = produced {
                for event in events {
                    match event {
                        pi_tui::TuiEvent::Paste(body) => text.push_str(&body),
                        pi_tui::TuiEvent::Char(c) => text.push(c),
                        _ => {}
                    }
                }
            }
        }
        for event in burst.take_all() {
            match event {
                pi_tui::TuiEvent::Paste(body) => text.push_str(&body),
                pi_tui::TuiEvent::Char(c) => text.push(c),
                _ => {}
            }
        }
        text
    }

    /// 一行结尾的 `CR`+`LF`（间隔 2 ms，真机日志）只算一个换行。
    #[test]
    fn crlf_pair_becomes_single_newline() {
        let text = burst_text(&[
            ('a', 0, false),
            ('\r', 2, false),
            ('\r', 4, true),
            ('b', 6, false),
        ]);
        assert_eq!(text, "a\nb", "CRLF 应合并成一个换行：{text:?}");
    }

    /// **空行不能被吞**：`CRLF CRLF` 必须产生两个换行。
    #[test]
    fn consecutive_crlf_preserves_blank_line() {
        let text = burst_text(&[
            ('a', 0, false),
            ('\r', 2, false),
            ('\r', 4, true),
            ('b', 6, false),
            ('\r', 8, false),
            ('\r', 10, true),
            ('c', 12, false),
        ]);
        assert_eq!(text, "a\nb\nc", "{text:?}");
        // 真正的空行：`a CRLF CRLF b`
        let text2 = burst_text(&[
            ('a', 0, false),
            ('\r', 2, false),
            ('\r', 4, true),
            ('\r', 6, false),
            ('\r', 8, true),
            ('b', 10, false),
        ]);
        assert_eq!(text2, "a\n\nb", "空行必须保留：{text2:?}");
    }

    /// 单独的 `CR`（老式换行）仍然算换行。
    #[test]
    fn lone_cr_is_a_newline() {
        let text = burst_text(&[('a', 0, false), ('\r', 2, false), ('b', 10, false)]);
        assert_eq!(text, "a\nb", "{text:?}");
    }

    /// 单独的 `LF`（`Ctrl+Enter`，用户按 ctrl+j）也算换行。
    #[test]
    fn lone_lf_is_a_newline() {
        let text = burst_text(&[('a', 0, false), ('\r', 2, true), ('b', 10, false)]);
        assert_eq!(text, "a\nb", "{text:?}");
    }
}

#[cfg(test)]
mod login_panel_window_tests {
    use super::{login_render, LoginItem, TuiState};

    fn items(n: usize) -> Vec<LoginItem> {
        (0..n)
            .map(|i| LoginItem {
                label: format!("provider-{i:02} (api_key)"),
                id: Some(format!("p{i}")),
                auth_type: crate::login_options::AuthType::ApiKey,
            })
            .collect()
    }

    fn panel_lines(state: &TuiState) -> Vec<String> {
        let (_, lines) = state.panel.as_ref().expect("面板应已打开");
        lines.clone()
    }

    /// 选中项必须出现在可视窗口内，并附带 `  (n/total)`；
    /// 此前把全部 provider 一次铺出来，条目多于屏幕高度时选中项被顶出视图。
    #[test]
    fn selected_item_stays_visible_with_scroll_hint() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        let list = items(25);
        login_render(&mut state, &list, 17);
        let lines = panel_lines(&state);
        assert!(
            lines.iter().any(|line| line.contains("provider-17")),
            "选中项必须在窗口内：{lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("(18/25)")),
            "需要滚动提示：{lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("provider-00")),
            "窗口应上移，首项不应出现：{lines:?}"
        );
        assert!(
            lines
                .iter()
                .filter(|line| line.contains("provider-"))
                .count()
                == 8,
            "窗口最多 8 项：{lines:?}"
        );
    }

    /// 条目不超过 8 条时不显示滚动提示（ref 同条件）。
    #[test]
    fn short_list_has_no_scroll_hint() {
        let mut state = TuiState::new("0.87.1", "/tmp/work", "0.0%/128k (auto)");
        let list = items(3);
        login_render(&mut state, &list, 1);
        let lines = panel_lines(&state);
        assert_eq!(lines.iter().filter(|l| l.contains("provider-")).count(), 3);
        assert!(
            !lines.iter().any(|line| line.contains("(2/3)")),
            "不应出现滚动提示：{lines:?}"
        );
    }
}

#[cfg(test)]
mod title_osc_tests {
    use super::title_osc;

    /// ref `terminal.ts:520-523` 的 `setTitle`：`ESC ]0;<title>BEL`（**OSC 0**，
    /// 同时设图标名与窗口标题；此前用 OSC 2，Windows 的 conhost 不认），并过滤 ESC/BEL 防注入。
    #[test]
    fn title_osc_bytes_and_filtering() {
        assert_eq!(title_osc("pi - demo"), "\u{1b}]0;pi - demo\u{7}");
        assert_eq!(title_osc("a\u{1b}]0;evil\u{7}b"), "\u{1b}]0;a]0;evilb\u{7}");
        assert_eq!(title_osc("x\u{9}y"), "\u{1b}]0;xy\u{7}");
    }
}

#[cfg(test)]
mod compose_overlay_tests {
    use super::{compose_overlay, resolve_overlay_layout, OverlayLayout};
    use serde_json::json;

    /// 默认（无 `overlayOptions`）：居中、宽 `min(80, cols)`。
    #[test]
    fn default_layout_is_centered_80_columns() {
        let layout = resolve_overlay_layout(None, 3, 100, 30);
        assert_eq!(layout.width, 80);
        assert_eq!(layout.col, 10);
        assert_eq!(layout.row, 13, "(30-3)/2 = 13");
        assert_eq!(layout.max_height, None);
    }

    /// 九个锚点（ref `resolveAnchorRow`/`resolveAnchorCol`）。
    #[test]
    fn anchors_place_the_box_in_the_expected_corner() {
        let cases = [
            ("top-left", 0, 0),
            ("top-center", 0, 10),
            ("top-right", 0, 20),
            ("left-center", 13, 0),
            ("center", 13, 10),
            ("right-center", 13, 20),
            ("bottom-left", 27, 0),
            ("bottom-center", 27, 10),
            ("bottom-right", 27, 20),
        ];
        for (anchor, row, col) in cases {
            let layout = resolve_overlay_layout(Some(&json!({"anchor": anchor})), 3, 100, 30);
            assert_eq!((layout.row, layout.col), (row, col), "锚点 {anchor}");
        }
    }

    /// 百分比位置：`row/col` 按**可用空间减去盒子**后的比例（ref 的 `maxRow`/`maxCol`）。
    #[test]
    fn percentage_positions_use_the_free_space() {
        // 30 行、盒高 6 ⇒ maxRow=24，25% ⇒ 6。
        let layout = resolve_overlay_layout(
            Some(&json!({"width": 50, "row": "25%", "col": "100%"})),
            6,
            100,
            30,
        );
        assert_eq!(layout.row, 6);
        assert_eq!(layout.col, 100 - 50, "100% ⇒ 贴右（含盒子宽度）");
        assert_eq!(layout.width, 50);
    }

    /// `minWidth`/`maxHeight`/`margin`/`offset` 的语义。
    #[test]
    fn sizing_margins_and_offsets_are_applied() {
        let layout = resolve_overlay_layout(
            Some(&json!({
                "width": 10,
                "minWidth": 40,
                "maxHeight": 4,
                "margin": {"top": 2, "bottom": 3, "left": 5, "right": 5},
                "anchor": "top-left",
                "offsetX": 3,
                "offsetY": 1,
            })),
            10,
            100,
            30,
        );
        assert_eq!(layout.width, 40, "minWidth 抬下限");
        assert_eq!(layout.max_height, Some(4));
        // 可用区：宽 90、高 25；top-left 在 (2,5)，再偏移 (1,3)。
        assert_eq!(layout.row, 3);
        assert_eq!(layout.col, 8);
    }

    /// `maxHeight` 超限时只画可见行；`width` 会裁剪过宽的行。
    #[test]
    fn compose_clips_to_the_resolved_box() {
        let mut lines = vec!["─".repeat(60); 20];
        let overlay = vec![
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_string(),
            "BB".to_string(),
            "CC".to_string(),
            "DD".to_string(),
        ];
        compose_overlay(
            &mut lines,
            &overlay,
            Some(&json!({"width": 20, "maxHeight": 2, "anchor": "top-left"})),
            60,
            20,
        );
        // 只画前两行（maxHeight=2），且每行 20 列宽。
        let first: Vec<char> = lines[0].chars().collect();
        assert_eq!(
            first[..20].iter().collect::<String>(),
            "AAAAAAAAAAAAAAAAAAAA"
        );
        assert!(first[20..].iter().all(|c| *c == '─'), "盒外保留原内容");
        let second: Vec<char> = lines[1].chars().collect();
        assert_eq!(
            second[..20].iter().collect::<String>(),
            "BB                  ",
            "不足一盒的行要补空格"
        );
        // 第三行没被覆盖（maxHeight=2）。
        assert_eq!(lines[2], "─".repeat(60));
        assert_eq!(
            OverlayLayout {
                width: 20,
                row: 0,
                col: 0,
                max_height: Some(2)
            }
            .width,
            20
        );
    }

    /// overlay 盒按 80 列居中：`left=10`，盒内清空写文字，盒外（90..100）保留原内容。
    #[test]
    fn overlay_box_is_centered_with_80_columns() {
        let mut lines = vec!["─".repeat(100); 30];
        compose_overlay(&mut lines, &["OVL-A".to_string()], None, 100, 30);
        // overlay 垂直居中：30 行、1 行组件 ⇒ 落在第 14 行。
        let line = &lines[14];
        assert_eq!(line.chars().count(), 100, "行宽应保持 100");
        let chars: Vec<char> = line.chars().collect();
        assert!(
            chars[10..15].iter().collect::<String>().eq("OVL-A"),
            "文字应从第 10 列开始"
        );
        assert!(
            chars[90..100].iter().all(|c| *c == '─'),
            "盒外右侧应保留原内容：{:?}",
            &line[85..]
        );
        assert!(
            chars[15..90].iter().all(|c| *c == ' '),
            "盒内未写满的部分应是空格"
        );
    }
}

#[cfg(test)]
mod z1_probe {
    use super::*;

    /// F51/Z1：恢复路径的工具行必须能算出请求（否则 `ext.render.tool` 永远不会发出，
    /// 扩展的折叠补丁对恢复会话完全失效 —— 真机 95 MB 会话 `✓` 只有 6 个、TS 459 个）。
    #[test]
    fn resumed_tool_rows_produce_requests() {
        let usage = r#""usage":{"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"totalTokens":2,"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}}"#;
        let session = format!(
            concat!(
                "{{\"type\":\"session\",\"version\":3,\"id\":\"s\",\"timestamp\":\"t\",\"cwd\":\"/tmp\"}}\n",
                "{{\"type\":\"message\",\"id\":\"u1\",\"parentId\":null,\"timestamp\":\"t\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"run\"}}],\"timestamp\":1}}}}\n",
                "{{\"type\":\"message\",\"id\":\"a1\",\"parentId\":\"u1\",\"timestamp\":\"t\",\"message\":{{\"role\":\"assistant\",\"api\":\"openai-completions\",\"provider\":\"p\",\"model\":\"m\",\"content\":[{{\"type\":\"toolCall\",\"id\":\"c1\",\"name\":\"bash\",\"arguments\":{{\"command\":\"ls\"}}}}],\"stopReason\":\"toolUse\",{usage},\"timestamp\":2}}}}\n",
                "{{\"type\":\"message\",\"id\":\"r1\",\"parentId\":\"a1\",\"timestamp\":\"t\",\"message\":{{\"role\":\"toolResult\",\"toolCallId\":\"c1\",\"toolName\":\"bash\",\"content\":[{{\"type\":\"text\",\"text\":\"out\"}}],\"isError\":false,\"timestamp\":3}}}}\n"
            ),
            usage = usage
        );
        let file =
            pi_core::session_io::SessionFile::parse(std::path::Path::new("x.jsonl"), &session)
                .expect("解析会话");
        let items = transcript_from_messages(&file.context_messages());
        let mut state = pi_tui::TuiState::new("0.87.1", "/tmp", "");
        state.transcript.extend(items);
        let requests: Vec<ToolRowRequest> = (0..state.transcript.len())
            .filter_map(|index| tool_row_request(&state, index))
            .collect();
        assert_eq!(requests.len(), 1, "恢复路径应算出 1 个工具行请求");
        assert!(!requests[0].id.is_empty(), "请求 id 不能为空");
        let payload = &requests[0].payload;
        assert_eq!(
            payload.get("isPartial").and_then(|v| v.as_bool()),
            Some(false),
            "有结果的工具行应标记为已结算（否则扩展按 running 渲染、永远不给折叠行）"
        );
        assert!(
            payload.get("result").is_some_and(|v| !v.is_null()),
            "请求必须带 result，否则扩展的 buildCollapsedToolLines 直接放弃"
        );
    }
}

#[cfg(test)]
mod summary_tests {
    use super::tool_summary_for;

    /// ref `renderers/write.ts:103` / `read.ts:35` / `edit.ts:84`：路径键序
    /// `file_path ?? path`；没有路径时 `renderToolPath(null)` 给 `...`
    /// （`render-utils.ts:81-84`），不能回落到"第一个字符串参数"。
    #[test]
    fn path_tools_take_file_path_then_path() {
        let args = serde_json::json!({"file_path": "/a.txt", "path": "/b.txt", "content": "x"});
        assert_eq!(tool_summary_for("write", &args), "/a.txt");
        let args = serde_json::json!({"path": "/b.txt", "content": "x"});
        assert_eq!(tool_summary_for("write", &args), "/b.txt");
        let args = serde_json::json!({"filePath": "/c.txt"});
        assert_eq!(tool_summary_for("read", &args), "/c.txt");
    }

    /// 真实会话里有两个只有 `content` 的 `write` 调用：头部此前会变成**内容首行**
    /// （`write # OA 邮件工作区总览…`），TS 侧是 `write ...`。
    #[test]
    fn path_tool_without_path_shows_ellipsis() {
        let args = serde_json::json!({"content": "# OA 邮件工作区总览\n第二行"});
        assert_eq!(tool_summary_for("write", &args), "...");
        assert_eq!(tool_summary_for("ls", &serde_json::json!({})), "...");
    }

    /// 非路径工具不受影响：`bash` 仍取 `command`，未知工具仍回落到首个字符串参数。
    #[test]
    fn non_path_tools_keep_their_summary() {
        let args = serde_json::json!({"command": "echo hi"});
        assert_eq!(tool_summary_for("bash", &args), "echo hi");
        let args = serde_json::json!({"query": "hello"});
        assert_eq!(tool_summary_for("web_search", &args), "hello");
    }
}

#[cfg(test)]
mod keybindings_probe {
    use super::*;

    fn map_with(pairs: &[(&str, &[&str])], seq: &str) -> Option<TuiEvent> {
        let overrides: std::collections::BTreeMap<String, Vec<String>> = pairs
            .iter()
            .map(|(action, keys)| {
                (
                    (*action).to_string(),
                    keys.iter().map(|key| (*key).to_string()).collect(),
                )
            })
            .collect();
        let keymap = pi_tui::keybindings::Keymap::with_overrides(&overrides);
        map_key_sequence_with(&keymap, seq)
    }

    #[test]
    fn no_override_keeps_default_mapping() {
        assert_eq!(map_with(&[], "\u{10}"), Some(TuiEvent::CtrlP));
        assert_eq!(map_with(&[], "\u{0e}"), Some(TuiEvent::CtrlN));
        assert_eq!(map_with(&[], "\r"), Some(TuiEvent::Enter));
    }

    #[test]
    fn remapped_key_produces_the_actions_event() {
        assert_eq!(
            map_with(&[("app.model.cycleForward", &["ctrl+n"])], "\u{0e}"),
            Some(TuiEvent::CtrlP),
            "ctrl+n 被指派给 cycleForward 后应产生 CtrlP"
        );
    }

    /// 把 `app.model.cycleForward` 改走之后，`ctrl+p` 在**主界面**应失效。
    ///
    /// `ctrl+p` 同时是 `app.models.toggleProvider`（`/scoped-models` 面板内）的默认键，
    /// 但面板专用动作不参与主界面的键活性判断——否则"改键位"退化成"加别名"，
    /// 与 ref 的 `defaultEditor.onAction("app.model.cycleForward", …)`（按**动作名**
    /// 注册，动作改键后旧键不再触发）不符。
    #[test]
    fn releasing_a_default_key_disables_it_on_the_main_screen() {
        assert_eq!(
            map_with(&[("app.model.cycleForward", &["ctrl+n"])], "\u{10}"),
            None,
            "cycleForward 改到 ctrl+n 后，ctrl+p 在主界面应失效"
        );
        // 未被任何人改动的默认键仍正常。
        assert_eq!(map_with(&[], "\u{10}"), Some(TuiEvent::CtrlP));
        // 把 cycleForward 改回来 ⇒ 恢复。
        assert_eq!(
            map_with(&[("app.model.cycleForward", &["ctrl+p"])], "\u{10}"),
            Some(TuiEvent::CtrlP)
        );
    }
}

#[cfg(all(test, not(windows)))]
mod auto_theme_tests {
    use super::AutoTheme;
    use pi_tui::osc11::Rgb;

    /// 白背景 ⇒ light，黑背景 ⇒ dark（ref `theme.ts:662-664` 的 `getThemeForRgbColor`）。
    #[test]
    fn pick_chooses_the_right_half_of_the_pair() {
        let pair = AutoTheme::Pair("nord-light".to_string(), "nord-dark".to_string());
        assert_eq!(
            pair.pick(Rgb {
                r: 255,
                g: 255,
                b: 255
            }),
            "nord-light"
        );
        assert_eq!(pair.pick(Rgb { r: 0, g: 0, b: 0 }), "nord-dark");
    }

    /// `theme` 未设置时按亮度直接给 `"light"`/`"dark"`（ref `theme.ts:693-706`：
    /// 终端背景色优先于 `COLORFGBG`）。
    #[test]
    fn detect_returns_the_builtin_name() {
        let detect = AutoTheme::Detect;
        assert_eq!(
            detect.pick(Rgb {
                r: 255,
                g: 255,
                b: 255
            }),
            "light"
        );
        assert_eq!(detect.pick(Rgb { r: 0, g: 0, b: 0 }), "dark");
    }
}

#[cfg(test)]
mod render_recovery_tests {
    use super::recover_diff_after_error;

    #[test]
    fn diff_error_recovers_with_full_redraw() {
        use pi_tui::diff::{diff_render_with_cursor_styled, DiffRenderError, DiffState};
        let mut state = DiffState::new();
        let ok_lines = vec!["hello".to_string()];
        let (bytes, _) =
            diff_render_with_cursor_styled(&mut state, &ok_lines, &[], &[], 20, 5).expect("首帧");
        assert!(!bytes.is_empty());
        let wide_lines = vec!["x".repeat(40)];
        assert!(matches!(
            diff_render_with_cursor_styled(&mut state, &wide_lines, &[], &[], 20, 5),
            Err(DiffRenderError::LineTooWide { .. })
        ));
        let recovered = recover_diff_after_error(&mut state, &wide_lines, &[], &[], 20, 5)
            .expect("超宽行应通过整屏重绘兜底恢复");
        assert!(!recovered.0.is_empty(), "恢复帧必须写出字节");
        assert_eq!(
            state.previous_lines.len(),
            1,
            "恢复后 diff 状态应同步到新帧"
        );
    }
}

#[cfg(test)]
mod clear_on_shrink_policy_tests {
    use super::resolve_clear_on_shrink_policy;

    #[test]
    fn default_pins_bottom_without_full_clear() {
        assert_eq!(resolve_clear_on_shrink_policy(None, None), (false, true));
    }

    #[test]
    fn explicit_settings_and_env_override_upstream_semantics() {
        assert_eq!(
            resolve_clear_on_shrink_policy(Some(true), None),
            (true, true)
        );
        assert_eq!(
            resolve_clear_on_shrink_policy(Some(false), Some("1")),
            (false, false)
        );
        assert_eq!(
            resolve_clear_on_shrink_policy(None, Some("1")),
            (true, true)
        );
        assert_eq!(
            resolve_clear_on_shrink_policy(None, Some("0")),
            (false, false)
        );
    }
}

#[cfg(test)]
mod render_priority_tests {
    use super::{is_stream_render_merge_event, TuiEvent};

    #[test]
    fn only_streaming_deltas_are_rate_limited() {
        assert!(is_stream_render_merge_event(&TuiEvent::AssistantDelta(
            "x".to_string()
        )));
        assert!(is_stream_render_merge_event(&TuiEvent::ThinkingDelta(
            "x".to_string()
        )));
        assert!(is_stream_render_merge_event(&TuiEvent::BashChunk(
            "x".to_string()
        )));
        // 键盘/编辑事件必须立即出帧，不能被 16ms 合并窗口延迟。
        assert!(!is_stream_render_merge_event(&TuiEvent::Char('a')));
        assert!(!is_stream_render_merge_event(&TuiEvent::Backspace));
        assert!(!is_stream_render_merge_event(&TuiEvent::Enter));
        assert!(!is_stream_render_merge_event(&TuiEvent::Paste(
            "hello".to_string()
        )));
        assert!(!is_stream_render_merge_event(&TuiEvent::Status(
            "ready".to_string()
        )));
    }
}

#[cfg(test)]
mod scroll_to_end_click_tests {
    use super::handle_scroll_to_end_click;
    use pi_tui::alt_screen::AltScreen;

    #[test]
    fn click_on_indicator_scrolls_to_bottom_and_miss_is_ignored() {
        let mut alt = AltScreen {
            document_len: 20,
            viewport_height: 5,
            scroll_to_end_indicator: Some(" ↓ Jump to latest message · End ".to_string()),
            ..AltScreen::default()
        };
        alt.scroll_by(-3);
        alt.scroll_to_end_rect = Some((4, 10, 20));
        assert!(!alt.following);
        assert!(!handle_scroll_to_end_click(&mut alt, 9, 4));
        assert!(!alt.following, "未命中不应回到底部");
        assert!(handle_scroll_to_end_click(&mut alt, 10, 4));
        assert!(alt.following, "命中区域后应回到底部");
        assert_eq!(alt.scroll_top, 15);
    }
}

#[cfg(test)]
mod tool_row_chunk_tests {
    use super::{tool_row_chunks, TOOL_ROW_CHUNK_MAX_BYTES, TOOL_ROW_CHUNK_MAX_ROWS};

    fn row(id: usize, bytes: usize) -> (String, serde_json::Value) {
        (
            format!("id-{id}"),
            serde_json::Value::String("x".repeat(bytes)),
        )
    }

    #[test]
    fn splits_by_row_limit_and_payload_bytes() {
        let small: Vec<_> = (0..TOOL_ROW_CHUNK_MAX_ROWS + 5)
            .map(|i| row(i, 16))
            .collect();
        let chunks = tool_row_chunks(small);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].len(), TOOL_ROW_CHUNK_MAX_ROWS);
        assert_eq!(chunks[1].len(), 5);

        // 两条接近上限的结果不能放同一块；超过上限的单条仍独立成块。
        let payload = vec![
            row(0, TOOL_ROW_CHUNK_MAX_BYTES - 8),
            row(1, TOOL_ROW_CHUNK_MAX_BYTES - 8),
            row(2, TOOL_ROW_CHUNK_MAX_BYTES + 8),
            row(3, 8),
        ];
        let chunks = tool_row_chunks(payload);
        assert_eq!(chunks.len(), 4, "应拆为 4 块：每条大载荷各一块、尾行一块");
        assert_eq!(
            chunks.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![1, 1, 1, 1]
        );
    }
}
